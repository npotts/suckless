//! Payload detection and the text renderings used by the viewer.

use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{Color32, FontId};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Text,
    /// Terminal output with ANSI colour codes.
    Ansi,
    Hex,
    Base64,
    Json,
    Xml,
    Image,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Text => "Text",
            Kind::Ansi => "ANSI",
            Kind::Hex => "Hex",
            Kind::Base64 => "Base64",
            Kind::Json => "JSON",
            Kind::Xml => "XML",
            Kind::Image => "Image",
        }
    }
}

/// Best guess at how to show a payload. An MQTT 5 content type wins when present.
pub fn detect(payload: &[u8], content_type: Option<&str>) -> Kind {
    if let Some(ct) = content_type.map(str::to_ascii_lowercase) {
        if ct.contains("json") {
            return Kind::Json;
        }
        if ct.contains("xml") {
            return Kind::Xml;
        }
        if ct.starts_with("image/") {
            return Kind::Image;
        }
        if ct.starts_with("text/") {
            return Kind::Text;
        }
    }
    if image_format(payload).is_some() {
        return Kind::Image;
    }
    let body = strip_bom(payload).trim_ascii_start();
    match body.first() {
        Some(b'{' | b'[') if serde_json::from_slice::<serde::de::IgnoredAny>(payload).is_ok() => {
            return Kind::Json;
        }
        Some(b'<') if std::str::from_utf8(payload).is_ok() => return Kind::Xml,
        _ => {}
    }
    match std::str::from_utf8(payload) {
        Ok(s) if crate::ansi::looks_like_ansi(s) => Kind::Ansi,
        Ok(s) if !s.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) => Kind::Text,
        _ => Kind::Hex,
    }
}

fn strip_bom(data: &[u8]) -> &[u8] {
    data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data)
}

pub fn image_format(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("PNG")
    } else if data.starts_with(b"\xFF\xD8\xFF") {
        Some("JPEG")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("GIF")
    } else if data.starts_with(b"BM") && data.len() > 26 {
        Some("BMP")
    } else if data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some("WebP")
    } else {
        None
    }
}

pub fn json_value(payload: &[u8]) -> Result<serde_json::Value, String> {
    serde_json::from_slice(strip_bom(payload)).map_err(|e| format!("not valid JSON: {e}"))
}

/// `value` laid out with `indent` spaces per level.
pub fn json_pretty(value: &serde_json::Value, indent: usize) -> String {
    use serde::Serialize;
    let pad = " ".repeat(indent);
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(pad.as_bytes()));
    match value.serialize(&mut ser) {
        Ok(()) => String::from_utf8(out).unwrap_or_default(),
        Err(_) => String::new(),
    }
}

/// `payload` re-indented with `indent` spaces per level.
pub fn xml_pretty(payload: &[u8], indent: usize) -> Result<String, String> {
    use quick_xml::events::Event;
    use quick_xml::{Reader, Writer};

    let mut reader = Reader::from_reader(strip_bom(payload));
    reader.config_mut().trim_text(true);
    let mut writer = Writer::new_with_indent(Vec::new(), b' ', indent);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(event) => writer.write_event(event).map_err(|e| format!("XML: {e}"))?,
            Err(e) => return Err(format!("not valid XML at byte {}: {e}", reader.error_position())),
        }
    }
    String::from_utf8(writer.into_inner()).map_err(|e| format!("XML is not UTF-8: {e}"))
}

/// Syntax colours. The seed of the future colour-scheme config.
pub struct Palette {
    pub text: Color32,
    pub key: Color32,
    pub string: Color32,
    pub number: Color32,
    pub keyword: Color32,
    pub punct: Color32,
    pub comment: Color32,
}

impl Palette {
    pub fn for_dark_mode(dark: bool) -> Self {
        if dark {
            Self {
                text: Color32::from_rgb(0xd0, 0xd0, 0xd0),
                key: Color32::from_rgb(0x7c, 0xb7, 0xff),
                string: Color32::from_rgb(0x9c, 0xd6, 0x7c),
                number: Color32::from_rgb(0xe6, 0xb4, 0x6e),
                keyword: Color32::from_rgb(0xd0, 0x8c, 0xe8),
                punct: Color32::from_rgb(0x90, 0x90, 0x90),
                comment: Color32::from_rgb(0x70, 0x70, 0x70),
            }
        } else {
            Self {
                text: Color32::from_rgb(0x20, 0x20, 0x20),
                key: Color32::from_rgb(0x00, 0x3f, 0xa8),
                string: Color32::from_rgb(0x1d, 0x6b, 0x10),
                number: Color32::from_rgb(0x9a, 0x50, 0x00),
                keyword: Color32::from_rgb(0x80, 0x1d, 0x9e),
                punct: Color32::from_rgb(0x60, 0x60, 0x60),
                comment: Color32::from_rgb(0x80, 0x80, 0x80),
            }
        }
    }
}

/// Builds a LayoutJob, merging runs of the same colour into one section.
struct JobBuilder {
    job: LayoutJob,
    font: FontId,
    run: String,
    run_color: Color32,
}

impl JobBuilder {
    fn new(font: FontId, palette: &Palette) -> Self {
        let mut job = LayoutJob::default();
        job.wrap.max_width = f32::INFINITY;
        Self { job, font, run: String::new(), run_color: palette.text }
    }

    fn push(&mut self, text: &str, color: Color32) {
        if color != self.run_color && !self.run.is_empty() {
            self.flush();
        }
        self.run_color = color;
        self.run.push_str(text);
    }

    fn flush(&mut self) {
        let format = TextFormat::simple(self.font.clone(), self.run_color);
        self.job.append(&std::mem::take(&mut self.run), 0.0, format);
    }

    fn finish(mut self) -> LayoutJob {
        self.flush();
        self.job
    }
}

pub fn plain_job(text: &str, font: FontId, palette: &Palette) -> LayoutJob {
    let mut b = JobBuilder::new(font, palette);
    b.push(text, palette.text);
    b.finish()
}

/// Colours already-pretty-printed JSON.
pub fn highlight_json(text: &str, font: FontId, palette: &Palette) -> LayoutJob {
    let mut b = JobBuilder::new(font, palette);
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(bytes.len());
                let rest = text[i..].trim_start_matches([' ', '\t']);
                let color = if rest.starts_with(':') { palette.key } else { palette.string };
                b.push(&text[start..i], color);
            }
            b'-' | b'0'..=b'9' => {
                while i < bytes.len() && matches!(bytes[i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                    i += 1;
                }
                b.push(&text[start..i], palette.number);
            }
            b'a'..=b'z' => {
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                b.push(&text[start..i], palette.keyword);
            }
            _ => {
                let ch_len = text[i..].chars().next().map_or(1, char::len_utf8);
                i += ch_len;
                let color = if bytes[start].is_ascii_whitespace() { b.run_color } else { palette.punct };
                b.push(&text[start..i], color);
            }
        }
    }
    b.finish()
}

/// Colours XML: tags, attribute names, attribute values, comments and text.
pub fn highlight_xml(text: &str, font: FontId, palette: &Palette) -> LayoutJob {
    let mut b = JobBuilder::new(font, palette);
    let mut rest = text;
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            b.push(rest, palette.text);
            break;
        };
        b.push(&rest[..lt], palette.text);
        rest = &rest[lt..];
        if rest.starts_with("<!--") {
            let end = rest.find("-->").map_or(rest.len(), |e| e + 3);
            b.push(&rest[..end], palette.comment);
            rest = &rest[end..];
            continue;
        }
        let end = tag_end(rest);
        highlight_tag(&rest[..end], &mut b, palette);
        rest = &rest[end..];
    }
    b.finish()
}

/// Index just past the `>` closing the tag at the start of `s`, skipping quoted values.
fn tag_end(s: &str) -> usize {
    let mut quote = None;
    for (i, c) in s.char_indices().skip(1) {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '>') => return i + 1,
            _ => {}
        }
    }
    s.len()
}

fn highlight_tag(tag: &str, b: &mut JobBuilder, palette: &Palette) {
    // `<name`, `</name`, `<?name` or `<!name`, then attributes, then `>` or `/>`.
    let prefix = if tag[1..].starts_with(['/', '?', '!']) { 2 } else { 1 };
    let name_end = tag[prefix..]
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .map_or(tag.len(), |i| i + prefix);
    b.push(&tag[..name_end], palette.key);
    let mut rest = &tag[name_end..];
    while !rest.is_empty() {
        let c = rest.chars().next().unwrap();
        if c == '"' || c == '\'' {
            let close = rest[1..].find(c).map_or(rest.len(), |i| i + 2);
            b.push(&rest[..close], palette.string);
            rest = &rest[close..];
        } else if c.is_alphabetic() || c == '_' || c == ':' {
            let end = rest.find(|c: char| c == '=' || c.is_whitespace() || c == '>' || c == '/').unwrap_or(rest.len());
            b.push(&rest[..end], palette.keyword);
            rest = &rest[end..];
        } else {
            let len = c.len_utf8();
            let color = if c.is_whitespace() { b.run_color } else { palette.key };
            b.push(&rest[..len], color);
            rest = &rest[len..];
        }
    }
}

/// Topic filter rules from the MQTT spec: `#` only as the last level,
/// `+` only as a whole level.
pub fn validate_filter(filter: &str) -> Result<(), &'static str> {
    let levels: Vec<&str> = filter.split('/').collect();
    for (i, level) in levels.iter().enumerate() {
        if level.contains('#') && (*level != "#" || i != levels.len() - 1) {
            return Err("'#' must be the whole last level");
        }
        if level.contains('+') && *level != "+" {
            return Err("'+' must be a whole level");
        }
    }
    Ok(())
}

/// MQTT topic filter matching, including the rule that wildcards at the first
/// level do not match `$`-prefixed topics such as `$SYS/...`.
pub fn topic_matches(filter: &str, topic: &str) -> bool {
    if topic.starts_with('$') && (filter.starts_with('#') || filter.starts_with('+')) {
        return false;
    }
    let mut f = filter.split('/');
    let mut t = topic.split('/');
    loop {
        match (f.next(), t.next()) {
            (Some("#"), _) => return true,
            (Some("+"), Some(_)) => {}
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_kinds() {
        assert_eq!(detect(br#" {"a": 1}"#, None), Kind::Json);
        assert_eq!(detect(b"[1, 2", None), Kind::Text);
        assert_eq!(detect(b"<a x='1'/>", None), Kind::Xml);
        assert_eq!(detect(b"\x89PNG\r\n\x1a\n....", None), Kind::Image);
        assert_eq!(detect(b"hello\nworld", None), Kind::Text);
        assert_eq!(detect(&[0, 159, 146, 150], None), Kind::Hex);
        assert_eq!(detect(b"42", Some("application/json")), Kind::Json);
        assert_eq!(detect(b"\x1b[0;36m[D] up\x1b[0m", None), Kind::Ansi);
        assert_eq!(detect(b"[0;36m[D]]blah blah[0m", None), Kind::Ansi);
    }

    #[test]
    fn json_keeps_key_order_and_number_text() {
        let v = json_value(br#"{"z": 1.10, "a": 12345678901234567890123}"#).unwrap();
        assert_eq!(json_pretty(&v, 2), "{\n  \"z\": 1.10,\n  \"a\": 12345678901234567890123\n}");
        assert_eq!(json_pretty(&v, 4), "{\n    \"z\": 1.10,\n    \"a\": 12345678901234567890123\n}");
    }

    #[test]
    fn xml_pretty_and_errors() {
        assert_eq!(xml_pretty(b"<a><b x=\"1\">t</b></a>", 2).unwrap(), "<a>\n  <b x=\"1\">t</b>\n</a>");
        assert_eq!(xml_pretty(b"<a><b x=\"1\">t</b></a>", 4).unwrap(), "<a>\n    <b x=\"1\">t</b>\n</a>");
        assert!(xml_pretty(b"<a><b></a>", 2).is_err());
    }

    #[test]
    fn highlighting_keeps_all_text() {
        let p = Palette::for_dark_mode(true);
        let json = "{\n  \"k\": \"v \\\" x\",\n  \"n\": -1.5e3,\n  \"t\": [true, null],\n  \"é\": \"ü\"\n}";
        assert_eq!(highlight_json(json, FontId::monospace(12.0), &p).text, json);
        let xml = "<?xml version=\"1.0\"?>\n<a x='1' y=\"a>b\">\n  <!-- c -->\n  <b/>text é</a>";
        assert_eq!(highlight_xml(xml, FontId::monospace(12.0), &p).text, xml);
    }

    #[test]
    fn filters() {
        for ok in ["#", "a/#", "a/+/c", "+", "a/b", "/"] {
            assert!(validate_filter(ok).is_ok(), "{ok}");
        }
        for bad in ["a#", "a/#/b", "a+/b", "#/a"] {
            assert!(validate_filter(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn topics() {
        assert!(topic_matches("#", "a/b"));
        assert!(topic_matches("a/#", "a"));
        assert!(topic_matches("a/+/c", "a/b/c"));
        assert!(!topic_matches("a/+/c", "a/b/d"));
        assert!(!topic_matches("a/b", "a/b/c"));
        assert!(!topic_matches("#", "$SYS/x"));
        assert!(topic_matches("$SYS/#", "$SYS/x"));
        assert!(topic_matches("+/+", "/x"));
    }
}
