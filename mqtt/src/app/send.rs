//! The Send tab of the bottom pane: compose and publish a message, and
//! collect replies on a response topic for a while afterwards.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use bytes::Bytes;
use eframe::egui::{self, Key, RichText, TextStyle};

use super::{App, State};
use crate::config::{PayloadFormat, PublishSettings};
use crate::decode::{self, Palette, topic_matches, validate_filter};
use crate::dialog;
use crate::format;
use crate::log::Level;
use crate::mqtt::{Message, Outgoing};
use crate::viewer::PayloadView;
use crate::icons;

/// Fastest repeat: 100 sends a second.
const MIN_INTERVAL: f32 = 0.01;
/// Replies kept per request.
const MAX_RESPONSES: usize = 1000;
/// Beyond this, the editor shows JSON/XML without colours.
const HIGHLIGHT_LIMIT: usize = 64 * 1024;

/// Collecting replies until `deadline`.
pub(super) struct Waiting {
    pub filter: String,
    deadline: Instant,
    correlation: Option<Bytes>,
}

/// A repeating send in progress.
pub(super) struct Repeating {
    next: Instant,
    until: Option<Instant>,
    sent: u64,
}

pub(super) struct SendState {
    /// A file payload: its name and bytes.
    file: Option<(String, Bytes)>,
    pub error: Option<String>,
    pub waiting: Option<Waiting>,
    pub repeating: Option<Repeating>,
    /// Replies to the last request, and whether each carried our correlation data.
    pub responses: Vec<(Message, bool)>,
    selected: Option<usize>,
    view: PayloadView,
    /// Files picked in the (background) open dialog.
    picked: (Sender<PathBuf>, Receiver<PathBuf>),
}

impl SendState {
    pub fn new() -> Self {
        Self {
            file: None,
            error: None,
            waiting: None,
            repeating: None,
            responses: Vec::new(),
            selected: None,
            view: PayloadView::new("response"),
            picked: mpsc::channel(),
        }
    }

    pub fn clear_replies(&mut self) {
        self.responses.clear();
        self.selected = None;
    }

    /// Takes a message arriving on the reply topic, if one is awaited.
    pub fn offer(&mut self, msg: &Message) {
        let Some(w) = &self.waiting else { return };
        if !topic_matches(&w.filter, &msg.topic) || self.responses.len() >= MAX_RESPONSES {
            return;
        }
        let ours = w.correlation.is_some()
            && msg.props.as_ref().and_then(|p| p.correlation_data.as_ref()) == w.correlation.as_ref();
        self.responses.push((msg.clone(), ours));
        if self.selected.is_none() {
            self.selected = Some(0);
        }
    }
}

/// Checks a publish topic: non-empty, no wildcards.
fn check_topic(topic: &str) -> Result<(), String> {
    if topic.is_empty() {
        Err("enter a topic to publish to".into())
    } else if topic.contains(['+', '#']) {
        Err(format!("'{topic}' has a wildcard; publish topics cannot"))
    } else {
        Ok(())
    }
}

fn content_type(format: PayloadFormat, payload: &[u8]) -> String {
    match format {
        PayloadFormat::Text => "text/plain; charset=utf-8".into(),
        PayloadFormat::Json => "application/json".into(),
        PayloadFormat::Xml => "application/xml".into(),
        PayloadFormat::File => match decode::image_format(payload) {
            Some("JPEG") => "image/jpeg".into(),
            Some(f) => format!("image/{}", f.to_ascii_lowercase()),
            None => "application/octet-stream".into(),
        },
    }
}

/// The payload to send, after checking it suits the chosen format.
fn payload(settings: &PublishSettings, file: Option<&(String, Bytes)>) -> Result<Bytes, String> {
    let text = settings.text.as_bytes();
    match settings.format {
        PayloadFormat::Text => Ok(Bytes::copy_from_slice(text)),
        PayloadFormat::Json => decode::json_value(text)
            .map(|_| Bytes::copy_from_slice(text))
            .map_err(|e| format!("not valid JSON: {e}")),
        PayloadFormat::Xml => {
            decode::xml_pretty(text, 0).map(|_| Bytes::copy_from_slice(text)).map_err(|e| format!("not valid XML: {e}"))
        }
        PayloadFormat::File => file.map(|(_, b)| b.clone()).ok_or_else(|| "drop a file, or choose one".to_string()),
    }
}

impl App {
    fn publish_settings(&mut self) -> &mut PublishSettings {
        &mut self.config.connections[self.active].publish
    }

    /// Loads a file as the payload to send (from a drop or the open dialog).
    pub(super) fn load_send_file(&mut self, name: String, bytes: Bytes) {
        self.log.push(Level::Info, format!("loaded '{name}' ({}) to send", format::human_bytes(bytes.len())));
        self.send.file = Some((name, bytes));
        self.send.error = None;
        self.publish_settings().format = PayloadFormat::File;
        self.config.ui.show_log = true;
        self.config.ui.bottom = crate::config::BottomTab::Send;
    }

    pub(super) fn load_send_path(&mut self, path: PathBuf) {
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        match std::fs::read(&path) {
            Ok(bytes) => self.load_send_file(name, bytes.into()),
            Err(e) => self.log.push(Level::Error, format!("cannot read {}: {e}", path.display())),
        }
    }

    /// Runs a repeating send, and ends reply collection once its time is up;
    /// keeps the UI ticking meanwhile.
    pub(super) fn tick_send(&mut self, ctx: &egui::Context) {
        while let Ok(path) = self.send.picked.1.try_recv() {
            self.load_send_path(path);
        }
        if let Some(r) = &self.send.repeating {
            let now = Instant::now();
            if self.state != State::Connected {
                self.stop_repeat("connection lost");
            } else if r.until.is_some_and(|u| now >= u) {
                self.stop_repeat("done");
            } else if now >= r.next {
                let interval = Duration::from_secs_f32(self.profile().publish.interval_secs.max(MIN_INTERVAL));
                if self.send_now(false) {
                    let r = self.send.repeating.as_mut().expect("still repeating");
                    r.sent += 1;
                    // Keep the cadence, but don't burst to catch up after a stall.
                    r.next = (r.next + interval).max(now);
                } else {
                    self.stop_repeat("send failed");
                }
            }
            if let Some(r) = &self.send.repeating {
                ctx.request_repaint_after(r.next.saturating_duration_since(Instant::now()).min(Duration::from_millis(100)));
            }
        }
        let Some(w) = &self.send.waiting else { return };
        if Instant::now() >= w.deadline {
            let n = self.send.responses.len();
            self.log.push(Level::Info, format!("{n} repl{} on '{}'", if n == 1 { "y" } else { "ies" }, w.filter));
            self.send.waiting = None;
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    pub(super) fn start_repeat(&mut self) {
        let duration = self.profile().publish.duration_secs;
        let now = Instant::now();
        self.send.repeating = Some(Repeating {
            next: now,
            until: (duration > 0.0).then(|| now + Duration::from_secs_f32(duration)),
            sent: 0,
        });
        self.send.responses.clear();
        self.send.selected = None;
    }

    fn stop_repeat(&mut self, why: &str) {
        if let Some(r) = self.send.repeating.take() {
            let level = if why == "done" || why == "stopped" { Level::Info } else { Level::Warn };
            self.log.push(level, format!("repeat {why} after {} send{}", r.sent, if r.sent == 1 { "" } else { "s" }));
        }
    }

    /// Publishes the composed message; returns whether it was queued.
    /// `fresh` starts a new set of replies (a repeat keeps adding to one).
    pub(super) fn send_now(&mut self, fresh: bool) -> bool {
        let settings = self.profile().publish.clone();
        let topic = settings.topic.trim().to_string();
        let checked = check_topic(&topic).and_then(|()| payload(&settings, self.send.file.as_ref()));
        let reply = settings.response_topic.trim().to_string();
        let reply_check = if reply.is_empty() { Ok(()) } else { validate_filter(&reply).map_err(|e| format!("reply topic: {e}")) };
        let payload = match checked.and_then(|p| reply_check.map(|()| p)) {
            Ok(p) => p,
            Err(e) => {
                self.send.error = Some(e);
                return false;
            }
        };
        let Some(conn) = &self.conn else { return false };
        let v5 = conn.is_v5();
        let correlation = (v5 && !reply.is_empty()).then(|| {
            let nanos = chrono::Local::now().timestamp_nanos_opt().unwrap_or_default();
            Bytes::from(format!("{nanos:x}"))
        });
        // Subscribe to the reply topic before publishing, so no reply is missed.
        if fresh {
            self.send.responses.clear();
            self.send.selected = None;
        }
        self.send.waiting = (!reply.is_empty() && settings.timeout_secs > 0.0).then(|| Waiting {
            filter: reply.clone(),
            deadline: Instant::now() + Duration::from_secs_f32(settings.timeout_secs),
            correlation: correlation.clone(),
        });
        self.sync_subscriptions();
        let Some(conn) = &self.conn else { return false };
        let size = payload.len();
        let out = Outgoing {
            topic: topic.clone(),
            qos: settings.qos,
            retain: settings.retain,
            content_type: v5.then(|| content_type(settings.format, &payload)),
            payload,
            // A reply topic with wildcards can't be a response-topic property.
            response_topic: (v5 && !reply.is_empty() && !reply.contains(['+', '#'])).then(|| reply.clone()),
            correlation,
        };
        match conn.publish(out) {
            Ok(()) => {
                self.send.error = None;
                // A repeat logs its start and end, not every send.
                if self.send.repeating.is_none() {
                    let retain = if settings.retain { ", retained" } else { "" };
                    let note = format!("published {} to '{topic}' (QoS {}{retain})", format::human_bytes(size), settings.qos);
                    self.log.push(Level::Info, note);
                }
                true
            }
            Err(e) => {
                self.send.waiting = None;
                self.send.error = Some(e);
                false
            }
        }
    }

    pub(super) fn send_pane(&mut self, ui: &mut egui::Ui) {
        let connected = self.state == State::Connected;
        let repeating = self.send.repeating.is_some();
        let mut send = false;
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);

        // Topic, QoS, retain, Send.
        dialog::right_to_left_row(ui, |ui| {
            let label = if repeating { icons::label(ui.ctx(), icons::STOP, "Stop") } else { icons::label(ui.ctx(), icons::SEND, "Send") };
            let button = ui.add_enabled(connected, egui::Button::new(RichText::new(label).strong()));
            send |= button.on_disabled_hover_text("Connect first").on_hover_text("Ctrl+Enter in the payload").clicked();
            let s = self.publish_settings();
            ui.checkbox(&mut s.retain, "Retain");
            let qos = egui::ComboBox::from_id_salt("send_qos")
                .width(40.0)
                .selected_text(format!("QoS {}", s.qos))
                .show_ui(ui, |ui| {
                    for q in 0..=2u8 {
                        ui.selectable_value(&mut s.qos, q, format!("QoS {q}"));
                    }
                })
                .response;
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let label = ui.label("Topic");
                qos.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, "QoS"));
                ui.add(
                    egui::TextEdit::singleline(&mut s.topic)
                        .hint_text("topic/to/publish")
                        .desired_width(f32::INFINITY)
                        .font(TextStyle::Monospace),
                )
                .labelled_by(label.id);
            });
        });

        // Format, reply topic, timeout.
        ui.horizontal(|ui| {
            let s = self.publish_settings();
            ui.label("Format");
            for (format, label) in [
                (PayloadFormat::Text, "Text"),
                (PayloadFormat::Json, "JSON"),
                (PayloadFormat::Xml, "XML"),
                (PayloadFormat::File, "File"),
            ] {
                ui.radio_value(&mut s.format, format, label);
            }
            ui.separator();
            let label = ui.label("Reply topic");
            ui.add(
                egui::TextEdit::singleline(&mut s.response_topic)
                    .hint_text("none")
                    .desired_width(200.0)
                    .font(TextStyle::Monospace),
            )
            .labelled_by(label.id)
            .on_hover_text(
                "Subscribe here when sending and collect replies until the timeout. \
                 MQTT 5 also sends it as the response topic, with correlation data.",
            );
            let label = ui.label("Timeout");
            ui.add(egui::DragValue::new(&mut s.timeout_secs).range(0.0..=600.0).speed(0.1).suffix(" s"))
                .labelled_by(label.id);
        });
        // Repeat.
        ui.horizontal(|ui| {
            let s = self.publish_settings();
            ui.add_enabled(!repeating, egui::Checkbox::new(&mut s.repeat, "Repeat every"));
            ui.add_enabled(
                s.repeat,
                egui::DragValue::new(&mut s.interval_secs).range(MIN_INTERVAL..=86_400.0).speed(0.05).suffix(" s"),
            );
            ui.add_enabled(s.repeat, egui::Label::new("for"));
            ui.add_enabled(
                s.repeat && !repeating,
                egui::DragValue::new(&mut s.duration_secs)
                    .range(0.0..=86_400.0)
                    .speed(0.5)
                    .custom_formatter(|v, _| if v == 0.0 { "until stopped".into() } else { format!("{v:.1} s") }),
            )
            .on_hover_text("0 repeats until stopped");
            if let Some(r) = &self.send.repeating {
                let left = r.until.map(|u| format!(", {:.1} s left", u.saturating_duration_since(Instant::now()).as_secs_f32()));
                ui.colored_label(ui.visuals().warn_fg_color, format!("repeating: {} sent{}", r.sent, left.unwrap_or_default()));
            }
        });
        if let Some(err) = &self.send.error {
            ui.colored_label(ui.visuals().error_fg_color, err);
        }
        ui.separator();

        // Replies on the right, payload on the left.
        egui::Panel::right("send_replies")
            .resizable(true)
            .default_size(520.0)
            .min_size(160.0)
            .show(ui, |ui| super::fixed_pane(ui, "replies", |ui| self.replies(ui)));
        egui::CentralPanel::no_frame().show(ui, |ui| send |= self.payload_editor(ui));

        if send && connected {
            if repeating {
                self.stop_repeat("stopped");
            } else if self.profile().publish.repeat {
                self.start_repeat();
            } else {
                self.send_now(true);
            }
        }
    }

    /// The payload: a text editor, or the loaded file. Returns true on Ctrl+Enter.
    fn payload_editor(&mut self, ui: &mut egui::Ui) -> bool {
        let format = self.profile().publish.format;
        if format == PayloadFormat::File {
            ui.horizontal(|ui| {
                if ui.button(icons::label(ui.ctx(), icons::FILE, "Choose file…")).clicked() {
                    let (tx, ctx) = (self.send.picked.0.clone(), ui.ctx().clone());
                    std::thread::spawn(move || {
                        if let Some(file) = pollster::block_on(rfd::AsyncFileDialog::new().pick_file()) {
                            let _ = tx.send(file.path().to_path_buf());
                            ctx.request_repaint();
                        }
                    });
                }
                if let Some((name, bytes)) = &self.send.file {
                    ui.label(RichText::new(name).monospace().strong());
                    ui.weak(format::human_bytes(bytes.len()));
                    if ui.small_button(icons::label(ui.ctx(), icons::CLEAR, "Clear")).clicked() {
                        self.send.file = None;
                    }
                }
            });
            let (rect, _) = ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
            let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
            ui.painter().rect_stroke(rect.shrink(4.0), 4.0, stroke, egui::StrokeKind::Inside);
            let hint = match &self.send.file {
                Some(_) => "Drop another file to replace it",
                None => "Drop a file here (or anywhere on the window) to send its bytes",
            };
            let color = ui.visuals().weak_text_color();
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, hint, TextStyle::Body.resolve(ui.style()), color);
            return false;
        }

        if matches!(format, PayloadFormat::Json | PayloadFormat::Xml) {
            ui.horizontal(|ui| {
                if ui.small_button(icons::label(ui.ctx(), icons::PRETTY, "Pretty")).on_hover_text("Reformat with indentation").clicked() {
                    let text = &self.profile().publish.text;
                    let d = &self.config.decoders;
                    let pretty = match format {
                        PayloadFormat::Json => decode::json_value(text.as_bytes()).map(|v| decode::json_pretty(&v, d.json_indent())),
                        _ => decode::xml_pretty(text.as_bytes(), d.xml_indent()),
                    };
                    match pretty {
                        Ok(p) => {
                            self.publish_settings().text = p;
                            self.send.error = None;
                        }
                        Err(e) => self.send.error = Some(e),
                    }
                }
            });
        }
        let editor_id = ui.make_persistent_id("send_payload");
        // Ctrl+Enter sends; take it before the editor turns it into a newline.
        let sent = ui.memory(|m| m.has_focus(editor_id))
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Enter));
        let palette = Palette::for_dark_mode(ui.visuals().dark_mode);
        let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap: f32| {
            let font = TextStyle::Monospace.resolve(ui.style());
            let text = buf.as_str();
            let mut job = match format {
                PayloadFormat::Json if text.len() <= HIGHLIGHT_LIMIT => decode::highlight_json(text, font, &palette),
                PayloadFormat::Xml if text.len() <= HIGHLIGHT_LIMIT => decode::highlight_xml(text, font, &palette),
                _ => decode::plain_job(text, font, &palette),
            };
            job.wrap.max_width = wrap;
            ui.fonts_mut(|f| f.layout_job(job))
        };
        let height = ui.available_height();
        egui::ScrollArea::vertical().id_salt("send_editor").auto_shrink(false).show(ui, |ui| {
            let rows = (height / ui.text_style_height(&TextStyle::Monospace)).max(1.0) as usize;
            ui.add(
                egui::TextEdit::multiline(&mut self.config.connections[self.active].publish.text)
                    .id(editor_id)
                    .code_editor()
                    .desired_rows(rows)
                    .desired_width(f32::INFINITY)
                    .hint_text("payload")
                    .layouter(&mut layouter),
            );
        });
        sent
    }

    fn replies(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.strong("Replies");
            match &self.send.waiting {
                Some(w) => {
                    let left = w.deadline.saturating_duration_since(Instant::now()).as_secs_f32();
                    ui.weak(format!("waiting on '{}', {left:.1} s left", w.filter));
                }
                None if self.profile().publish.response_topic.trim().is_empty() => {
                    ui.weak("set a reply topic to collect replies");
                }
                None => {
                    ui.weak(format!("{}", self.send.responses.len()));
                }
            }
        });
        if self.send.responses.is_empty() {
            return;
        }
        egui::Panel::top("reply_list").resizable(true).default_size(56.0).min_size(30.0).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for (i, (msg, ours)) in self.send.responses.iter().enumerate() {
                    let mark = if *ours { "  (correlated)" } else { "" };
                    let text = format!(
                        "{}  {}  {}{mark}",
                        msg.time.format("%H:%M:%S%.3f"),
                        msg.topic,
                        format::human_bytes(msg.payload.len())
                    );
                    let row = egui::Button::selectable(self.send.selected == Some(i), RichText::new(text).monospace())
                        .min_size(egui::vec2(ui.available_width(), 0.0));
                    if ui.add(row).clicked() {
                        self.send.selected = Some(i);
                    }
                }
            });
        });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let shown = self.send.selected.and_then(|i| self.send.responses.get(i).map(|(m, _)| (i as u64, m)));
            if let Some(what) = self.send.view.show(ui, shown, "Select a reply.", &self.config.decoders)
                && let Some((msg, _)) = self.send.selected.and_then(|i| self.send.responses.get(i))
            {
                self.save(ui.ctx(), what, msg);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_before_sending() {
        assert!(check_topic("").is_err());
        assert!(check_topic("a/+/b").is_err());
        assert!(check_topic("a/b").is_ok());
        let mut s = PublishSettings { format: PayloadFormat::Json, text: "{\"a\":".into(), ..Default::default() };
        assert!(payload(&s, None).unwrap_err().starts_with("not valid JSON"));
        s.text = "{\"a\": 1}".into();
        assert_eq!(payload(&s, None).unwrap(), Bytes::from_static(b"{\"a\": 1}"));
        s.format = PayloadFormat::Xml;
        s.text = "<a><b></a>".into();
        assert!(payload(&s, None).is_err());
        s.format = PayloadFormat::File;
        assert!(payload(&s, None).is_err());
        let file = ("x.bin".to_string(), Bytes::from_static(&[0, 1]));
        assert_eq!(payload(&s, Some(&file)).unwrap(), file.1);
    }

    #[test]
    fn editor_highlighting_tolerates_partial_input() {
        let palette = Palette::for_dark_mode(true);
        let font = egui::FontId::monospace(12.0);
        for text in ["{\"a\": [1, tr", "\"unterminated", "<a b='", "<<>>", "{]}", "\u{e9}\"\\"] {
            let _ = decode::highlight_json(text, font.clone(), &palette);
            let _ = decode::highlight_xml(text, font.clone(), &palette);
        }
    }
}
