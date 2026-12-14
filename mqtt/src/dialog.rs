//! The Settings window: connections (named profiles and their
//! subscriptions), appearance, and plot parsers. Edits apply straight to the
//! config (which autosaves); problems are shown inline, never in a popup.

use eframe::egui::{self, Key, RichText, TextStyle};

use crate::config::{self, Config, Decoders, Parser, Profile, Subscription};
use crate::decode::validate_filter;
use crate::icons;
use crate::keys::{self, Action};
use crate::mqtt::{Protocol, Settings, Transport};
use crate::series::Series;
use crate::theme;

pub enum DialogEvent {
    Connect(usize),
    Removed(usize),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Connections,
    Appearance,
    Keys,
    Parsers,
    Formats,
}

pub struct ConnDialog {
    pub open: bool,
    pub page: Page,
    pub selected: usize,
    new_sub: String,
    new_sub_qos: u8,
    sub_error: Option<String>,
    parser: usize,
    /// Text to try the selected parser on.
    sample: String,
    /// Waiting for the keys to bind to this action.
    recording: Option<Action>,
}

impl ConnDialog {
    pub fn new() -> Self {
        Self {
            open: false,
            page: Page::Connections,
            selected: 0,
            new_sub: String::new(),
            new_sub_qos: 0,
            sub_error: None,
            parser: 0,
            sample: "{\n  \"temp\": 21.5, \"temperature\": 21.5, \"value\": 42, \"occupancy\": true,\n  \"ENERGY\": {\"Power\": 120},\n  \"readings\": [{\"value\": 1.5}, {\"value\": 2.5}]\n}"
                .into(),
            recording: None,
        }
    }

    /// While a shortcut is being recorded, keys go to it, not the app.
    pub fn is_recording(&self) -> bool {
        self.open && self.recording.is_some()
    }

    /// `connected` is the index of the profile currently in use, if any.
    pub fn show(&mut self, ctx: &egui::Context, config: &mut Config, connected: Option<usize>) -> Vec<DialogEvent> {
        let mut events = Vec::new();
        let mut open = self.open;
        egui::Window::new(icons::label(ctx, icons::SETTINGS, "Settings"))
            .id(egui::Id::unique("settings_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([860.0, 600.0])
            .show(ctx, |ui| {
                egui::Panel::left("settings_pages").resizable(false).default_size(150.0).show(ui, |ui| {
                    for (page, icon, label) in [
                        (Page::Connections, icons::CONNECTIONS, "Connections"),
                        (Page::Appearance, icons::APPEARANCE, "Appearance"),
                        (Page::Keys, icons::KEYS, "Keys"),
                        (Page::Parsers, icons::PARSERS, "Plot parsers"),
                        (Page::Formats, icons::PRETTY, "Payload formats"),
                    ] {
                        let text = icons::label(ui.ctx(), icon, label);
                        let button = egui::Button::selectable(self.page == page, text).min_size(egui::vec2(ui.available_width(), 0.0));
                        if ui.add(button).clicked() {
                            self.page = page;
                        }
                    }
                });
                egui::CentralPanel::default().show(ui, |ui| match self.page {
                    Page::Connections => self.connections(ui, config, connected, &mut events),
                    Page::Appearance => appearance(ui, config),
                    Page::Keys => self.keys(ui, &mut config.keys),
                    Page::Parsers => self.parsers(ui, &mut config.parsers),
                    Page::Formats => formats(ui, &mut config.decoders),
                });
            });
        self.open = open;
        events
    }

    fn connections(&mut self, ui: &mut egui::Ui, config: &mut Config, connected: Option<usize>, events: &mut Vec<DialogEvent>) {
        self.selected = self.selected.min(config.connections.len() - 1);
        egui::Panel::left("conn_list")
            .resizable(true)
            .default_size(180.0)
            .show(ui, |ui| self.list(ui, config, connected, events));
        egui::CentralPanel::no_frame().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                self.form(ui, config, connected, events);
            });
        });
    }

    fn keys(&mut self, ui: &mut egui::Ui, keys: &mut keys::Keys) {
        // A key pressed while recording becomes that action's shortcut.
        if let Some(action) = self.recording {
            let pressed = ui.input(|i| {
                i.events.iter().find_map(|e| match e {
                    egui::Event::Key { key, pressed: true, modifiers, .. } => Some(egui::KeyboardShortcut::new(*modifiers, *key)),
                    _ => None,
                })
            });
            if let Some(shortcut) = pressed {
                *keys.get_mut(action) = keys::format(&shortcut);
                self.recording = None;
            }
        }
        ui.weak("Type a shortcut like Ctrl+Shift+P (\"Ctrl\" is Cmd on a Mac), or press Record and then the keys. Empty: no key.");
        ui.add_space(4.0);
        egui::Grid::new("keys").num_columns(4).spacing([10.0, 6.0]).striped(true).show(ui, |ui| {
            for action in Action::ALL {
                let label = ui.label(action.label());
                let text = keys.get_mut(action);
                let field = egui::TextEdit::singleline(text).font(TextStyle::Monospace);
                ui.add_sized([150.0, ui.spacing().interact_size.y], field).labelled_by(label.id);
                let recording = self.recording == Some(action);
                let record = if recording { "Press keys…" } else { "Record" };
                if ui.selectable_label(recording, record).clicked() {
                    self.recording = if recording { None } else { Some(action) };
                }
                match keys::parse(keys.get(action)) {
                    Err(e) => {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                    Ok(_) => {
                        let clashes: Vec<&str> = keys.clashes(action).iter().map(|a| a.label()).collect();
                        if clashes.is_empty() {
                            ui.label("");
                        } else {
                            ui.colored_label(ui.visuals().warn_fg_color, format!("also: {}", clashes.join(", ")));
                        }
                    }
                }
                ui.end_row();
            }
        });
        ui.add_space(6.0);
        if ui.button("Restore defaults").clicked() {
            *keys = keys::Keys::default();
            self.recording = None;
        }
        ui.weak("Fixed: arrow keys, Home and End move through the message list; Ctrl+Enter sends from the Send pane.");
    }

    fn parsers(&mut self, ui: &mut egui::Ui, parsers: &mut Vec<Parser>) {
        egui::Panel::left("parser_list").resizable(true).default_size(200.0).show(ui, |ui| {
            egui::Panel::bottom("parser_buttons").show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.button(icons::label(ui.ctx(), icons::NEW, "New")).clicked() {
                        parsers.push(Parser { name: unique(parsers.iter().map(|p| &p.name), "New parser"), regex: String::new() });
                        self.parser = parsers.len() - 1;
                    }
                    if ui.add_enabled(!parsers.is_empty(), egui::Button::new(icons::label(ui.ctx(), icons::CLEAR, "Delete"))).clicked() {
                        parsers.remove(self.parser);
                        self.parser = self.parser.min(parsers.len().saturating_sub(1));
                    }
                    let restore = ui.button("Restore defaults").on_hover_text("Adds back any default parser that is missing");
                    if restore.clicked() {
                        for p in config::default_parsers() {
                            if !parsers.iter().any(|q| q.name == p.name) {
                                parsers.push(p);
                            }
                        }
                    }
                });
            });
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for (i, p) in parsers.iter().enumerate() {
                    let button = egui::Button::selectable(self.parser == i, &p.name).min_size(egui::vec2(ui.available_width(), 0.0));
                    if ui.add(button).clicked() {
                        self.parser = i;
                    }
                }
            });
        });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| self.parser_form(ui, parsers));
        });
    }

    fn parser_form(&mut self, ui: &mut egui::Ui, parsers: &mut [Parser]) {
        ui.weak("Pull a number out of a payload for the Plot tab, with a JSON path or a regex.");
        ui.add_space(4.0);
        if let Some(parser) = parsers.get_mut(self.parser) {
            egui::Grid::new("parser_form").num_columns(2).spacing([6.0, 4.0]).show(ui, |ui| {
                ui.label("Name");
                ui.add(egui::TextEdit::singleline(&mut parser.name).desired_width(f32::INFINITY));
                ui.end_row();
                ui.label("Regex or JSON path")
                    .on_hover_text("Starting with $, a JSON path such as $.sensors[0].temp; otherwise a regex");
                ui.add(egui::TextEdit::singleline(&mut parser.regex).desired_width(f32::INFINITY).font(TextStyle::Monospace));
                ui.end_row();
                ui.label("Try it on");
                ui.add(egui::TextEdit::multiline(&mut self.sample).desired_rows(6).desired_width(f32::INFINITY).font(TextStyle::Monospace));
                ui.end_row();
                ui.label("Parsed value");
                let mut series = Series::new();
                series.set_pattern(&parser.regex);
                let error = ui.visuals().error_fg_color;
                match (&series.pattern_error, series.extract(self.sample.as_bytes())) {
                    // Monospace, so the regex error's ^ lines up under the fault.
                    (Some(e), _) => ui.label(RichText::new(e).color(error).monospace()),
                    (None, Some(v)) => ui.label(RichText::new(v.to_string()).strong().monospace()),
                    (None, None) => ui.colored_label(error, "no parsed value"),
                };
                ui.end_row();
            });
        } else {
            ui.weak("No parsers. Add one with New.");
        }
        ui.add_space(8.0);
        pattern_help(ui);
    }

    fn list(&mut self, ui: &mut egui::Ui, config: &mut Config, connected: Option<usize>, events: &mut Vec<DialogEvent>) {
        egui::Panel::bottom("conn_list_buttons").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button(icons::label(ui.ctx(), icons::NEW, "New")).clicked() {
                    let name = unique_name(config, "New connection");
                    config.connections.push(Profile::new(&name));
                    self.selected = config.connections.len() - 1;
                }
                if ui.button(icons::label(ui.ctx(), icons::DUPLICATE, "Duplicate")).clicked() {
                    let mut copy = config.connections[self.selected].clone();
                    copy.name = unique_name(config, &format!("{} (copy)", copy.name));
                    copy.default = false;
                    config.connections.insert(self.selected + 1, copy);
                    self.selected += 1;
                }
                let can_delete = config.connections.len() > 1 && connected != Some(self.selected);
                let delete = ui
                    .add_enabled(can_delete, egui::Button::new(icons::label(ui.ctx(), icons::CLEAR, "Delete")))
                    .on_disabled_hover_text("Can't delete the last connection or the one in use");
                if delete.clicked() {
                    config.connections.remove(self.selected);
                    events.push(DialogEvent::Removed(self.selected));
                    self.selected = self.selected.min(config.connections.len() - 1);
                }
            });
        });
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (i, profile) in config.connections.iter().enumerate() {
                let mut text = RichText::new(display_name(profile));
                if profile.default {
                    text = RichText::new(format!("{}  (default)", display_name(profile)));
                }
                if connected == Some(i) {
                    text = text.strong();
                }
                let resp = ui.selectable_label(self.selected == i, text);
                if resp.clicked() {
                    self.selected = i;
                }
                if resp.double_clicked() {
                    events.push(DialogEvent::Connect(i));
                }
            }
        });
    }

    fn form(&mut self, ui: &mut egui::Ui, config: &mut Config, connected: Option<usize>, events: &mut Vec<DialogEvent>) {
        let index = self.selected;
        let name_taken = {
            let name = config.connections[index].name.trim();
            config.connections.iter().enumerate().any(|(i, p)| i != index && p.name.trim() == name)
        };
        let profile = &mut config.connections[index];

        egui::Grid::new("profile_name").num_columns(2).spacing([6.0, 4.0]).show(ui, |ui| {
            ui.label("Name");
            ui.text_edit_singleline(&mut profile.name);
            ui.end_row();
        });
        if profile.name.trim().is_empty() {
            ui.colored_label(ui.visuals().warn_fg_color, "Name is empty.");
        } else if name_taken {
            ui.colored_label(ui.visuals().warn_fg_color, "Another connection has this name.");
        }
        ui.horizontal(|ui| {
            ui.checkbox(&mut profile.default, "Default")
                .on_hover_text("Selected when the app starts. Only one connection can be the default.");
            ui.add_enabled(profile.default, egui::Checkbox::new(&mut profile.auto_connect, "Auto-connect at start"))
                .on_hover_text("Connect as soon as the app starts")
                .on_disabled_hover_text("Only the default connection auto-connects");
        });
        ui.add_space(4.0);
        broker_form(ui, &mut profile.broker);
        if profile.broker.host.trim().is_empty() {
            ui.colored_label(ui.visuals().warn_fg_color, "Host is empty.");
        }

        ui.add_space(6.0);
        ui.separator();
        ui.strong("Subscriptions");
        if let Some(err) = subscriptions_editor(ui, &mut profile.subscriptions, &mut self.new_sub, &mut self.new_sub_qos, None) {
            self.sub_error = Some(err);
        } else if self.new_sub.is_empty() {
            self.sub_error = None;
        }
        if let Some(err) = &self.sub_error {
            ui.colored_label(ui.visuals().error_fg_color, err);
        }

        if config.connections[index].default {
            for (i, p) in config.connections.iter_mut().enumerate() {
                p.default &= i == index;
            }
        }

        ui.add_space(6.0);
        ui.separator();
        ui.horizontal(|ui| {
            let in_use = connected == Some(index);
            let label = icons::label(ui.ctx(), icons::CONNECT, if in_use { "Reconnect" } else { "Connect" });
            if ui.button(label).clicked() {
                events.push(DialogEvent::Connect(index));
            }
            if in_use {
                ui.weak("In use. Broker changes apply on reconnect; subscription changes apply now.");
            }
        });
    }
}

fn display_name(profile: &Profile) -> &str {
    if profile.name.trim().is_empty() { "(unnamed)" } else { &profile.name }
}

/// `base`, or `base 2`, `base 3`... whichever is not in `taken`.
fn unique<'a>(taken: impl Iterator<Item = &'a String> + Clone, base: &str) -> String {
    let free = |n: &str| !taken.clone().any(|t| t == n);
    if free(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| free(n)).unwrap()
}

/// Theme, opacity and icons.
/// How the payload viewer lays out JSON, XML, Hex and Base64.
fn formats(ui: &mut egui::Ui, d: &mut Decoders) {
    ui.weak("How the payload viewer lays out each format. The Send pane's Pretty button uses the indents too.");
    ui.add_space(4.0);
    egui::Grid::new("formats").num_columns(3).spacing([10.0, 8.0]).show(ui, |ui| {
        let label = ui.label("JSON indent");
        ui.add(egui::DragValue::new(&mut d.json_indent).range(0..=Decoders::MAX_INDENT).suffix(" spaces")).labelled_by(label.id);
        ui.weak("per level in Pretty; Colorized shows the payload as it came");
        ui.end_row();

        let label = ui.label("XML indent");
        ui.add(egui::DragValue::new(&mut d.xml_indent).range(0..=Decoders::MAX_INDENT).suffix(" spaces")).labelled_by(label.id);
        ui.weak("per level");
        ui.end_row();

        let label = ui.label("Hex width");
        ui.add(egui::DragValue::new(&mut d.hex_bytes_per_line).range(1..=Decoders::MAX_HEX_BYTES).suffix(" bytes")).labelled_by(label.id);
        ui.weak("per line, with a gap after every 8");
        ui.end_row();

        let label = ui.label("Base64 width");
        let edit = egui::DragValue::new(&mut d.base64_line_chars)
            .range(0..=Decoders::MAX_BASE64_CHARS)
            .speed(4.0)
            .custom_formatter(|v, _| if v == 0.0 { "no breaks".into() } else { format!("{v} chars") })
            .custom_parser(|t| t.trim().trim_end_matches("chars").trim().parse().ok());
        if ui.add(edit).labelled_by(label.id).changed() {
            // Whole 4-character groups, so each line decodes on its own.
            d.base64_line_chars -= d.base64_line_chars % 4;
        }
        ui.weak("characters per line, a multiple of 4; 0: no line breaks (76 is the MIME width)");
        ui.end_row();
    });
    ui.add_space(8.0);
    if ui.button("Restore defaults").clicked() {
        *d = Decoders::default();
    }
}

/// The Plot parsers page's syntax reference.
fn pattern_help(ui: &mut egui::Ui) {
    // Examples in inverted colours, so they stand apart from the prose.
    let (fg, bg) = (ui.visuals().panel_fill, ui.visuals().strong_text_color());
    let table = |ui: &mut egui::Ui, id: &str, rows: &[(&str, &str)]| {
        egui::Grid::new(id).num_columns(2).spacing([12.0, 4.0]).striped(true).show(ui, |ui| {
            for (pattern, meaning) in rows {
                ui.label(RichText::new(format!(" {pattern} ")).monospace().color(fg).background_color(bg));
                ui.label(*meaning);
                ui.end_row();
            }
        });
    };
    ui.label(RichText::new("JSON path (starts with $)").strong());
    table(
        ui,
        "help_json",
        &[
            ("$", "the whole payload, when it is a JSON number"),
            ("$.temp", "key \"temp\" at the top level"),
            ("$.ENERGY.Power", "nested keys"),
            ("$['outdoor temp']", "a key with spaces or dots (single or double quotes)"),
            ("$.readings[0]", "first item of an array"),
            ("$.readings[-1]", "last item (negative counts from the end)"),
        ],
    );
    ui.weak(
        "The value may be a number, a string holding one (\"21.5\"), or true/false (plotted as 1/0). \
         Anything else, a missing key, or a payload that isn't JSON counts as \"without a number\". \
         Wildcards (*), recursion (..) and filters are not supported.",
    );
    ui.add_space(8.0);
    ui.label(RichText::new("Regex (anything else)").strong());
    table(
        ui,
        "help_regex",
        &[
            (r#""temp":\s*([-\d.]+)"#, "the first capture group is the value"),
            (r"-?\d+(?:\.\d+)?", "no group: the whole match is the value"),
            ("(empty)", "the whole payload must be a number"),
        ],
    );
}

fn appearance(ui: &mut egui::Ui, config: &mut Config) {
    egui::Grid::new("appearance").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
        let label = ui.label("Theme");
        theme_picker(ui, config).labelled_by(label.id);
        ui.end_row();

        let label = ui.label("Opacity");
        ui.add(egui::Slider::new(&mut config.ui.opacity, theme::MIN_OPACITY..=1.0).custom_formatter(|v, _| format!("{:.0}%", v * 100.0)))
            .labelled_by(label.id)
            .on_hover_text("See-through window; needs a desktop compositor");
        ui.end_row();

        ui.label("Icons");
        ui.checkbox(&mut config.ui.icons, "Show icons on buttons, tabs and menus");
        ui.end_row();

        ui.label("Title bar");
        ui.checkbox(&mut config.ui.custom_title_bar, "Custom: the menu items in the title bar")
            .on_hover_text("Off: the system's own title bar, with the menu items below it");
        ui.end_row();
    });
    ui.add_space(8.0);
    ui.weak(
        "Themes are listed under `themes:` in the config file, as #rrggbb colours: \
         copy one there to make your own (edit while the app is closed).",
    );
}

/// A drop-down of every theme: egui's own, then the config's.
pub fn theme_picker(ui: &mut egui::Ui, config: &mut Config) -> egui::Response {
    egui::ComboBox::from_id_salt("theme")
        .selected_text(config.ui.theme.clone())
        .show_ui(ui, |ui| {
            for name in theme::names(config) {
                ui.selectable_value(&mut config.ui.theme, name.clone(), name);
            }
        })
        .response
}

fn unique_name(config: &Config, base: &str) -> String {
    let taken = |n: &str| config.connections.iter().any(|p| p.name == n);
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).unwrap()
}

fn broker_form(ui: &mut egui::Ui, s: &mut Settings) {
    egui::Grid::new("broker_grid").num_columns(2).spacing([6.0, 4.0]).show(ui, |ui| {
        ui.label("Host");
        ui.text_edit_singleline(&mut s.host);
        ui.end_row();

        ui.label("Port");
        ui.add(egui::DragValue::new(&mut s.port).range(1..=65535));
        ui.end_row();

        let label = ui.label("Transport");
        let before = s.transport;
        egui::ComboBox::from_id_salt("transport")
            .selected_text(s.transport.label())
            .show_ui(ui, |ui| {
                for t in Transport::ALL {
                    ui.selectable_value(&mut s.transport, t, t.label());
                }
            })
            .response
            .labelled_by(label.id);
        if s.transport != before && s.port == before.default_port() {
            s.port = s.transport.default_port();
        }
        ui.end_row();

        if matches!(s.transport, Transport::Ws | Transport::Wss) {
            ui.label("WS path");
            ui.text_edit_singleline(&mut s.ws_path);
            ui.end_row();
        }

        ui.label("Protocol");
        ui.horizontal(|ui| {
            ui.radio_value(&mut s.protocol, Protocol::V311, Protocol::V311.label());
            ui.radio_value(&mut s.protocol, Protocol::V5, Protocol::V5.label());
        });
        ui.end_row();

        ui.label("Client ID");
        ui.add(egui::TextEdit::singleline(&mut s.client_id).hint_text("random on each connect"));
        ui.end_row();

        ui.label("Username");
        ui.text_edit_singleline(&mut s.username);
        ui.end_row();

        ui.label("Password");
        ui.add(egui::TextEdit::singleline(&mut s.password).password(true));
        ui.end_row();

        ui.label("Keep alive");
        ui.add(egui::DragValue::new(&mut s.keep_alive_secs).range(5..=3600).suffix(" s"));
        ui.end_row();

        ui.label("");
        let label = if s.protocol == Protocol::V5 { "Clean start" } else { "Clean session" };
        ui.checkbox(&mut s.clean_session, label);
        ui.end_row();
    });
}

/// One row laid out from the right edge, so the last widget added can take
/// exactly the leftover width. (Sizing a widget from a width guess instead
/// makes a resizable panel grow a little every frame.)
pub fn right_to_left_row<R>(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let size = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
    let layout = egui::Layout::right_to_left(egui::Align::Center);
    ui.allocate_ui_with_layout(size, layout, add_contents).inner
}

/// Widths of the subscription list's QoS and button columns.
const QOS_WIDTH: f32 = 40.0;
const ACTION_WIDTH: f32 = 44.0;

/// A fixed-width cell in a right-to-left row, contents left-aligned.
fn slot<R>(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let size = egui::vec2(width, ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(size, egui::Layout::left_to_right(egui::Align::Center), add).inner
}

/// A QoS picker showing just the number.
fn qos_combo(ui: &mut egui::Ui, id: impl std::hash::Hash + std::fmt::Debug, qos: &mut u8) -> egui::Response {
    egui::ComboBox::from_id_salt(id)
        .width(28.0)
        .selected_text(qos.to_string())
        .show_ui(ui, |ui| {
            for q in 0..=2u8 {
                ui.selectable_value(qos, q, q.to_string());
            }
        })
        .response
}

/// Subscription list with enable checkboxes, QoS, remove, and an add row.
/// Returns an error message for an invalid new filter.
/// Right-click menu contents for a subscription's topic.
pub type TopicMenu<'a> = dyn FnMut(&mut egui::Ui, &str) + 'a;

pub fn subscriptions_editor(
    ui: &mut egui::Ui,
    subs: &mut Vec<Subscription>,
    new_sub: &mut String,
    new_sub_qos: &mut u8,
    mut topic_menu: Option<&mut TopicMenu<'_>>,
) -> Option<String> {
    let mut remove = None;
    // Long topics truncate (full text on hover) rather than widening the panel.
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
    // Column headings, over fixed-width QoS and button columns.
    right_to_left_row(ui, |ui| {
        slot(ui, ACTION_WIDTH, |_| {});
        slot(ui, QOS_WIDTH, |ui| ui.weak("QoS"));
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| ui.weak("Topic filter"));
    });
    for (i, sub) in subs.iter_mut().enumerate() {
        right_to_left_row(ui, |ui| {
            slot(ui, ACTION_WIDTH, |ui| {
                if ui.small_button("×").on_hover_text("Remove").clicked() {
                    remove = Some(i);
                }
            });
            let qos = slot(ui, QOS_WIDTH, |ui| qos_combo(ui, ("sub_qos", i), &mut sub.qos));
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let topic = ui
                    .checkbox(&mut sub.enabled, RichText::new(&sub.topic).monospace())
                    .on_hover_text(&sub.topic);
                if let Some(menu) = topic_menu.as_mut() {
                    topic.context_menu(|ui| menu(ui, &sub.topic));
                }
                qos.labelled_by(topic.id);
            });
        });
    }
    if let Some(i) = remove {
        subs.remove(i);
    }

    let mut error = None;
    right_to_left_row(ui, |ui| {
        let add = slot(ui, ACTION_WIDTH, |ui| ui.add(egui::Button::new("Add").wrap_mode(egui::TextWrapMode::Extend)));
        slot(ui, QOS_WIDTH, |ui| qos_combo(ui, "new_sub_qos", new_sub_qos))
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, "QoS for the new subscription"));
        let edit = ui.add(
            egui::TextEdit::singleline(new_sub)
                .hint_text("topic/filter/#")
                .desired_width(ui.available_width())
                .font(TextStyle::Monospace),
        );
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if add.clicked() || enter {
            let topic = new_sub.trim().to_string();
            if topic.is_empty() {
                return;
            }
            if let Err(e) = validate_filter(&topic) {
                error = Some(format!("invalid topic filter '{topic}': {e}"));
            } else if subs.iter().any(|s| s.topic == topic) {
                error = Some(format!("'{topic}' is already in the list"));
            } else {
                subs.push(Subscription { topic, qos: *new_sub_qos, enabled: true });
                new_sub.clear();
            }
            if enter {
                edit.request_focus();
            }
        }
    });
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_default_json_path_finds_a_value_in_the_sample() {
        let sample = ConnDialog::new().sample;
        for p in config::default_parsers().into_iter().filter(|p| p.regex.starts_with('$')) {
            let mut series = Series::new();
            series.set_pattern(&p.regex);
            assert_eq!(series.pattern_error, None, "{}", p.name);
            assert!(series.extract(sample.as_bytes()).is_some(), "{} ({}) finds nothing in the sample", p.name, p.regex);
        }
    }
}
