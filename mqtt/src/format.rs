//! Text helpers for showing payloads.

use std::fmt::Write;

/// One line of a hex dump, `width` bytes to a line: offset, hex bytes (an
/// extra space after every 8), ASCII column.
pub fn hex_line(data: &[u8], line: usize, width: usize) -> String {
    let start = line * width;
    let chunk = &data[start..(start + width).min(data.len())];
    let mut s = String::with_capacity(12 + width * 4 + width / 8);
    let _ = write!(s, "{start:08x}  ");
    for i in 0..width {
        match chunk.get(i) {
            Some(b) => {
                let _ = write!(s, "{b:02x} ");
            }
            None => s.push_str("   "),
        }
        if i % 8 == 7 && i + 1 < width {
            s.push(' ');
        }
    }
    s.push_str(" |");
    s.extend(chunk.iter().map(|&b| printable(b)));
    s.push('|');
    s
}

fn printable(b: u8) -> char {
    if b.is_ascii_graphic() || b == b' ' { b as char } else { '.' }
}

/// Short single-line preview for the message list.
pub fn preview(data: &[u8], max_chars: usize) -> String {
    let head = &data[..data.len().min(max_chars * 4)];
    let text = match std::str::from_utf8(head) {
        Ok(s) => Some(s),
        // A multi-byte char cut off by the slice is still text.
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&head[..e.valid_up_to()]).ok(),
        Err(_) => None,
    };
    let stripped;
    let text = match text {
        Some(s) if crate::ansi::looks_like_ansi(s) => {
            stripped = crate::ansi::strip(s);
            Some(stripped.as_str())
        }
        other => other,
    };
    match text {
        Some(s) if !looks_binary(s) => s
            .chars()
            .take(max_chars)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect(),
        _ => {
            let mut s = String::new();
            for b in data.iter().take(max_chars / 3) {
                let _ = write!(s, "{b:02x} ");
            }
            s
        }
    }
}

fn looks_binary(s: &str) -> bool {
    s.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

pub fn human_bytes(n: usize) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[unit]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_line_pads_short_chunk() {
        let short = hex_line(b"AB\x00", 0, 16);
        let full = hex_line(b"0123456789abcdef", 0, 16);
        assert!(short.starts_with("00000000  41 42 00 "));
        assert!(short.ends_with("|AB.|"));
        assert_eq!(short.find('|'), full.find('|'));
    }

    #[test]
    fn hex_line_widths() {
        let data: Vec<u8> = (0..40).collect();
        assert_eq!(hex_line(&data, 1, 4), "00000004  04 05 06 07  |....|");
        // A gap after every 8 bytes, not after the last.
        let wide = hex_line(&data, 0, 24);
        assert!(wide.starts_with("00000000  00 01 02 03 04 05 06 07  08 "), "{wide}");
        assert!(wide.contains("0f  10 "), "{wide}");
        assert!(wide.contains("17  |"), "{wide}");
        // A short last line keeps the ASCII column where the full ones have it.
        assert_eq!(hex_line(&data, 1, 24).find('|'), wide.find('|'));
    }

    #[test]
    fn preview_text_and_binary() {
        assert_eq!(preview(b"{\"a\":\n1}", 20), "{\"a\": 1}");
        assert_eq!(preview(&[0, 1, 0xff], 30), "00 01 ff ");
    }

    #[test]
    fn preview_keeps_truncated_utf8() {
        let s = "héllo".as_bytes();
        assert_eq!(preview(&s[..2], 10), "h");
    }

    #[test]
    fn human() {
        assert_eq!(human_bytes(10), "10 B");
        assert_eq!(human_bytes(2048), "2.0 KiB");
    }
}
