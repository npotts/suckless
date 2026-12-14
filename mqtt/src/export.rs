//! Saving messages, payloads and the text stream to files. The save dialog
//! and the write run on a worker thread; the outcome goes to the log.

use std::sync::mpsc::Sender;

use base64::Engine;
use eframe::egui;
use serde_json::{Map, Value, json};

use crate::decode::{self, Kind};
use crate::format;
use crate::log::Level;
use crate::mqtt::Message;

/// A file-name-safe version of `topic` (no path separators or odd characters).
fn file_stem(topic: &str) -> String {
    let stem: String = topic
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    let stem = stem.trim_matches(|c| c == '_' || c == '.');
    if stem.is_empty() { "message".into() } else { stem.chars().take(100).collect() }
}

pub fn payload_file_name(msg: &Message) -> String {
    let content_type = msg.props.as_ref().and_then(|p| p.content_type.as_deref());
    let ext = match decode::detect(&msg.payload, content_type) {
        Kind::Json => "json",
        Kind::Xml => "xml",
        Kind::Text | Kind::Ansi => "txt",
        Kind::Image => match decode::image_format(&msg.payload) {
            Some("JPEG") => "jpg",
            Some(f) => return format!("{}.{}", file_stem(&msg.topic), f.to_ascii_lowercase()),
            None => "img",
        },
        Kind::Hex | Kind::Base64 => "bin",
    };
    format!("{}.{ext}", file_stem(&msg.topic))
}

pub fn message_file_name(msg: &Message) -> String {
    format!("{}.message.json", file_stem(&msg.topic))
}

pub fn stream_file_name() -> String {
    format!("text-stream-{}.txt", chrono::Local::now().format("%Y%m%d-%H%M%S"))
}

/// The message as pretty JSON: topic, metadata, MQTT 5 properties, and the
/// payload as text (`payload`) or, when not UTF-8, as `payload_base64`.
pub fn message_json(msg: &Message) -> Vec<u8> {
    let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    let mut obj = Map::new();
    obj.insert("topic".into(), json!(msg.topic));
    obj.insert("time".into(), json!(msg.time.to_rfc3339()));
    obj.insert("qos".into(), json!(msg.qos));
    obj.insert("retain".into(), json!(msg.retain));
    obj.insert("dup".into(), json!(msg.dup));
    if let Some(p) = &msg.props {
        let mut props = Map::new();
        let mut put = |key: &str, value: Option<Value>| {
            if let Some(v) = value {
                props.insert(key.into(), v);
            }
        };
        put("content_type", p.content_type.as_ref().map(|v| json!(v)));
        put("payload_format_indicator", p.payload_format_indicator.map(|v| json!(v)));
        put("message_expiry_interval", p.message_expiry_interval.map(|v| json!(v)));
        put("response_topic", p.response_topic.as_ref().map(|v| json!(v)));
        put("correlation_data_base64", p.correlation_data.as_ref().map(|v| json!(b64(v))));
        put("user_properties", (!p.user_properties.is_empty()).then(|| json!(p.user_properties)));
        put("subscription_identifiers", (!p.subscription_identifiers.is_empty()).then(|| json!(p.subscription_identifiers)));
        obj.insert("properties".into(), Value::Object(props));
    }
    match std::str::from_utf8(&msg.payload) {
        Ok(text) => obj.insert("payload".into(), json!(text)),
        Err(_) => obj.insert("payload_base64".into(), json!(b64(&msg.payload))),
    };
    let mut out = serde_json::to_vec_pretty(&Value::Object(obj)).expect("JSON of plain values");
    out.push(b'\n');
    out
}

/// Asks where to save (native dialog) and writes `data` there, off the UI
/// thread. Cancelling is silent; the result is reported through `notes`.
pub fn save_in_background(ctx: &egui::Context, notes: &Sender<(Level, String)>, name: String, data: Vec<u8>) {
    let (ctx, notes) = (ctx.clone(), notes.clone());
    std::thread::spawn(move || {
        let picked = pollster::block_on(rfd::AsyncFileDialog::new().set_file_name(&name).save_file());
        let Some(handle) = picked else { return };
        let path = handle.path().to_path_buf();
        let note = match std::fs::write(&path, &data) {
            Ok(()) => (Level::Info, format!("saved {} ({})", path.display(), format::human_bytes(data.len()))),
            Err(e) => (Level::Error, format!("cannot save {}: {e}", path.display())),
        };
        let _ = notes.send(note);
        ctx.request_repaint();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(topic: &str, payload: &[u8]) -> Message {
        Message {
            time: chrono::Local::now(),
            topic: topic.into(),
            qos: 1,
            retain: true,
            dup: false,
            payload: payload.to_vec().into(),
            props: None,
        }
    }

    #[test]
    fn names() {
        assert_eq!(payload_file_name(&msg("a/b c/#", b"{\"x\":1}")), "a_b_c.json");
        assert_eq!(payload_file_name(&msg("cam/front", b"\xFF\xD8\xFF\xE0")), "cam_front.jpg");
        assert_eq!(payload_file_name(&msg("/", &[0, 1])), "message.bin");
        assert_eq!(message_file_name(&msg("x", b"")), "x.message.json");
    }

    #[test]
    fn message_json_text_and_binary() {
        let text: Value = serde_json::from_slice(&message_json(&msg("t", b"hi"))).unwrap();
        assert_eq!(text["payload"], "hi");
        assert_eq!(text["qos"], 1);
        assert_eq!(text["retain"], true);
        let bin: Value = serde_json::from_slice(&message_json(&msg("t", &[0xff, 0]))).unwrap();
        assert_eq!(bin["payload_base64"], "/wA=");
        assert!(bin.get("payload").is_none());
    }
}
