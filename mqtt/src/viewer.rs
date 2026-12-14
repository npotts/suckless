//! Payload viewer: Auto / Text / Hex / JSON / XML / Image. (MQTT 5
//! properties have a pane of their own; see `properties`.)
//! Renderings are cached per message, so a frame only re-lays out text when
//! the shown message or the mode changes.

use std::sync::Arc;

use base64::Engine;
use eframe::egui::{self, Galley, RichText, TextStyle, TextureHandle};

use crate::config::Decoders;
use crate::decode::{self, Kind, Palette};
use crate::format;
use crate::mqtt::Message;
use crate::textview::{self, LineSelection};
use crate::icons;

/// Beyond this, text is shown without colours (layout gets slow).
const HIGHLIGHT_LIMIT: usize = 512 * 1024;
const TEXT_LIMIT: usize = 4 * 1024 * 1024;
const TREE_CHILD_LIMIT: usize = 2000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Auto,
    Fixed(Kind),
}

/// What a Save button in the viewer asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Save {
    Payload,
    /// Topic, metadata and payload, as JSON.
    Message,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JsonStyle {
    /// The payload as it came, coloured.
    Colorized,
    Pretty,
    Tree,
}

enum Content {
    Hex,
    Base64,
    /// Text, JSON or XML asked for, but the payload is not UTF-8.
    Binary,
    Text(Arc<Galley>),
    Json { value: serde_json::Value, pretty: Arc<Galley>, raw: Arc<Galley> },
    Image { texture: TextureHandle, size: [usize; 2], format: &'static str },
    /// Could not render as requested; shows why, plus the payload as text.
    Failed { error: String, fallback: Arc<Galley> },
}

struct Cached {
    seq: u64,
    kind: Kind,
    dark: bool,
    decoders: Decoders,
    content: Content,
}

pub struct PayloadView {
    id: &'static str,
    pub mode: Mode,
    json_style: JsonStyle,
    image_fit: bool,
    /// Show a full metadata block above the payload instead of a one-line header.
    pub details: bool,
    cache: Option<Cached>,
    /// Selected lines in the Hex and Base64 views.
    lines: LineSelection,
}

impl PayloadView {
    pub fn new(id: &'static str) -> Self {
        Self { id, mode: Mode::Auto, json_style: JsonStyle::Pretty, image_fit: true, details: false, cache: None, lines: LineSelection::default() }
    }

    pub fn with_details(mut self) -> Self {
        self.details = true;
        self
    }

    /// The view modes, then (with a message shown) Save buttons at the right.
    fn mode_bar(&mut self, ui: &mut egui::Ui, detected: Kind, can_save: bool) -> Option<Save> {
        let auto = format!("Auto ({})", detected.label());
        ui.selectable_value(&mut self.mode, Mode::Auto, auto);
        for kind in [Kind::Text, Kind::Ansi, Kind::Hex, Kind::Base64, Kind::Json, Kind::Xml, Kind::Image] {
            ui.selectable_value(&mut self.mode, Mode::Fixed(kind), kind.label());
        }
        if !can_save {
            return None;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), save_buttons).inner
    }

    /// The mode bar with Save buttons at its right end, or, when too narrow
    /// for both, the Save buttons on a row of their own.
    fn mode_bar_row(&mut self, ui: &mut egui::Ui, detected: Kind) -> Option<Save> {
        const WIDE: f32 = 760.0;
        if ui.available_width() >= WIDE {
            return ui.horizontal(|ui| self.mode_bar(ui, detected, true)).inner;
        }
        ui.horizontal_wrapped(|ui| self.mode_bar(ui, detected, false));
        ui.horizontal(save_buttons).inner
    }

    /// Shows `msg` (sequence number `seq`), or a placeholder when there is
    /// none, laid out as `decoders` says. Returns what a Save button asked for.
    pub fn show(&mut self, ui: &mut egui::Ui, msg: Option<(u64, &Message)>, empty_text: &str, decoders: &Decoders) -> Option<Save> {
        let mut save = None;
        ui.push_id(self.id, |ui| {
            let Some((seq, msg)) = msg else {
                ui.horizontal(|ui| self.mode_bar(ui, Kind::Text, false));
                ui.separator();
                ui.weak(empty_text);
                ui.allocate_space(ui.available_size());
                return;
            };
            let content_type = msg.props.as_ref().and_then(|p| p.content_type.as_deref());
            let detected = decode::detect(&msg.payload, content_type);
            if self.details {
                metadata(ui, msg, detected, content_type);
                ui.separator();
                save = self.mode_bar_row(ui, detected);
            } else {
                save = self.mode_bar_row(ui, detected);
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(&msg.topic).monospace().strong()).truncate().selectable(true));
                });
                ui.label(
                    RichText::new(format!(
                        "{}   {}   QoS {}{}{}",
                        msg.time.format("%Y-%m-%d %H:%M:%S%.3f"),
                        format::human_bytes(msg.payload.len()),
                        msg.qos,
                        if msg.retain { "   retained" } else { "" },
                        if msg.dup { "   dup" } else { "" },
                    ))
                    .weak(),
                );
            }
            ui.separator();

            let kind = match self.mode {
                Mode::Auto => detected,
                Mode::Fixed(kind) => kind,
            };
            let dark = ui.visuals().dark_mode;
            if !self.cache.as_ref().is_some_and(|c| c.seq == seq && c.kind == kind && c.dark == dark && &c.decoders == decoders) {
                let content = render(ui, kind, msg, self.id, decoders);
                self.cache = Some(Cached { seq, kind, dark, decoders: decoders.clone(), content });
                self.lines.clear();
            }
            let content = &self.cache.as_ref().unwrap().content;
            match content {
                Content::Hex => hex(ui, &mut self.lines, &msg.payload, decoders.hex_bytes_per_line()),
                Content::Base64 => base64_view(ui, &mut self.lines, &msg.payload, decoders.base64_bytes_per_line()),
                Content::Binary => {
                    ui.horizontal(|ui| {
                        ui.colored_label(ui.visuals().error_fg_color, "binary payload");
                        ui.weak("not UTF-8; see Hex or Base64");
                    });
                }
                Content::Text(galley) => {
                    if msg.payload.len() > TEXT_LIMIT {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!("showing the first {} only", format::human_bytes(TEXT_LIMIT)),
                        );
                    }
                    galley_view(ui, galley);
                }
                Content::Json { value, pretty, raw } => {
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut self.json_style, JsonStyle::Colorized, "Colorized")
                            .on_hover_text("The payload as it came, coloured");
                        ui.radio_value(&mut self.json_style, JsonStyle::Pretty, "Pretty");
                        ui.radio_value(&mut self.json_style, JsonStyle::Tree, "Tree");
                    });
                    match self.json_style {
                        JsonStyle::Pretty => galley_view(ui, pretty),
                        JsonStyle::Colorized => galley_view(ui, raw),
                        JsonStyle::Tree => {
                            let palette = Palette::for_dark_mode(dark);
                            egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                                json_tree(ui, None, value, ui.scope_id().with(seq), 0, &palette);
                            });
                        }
                    }
                }
                Content::Image { texture, size, format } => {
                    ui.horizontal(|ui| {
                        ui.label(format!("{format}  {} × {}", size[0], size[1]));
                        ui.radio_value(&mut self.image_fit, true, "Fit");
                        ui.radio_value(&mut self.image_fit, false, "1:1");
                    });
                    egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                        let image = egui::Image::from_texture(texture);
                        if self.image_fit {
                            ui.add(image.max_size(ui.available_size()).shrink_to_fit());
                        } else {
                            ui.add(image.fit_to_original_size(1.0));
                        }
                    });
                }
                Content::Failed { error, fallback } => {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                    galley_view(ui, fallback);
                }
            }
        });
        save
    }
}

fn save_buttons(ui: &mut egui::Ui) -> Option<Save> {
    let message = ui.button(icons::label(ui.ctx(), icons::SAVE, "Save message…")).on_hover_text("Topic, metadata and payload as JSON");
    let payload = ui.button(icons::label(ui.ctx(), icons::SAVE, "Save payload…")).on_hover_text("The payload bytes as received");
    if message.clicked() {
        Some(Save::Message)
    } else if payload.clicked() {
        Some(Save::Payload)
    } else {
        None
    }
}

/// Topic on its own line, then the other fields as label/value pairs.
fn metadata(ui: &mut egui::Ui, msg: &Message, detected: Kind, content_type: Option<&str>) {
    let value = |ui: &mut egui::Ui, text: String| {
        ui.add(egui::Label::new(RichText::new(text).monospace()).extend().selectable(true));
    };
    let yes_no = |b: bool| if b { "yes" } else { "no" }.to_string();
    ui.horizontal(|ui| {
        ui.weak("Topic");
        ui.add(egui::Label::new(RichText::new(&msg.topic).monospace().strong()).truncate().selectable(true));
    });
    egui::Grid::new("metadata").num_columns(8).spacing([10.0, 2.0]).show(ui, |ui| {
        ui.weak("Time");
        value(ui, msg.time.format("%Y-%m-%d %H:%M:%S%.3f").to_string());
        ui.weak("Size");
        value(ui, format!("{} ({} bytes)", format::human_bytes(msg.payload.len()), msg.payload.len()));
        ui.weak("QoS");
        value(ui, msg.qos.to_string());
        ui.weak("Retained");
        value(ui, yes_no(msg.retain));
        ui.end_row();

        ui.weak("Age");
        let age = (chrono::Local::now() - msg.time).num_seconds().max(0);
        value(ui, format!("{age} s"));
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        ui.weak("Type");
        value(ui, match content_type {
            Some(ct) => format!("{} ({ct})", detected.label()),
            None => detected.label().to_string(),
        });
        ui.weak("Dup");
        value(ui, yes_no(msg.dup));
        ui.weak("Props");
        value(ui, if msg.props.is_some() { "MQTT 5" } else { "none" }.to_string());
        ui.end_row();
    });
}

fn layout(ui: &egui::Ui, job: egui::text::LayoutJob) -> Arc<Galley> {
    ui.ctx().fonts_mut(|f| f.layout_job(job))
}

fn text_galley(ui: &egui::Ui, payload: &[u8], palette: &Palette) -> Arc<Galley> {
    let shown = &payload[..payload.len().min(TEXT_LIMIT)];
    let font = TextStyle::Monospace.resolve(ui.style());
    layout(ui, decode::plain_job(&String::from_utf8_lossy(shown), font, palette))
}

fn render(ui: &egui::Ui, kind: Kind, msg: &Message, id: &str, decoders: &Decoders) -> Content {
    let palette = Palette::for_dark_mode(ui.visuals().dark_mode);
    let font = TextStyle::Monospace.resolve(ui.style());
    let failed = |error: String| Content::Failed { error, fallback: text_galley(ui, &msg.payload, &palette) };
    let text_kind = matches!(kind, Kind::Text | Kind::Ansi | Kind::Json | Kind::Xml);
    // Checked over the whole payload, before any (costly) text layout.
    if text_kind && std::str::from_utf8(&msg.payload).is_err() {
        return Content::Binary;
    }
    match kind {
        Kind::Hex => Content::Hex,
        Kind::Base64 => Content::Base64,
        Kind::Text => Content::Text(text_galley(ui, &msg.payload, &palette)),
        Kind::Ansi => {
            let shown = &msg.payload[..msg.payload.len().min(TEXT_LIMIT)];
            let text = String::from_utf8_lossy(shown);
            Content::Text(layout(ui, crate::ansi::job(&text, font, &palette, ui.visuals().dark_mode)))
        }
        Kind::Json => match decode::json_value(&msg.payload) {
            Ok(value) => {
                let job = |text: &str| {
                    if text.len() <= HIGHLIGHT_LIMIT {
                        decode::highlight_json(text, font.clone(), &palette)
                    } else {
                        decode::plain_job(text, font.clone(), &palette)
                    }
                };
                let pretty = layout(ui, job(&decode::json_pretty(&value, decoders.json_indent())));
                let shown = &msg.payload[..msg.payload.len().min(TEXT_LIMIT)];
                let raw = layout(ui, job(&String::from_utf8_lossy(shown)));
                Content::Json { value, pretty, raw }
            }
            Err(e) => failed(e),
        },
        Kind::Xml => match decode::xml_pretty(&msg.payload, decoders.xml_indent()) {
            Ok(text) => {
                let job = if text.len() <= HIGHLIGHT_LIMIT {
                    decode::highlight_xml(&text, font, &palette)
                } else {
                    decode::plain_job(&text, font, &palette)
                };
                Content::Text(layout(ui, job))
            }
            Err(e) => failed(e),
        },
        Kind::Image => match decode_image(ui, &msg.payload, id) {
            Ok(content) => content,
            Err(e) => Content::Failed { error: e, fallback: text_galley(ui, &[], &palette) },
        },
    }
}

fn decode_image(ui: &egui::Ui, payload: &[u8], id: &str) -> Result<Content, String> {
    let format = decode::image_format(payload).unwrap_or("image");
    let img = image::load_from_memory(payload).map_err(|e| format!("cannot decode image: {e}"))?;
    let size = [img.width() as usize, img.height() as usize];
    // GPUs cap texture size; downscale for display only.
    let max = ui.ctx().input(|i| i.max_texture_side) as u32;
    let img = if img.width() > max || img.height() > max { img.thumbnail(max, max) } else { img };
    let rgba = img.to_rgba8();
    let color = egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], &rgba);
    let texture = ui.ctx().load_texture(format!("{id}-payload"), color, egui::TextureOptions::LINEAR);
    Ok(Content::Image { texture, size, format })
}

fn galley_view(ui: &mut egui::Ui, galley: &Arc<Galley>) {
    let id = ui.make_persistent_id("payload_text");
    textview::galley_view(ui, id, galley);
}

fn hex(ui: &mut egui::Ui, lines: &mut LineSelection, payload: &[u8], width: usize) {
    let count = payload.len().div_ceil(width);
    let id = ui.make_persistent_id("hex");
    let paint = |ui: &mut egui::Ui, line: usize| {
        let text = RichText::new(format::hex_line(payload, line, width)).monospace();
        ui.add(egui::Label::new(text).extend().selectable(false));
    };
    textview::line_view(ui, id, lines, count, false, paint, |line| format::hex_line(payload, line, width));
}

/// `bytes_per_line`: a multiple of 3, so lines encoded separately join up to
/// the whole encoding; `None` for all on one line.
fn base64_view(ui: &mut egui::Ui, lines: &mut LineSelection, payload: &[u8], bytes_per_line: Option<usize>) {
    let engine = base64::engine::general_purpose::STANDARD;
    ui.horizontal(|ui| {
        let encoded_len = payload.len().div_ceil(3) * 4;
        ui.weak(format!("{encoded_len} characters"));
        if ui.button(icons::label(ui.ctx(), icons::COPY, "Copy all")).clicked() {
            ui.ctx().copy_text(engine.encode(payload));
        }
    });
    let per_line = bytes_per_line.unwrap_or(payload.len()).max(1);
    let count = payload.len().div_ceil(per_line);
    let id = ui.make_persistent_id("base64");
    let paint = |ui: &mut egui::Ui, line: usize| {
        let text = RichText::new(base64_line(payload, line, per_line)).monospace();
        ui.add(egui::Label::new(text).extend().selectable(false));
    };
    textview::line_view(ui, id, lines, count, false, paint, |line| base64_line(payload, line, per_line));
}

fn base64_line(payload: &[u8], line: usize, per_line: usize) -> String {
    let start = line * per_line;
    let chunk = &payload[start..(start + per_line).min(payload.len())];
    base64::engine::general_purpose::STANDARD.encode(chunk)
}

fn json_tree(
    ui: &mut egui::Ui,
    key: Option<&str>,
    value: &serde_json::Value,
    id: egui::Id,
    depth: usize,
    palette: &Palette,
) {
    use serde_json::Value;
    let key_text = |k: &str| RichText::new(k).monospace().color(palette.key);
    match value {
        Value::Object(map) => {
            let title = format!("{}{{{}}}", key.map(|k| format!("{k}  ")).unwrap_or_default(), map.len());
            egui::CollapsingHeader::new(RichText::new(title).monospace())
                .id_salt(id)
                .default_open(depth < 2)
                .show(ui, |ui| {
                    for (k, v) in map.iter().take(TREE_CHILD_LIMIT) {
                        json_tree(ui, Some(k), v, id.with(k), depth + 1, palette);
                    }
                    more(ui, map.len());
                });
        }
        Value::Array(items) => {
            let title = format!("{}[{}]", key.map(|k| format!("{k}  ")).unwrap_or_default(), items.len());
            egui::CollapsingHeader::new(RichText::new(title).monospace())
                .id_salt(id)
                .default_open(depth < 2)
                .show(ui, |ui| {
                    for (i, v) in items.iter().take(TREE_CHILD_LIMIT).enumerate() {
                        json_tree(ui, Some(&i.to_string()), v, id.with(i), depth + 1, palette);
                    }
                    more(ui, items.len());
                });
        }
        scalar => {
            let (text, color) = match scalar {
                Value::String(s) => (format!("{s:?}"), palette.string),
                Value::Number(n) => (n.to_string(), palette.number),
                other => (other.to_string(), palette.keyword),
            };
            ui.horizontal(|ui| {
                if let Some(k) = key {
                    ui.label(key_text(k));
                    ui.label(RichText::new(":").monospace().color(palette.punct));
                }
                ui.add(egui::Label::new(RichText::new(text).monospace().color(color)).selectable(true));
            });
        }
    }
}

fn more(ui: &mut egui::Ui, total: usize) {
    if total > TREE_CHILD_LIMIT {
        ui.weak(format!("… {} more not shown", total - TREE_CHILD_LIMIT));
    }
}

/// A message's MQTT 5 properties, as label/value rows.
pub fn properties(ui: &mut egui::Ui, msg: &Message) {
    let Some(p) = &msg.props else {
        ui.weak("No MQTT 5 properties.");
        return;
    };
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        egui::Grid::new("props").num_columns(2).striped(true).show(ui, |ui| {
            let mut row = |k: &str, v: String| {
                ui.label(k);
                ui.add(egui::Label::new(RichText::new(v).monospace()).selectable(true));
                ui.end_row();
            };
            if let Some(v) = &p.content_type {
                row("Content type", v.clone());
            }
            if let Some(v) = p.payload_format_indicator {
                row("Payload format", if v == 1 { "UTF-8".into() } else { "bytes".into() });
            }
            if let Some(v) = p.message_expiry_interval {
                row("Expiry interval", format!("{v} s"));
            }
            if let Some(v) = &p.response_topic {
                row("Response topic", v.clone());
            }
            if let Some(v) = &p.correlation_data {
                row("Correlation data", format::preview(v, 120));
            }
            if let Some(v) = p.topic_alias {
                row("Topic alias", v.to_string());
            }
            for id in &p.subscription_identifiers {
                row("Subscription id", id.to_string());
            }
            for (k, v) in &p.user_properties {
                row(&format!("User: {k}"), v.clone());
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_lines_join_to_the_whole_encoding() {
        for chars in [4, 76, 77, 1024] {
            let decoders = Decoders { base64_line_chars: chars, ..Decoders::default() };
            let per_line = decoders.base64_bytes_per_line().unwrap();
            for len in [0, 1, 2, 3, 56, 57, 58, 114, 1000] {
                let payload: Vec<u8> = (0..len).map(|i| (i * 7 % 256) as u8).collect();
                let lines = payload.len().div_ceil(per_line);
                let joined: String = (0..lines).map(|l| base64_line(&payload, l, per_line)).collect();
                assert_eq!(joined, base64::engine::general_purpose::STANDARD.encode(&payload), "{chars} chars, len {len}");
                assert!((0..lines).all(|l| base64_line(&payload, l, per_line).len() <= chars), "{chars} chars, len {len}");
            }
        }
        assert_eq!(Decoders { base64_line_chars: 0, ..Decoders::default() }.base64_bytes_per_line(), None);
    }
}
