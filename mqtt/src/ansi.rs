//! Terminal output (ANSI/VT100 escape codes) to coloured text.
//!
//! Handles SGR styling: the 16 colours plus 256-colour and 24-bit forms,
//! bold (shown as the bright colour), dim, italic, underline, inverse and
//! strikethrough. Other escape sequences (cursor moves, erase, window titles)
//! are dropped. Bare `[0;36m` without the ESC is accepted too, as logs often
//! lose the ESC byte on the way to MQTT.

use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{Color32, FontId, Stroke};

use crate::decode::Palette;

const ESC: char = '\x1b';
/// Longest bare `[...m` taken as a colour code rather than text.
const BARE_SGR_MAX: usize = 24;

/// True when `text` looks like terminal output: an escape sequence, or a
/// bare colour code together with a bare reset.
pub fn looks_like_ansi(text: &str) -> bool {
    text.contains("\x1b[") || ((text.contains("[0m") || text.contains("[m")) && bare_sgr_at(text, 0).is_some())
}

/// Finds the first bare SGR (`[` digits/semicolons `m`) at or after `from`.
fn bare_sgr_at(text: &str, from: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    (from..bytes.len()).find(|&i| bytes[i] == b'[' && bare_sgr_len(&bytes[i..]).is_some())
}

/// Length of a bare SGR at the start of `bytes`, `[` through `m`.
fn bare_sgr_len(bytes: &[u8]) -> Option<usize> {
    let end = bytes.iter().take(BARE_SGR_MAX).position(|&b| b == b'm')?;
    bytes[1..end].iter().all(|b| b.is_ascii_digit() || *b == b';').then_some(end + 1)
}

#[derive(Clone, Copy, PartialEq, Default)]
enum Color {
    #[default]
    Default,
    /// 0-255: 16 named colours, the 6×6×6 cube, then greys.
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, PartialEq, Default)]
struct Style {
    fg: Color,
    bg: Color,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
    strike: bool,
}

impl Style {
    fn apply(&mut self, params: &str) {
        let mut codes = params.split(';').map(|p| p.parse::<u16>().unwrap_or(0));
        // `ESC[m` means reset.
        if params.is_empty() {
            *self = Style::default();
            return;
        }
        while let Some(code) = codes.next() {
            match code {
                0 => *self = Style::default(),
                1 => self.bold = true,
                2 => self.dim = true,
                3 => self.italic = true,
                4 => self.underline = true,
                7 => self.inverse = true,
                9 => self.strike = true,
                21 | 22 => (self.bold, self.dim) = (false, false),
                23 => self.italic = false,
                24 => self.underline = false,
                27 => self.inverse = false,
                29 => self.strike = false,
                30..=37 => self.fg = Color::Indexed((code - 30) as u8),
                39 => self.fg = Color::Default,
                40..=47 => self.bg = Color::Indexed((code - 40) as u8),
                49 => self.bg = Color::Default,
                90..=97 => self.fg = Color::Indexed((code - 90 + 8) as u8),
                100..=107 => self.bg = Color::Indexed((code - 100 + 8) as u8),
                38 | 48 => {
                    let color = match codes.next() {
                        Some(5) => codes.next().map(|n| Color::Indexed(n.min(255) as u8)),
                        Some(2) => {
                            let mut c = || codes.next().unwrap_or(0).min(255) as u8;
                            Some(Color::Rgb(c(), c(), c()))
                        }
                        _ => None,
                    };
                    if let Some(color) = color {
                        if code == 38 {
                            self.fg = color;
                        } else {
                            self.bg = color;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// The 16 named colours, after VS Code's terminal themes.
fn named(index: u8, dark: bool) -> Color32 {
    const DARK: [u32; 16] = [
        0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, //
        0x666666, 0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
    ];
    const LIGHT: [u32; 16] = [
        0x000000, 0xcd3131, 0x00bc00, 0x949800, 0x0451a5, 0xbc05bc, 0x0598bc, 0x555555, //
        0x666666, 0xcd3131, 0x14ce14, 0xb5ba00, 0x0451a5, 0xbc05bc, 0x0598bc, 0xa5a5a5,
    ];
    let rgb = if dark { DARK } else { LIGHT }[index as usize];
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

fn indexed(index: u8, dark: bool) -> Color32 {
    match index {
        0..=15 => named(index, dark),
        16..=231 => {
            let i = index - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Color32::from_rgb(level(i / 36), level(i / 6 % 6), level(i % 6))
        }
        _ => {
            let grey = 8 + (index - 232) * 10;
            Color32::from_rgb(grey, grey, grey)
        }
    }
}

struct Colors<'a> {
    palette: &'a Palette,
    dark: bool,
}

impl Colors<'_> {
    fn resolve(&self, color: Color, bold: bool) -> Option<Color32> {
        match color {
            Color::Default => None,
            // Bold shows as the bright variant, as most terminals do.
            Color::Indexed(i) if bold && i < 8 => Some(named(i + 8, self.dark)),
            Color::Indexed(i) => Some(indexed(i, self.dark)),
            Color::Rgb(r, g, b) => Some(Color32::from_rgb(r, g, b)),
        }
    }

    fn format(&self, style: &Style, font: &FontId) -> TextFormat {
        let mut fg = self.resolve(style.fg, style.bold).unwrap_or(self.palette.text);
        let mut bg = self.resolve(style.bg, false).unwrap_or(Color32::TRANSPARENT);
        if style.inverse {
            let page = if self.dark { Color32::from_gray(0x1b) } else { Color32::WHITE };
            (fg, bg) = (if bg == Color32::TRANSPARENT { page } else { bg }, fg);
        }
        if style.dim {
            fg = fg.gamma_multiply(0.6);
        }
        let line = |on: bool| if on { Stroke::new(1.0, fg) } else { Stroke::NONE };
        TextFormat {
            font_id: font.clone(),
            color: fg,
            background: bg,
            italics: style.italic,
            underline: line(style.underline),
            strikethrough: line(style.strike),
            ..Default::default()
        }
    }
}

enum Piece<'a> {
    Char(char),
    /// SGR parameters, e.g. `0;36`.
    Sgr(&'a str),
}

/// Walks terminal output, yielding shown characters and SGR codes; other
/// escape sequences and control characters (except newline and tab) vanish.
fn scan<'a>(text: &'a str, mut f: impl FnMut(Piece<'a>)) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while let Some(c) = text[i..].chars().next() {
        if c == ESC {
            match bytes.get(i + 1) {
                // CSI: parameters, then one final byte in @..~.
                Some(b'[') => {
                    let start = i + 2;
                    let Some(end) = (start..bytes.len()).find(|&j| (0x40..=0x7e).contains(&bytes[j])) else {
                        return;
                    };
                    if bytes[end] == b'm' {
                        f(Piece::Sgr(&text[start..end]));
                    }
                    i = end + 1;
                }
                // OSC (e.g. window title): up to BEL, or ESC \ (an ESC alone
                // also ends it and starts the next sequence).
                Some(b']') => {
                    let rest = &bytes[i + 2..];
                    i += 2 + match rest.iter().position(|&b| b == 0x07 || b == 0x1b) {
                        Some(p) if rest[p] == 0x1b && rest.get(p + 1) == Some(&b'\\') => p + 2,
                        Some(p) if rest[p] == 0x1b => p,
                        Some(p) => p + 1,
                        None => rest.len(),
                    };
                }
                // Two-character escapes; the second may be any character.
                _ => i += 1 + text[i + 1..].chars().next().map_or(0, char::len_utf8),
            }
            continue;
        }
        if c == '['
            && let Some(len) = bare_sgr_len(&bytes[i..])
        {
            f(Piece::Sgr(&text[i + 1..i + len - 1]));
            i += len;
            continue;
        }
        if !c.is_control() || c == '\n' || c == '\t' {
            f(Piece::Char(c));
        }
        i += c.len_utf8();
    }
}

/// The text with escape codes removed.
pub fn strip(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    scan(text, |piece| {
        if let Piece::Char(c) = piece {
            out.push(c);
        }
    });
    out
}

/// Lays out terminal output with its colours; escape codes are not shown.
pub fn job(text: &str, font: FontId, palette: &Palette, dark: bool) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    append(&mut job, text, &font, palette, dark);
    job
}

/// Appends terminal output to `job` with its colours.
pub fn append(job: &mut LayoutJob, text: &str, font: &FontId, palette: &Palette, dark: bool) {
    let colors = Colors { palette, dark };
    let mut style = Style::default();
    let mut run = String::new();
    scan(text, |piece| match piece {
        Piece::Char(c) => run.push(c),
        Piece::Sgr(params) => {
            if !run.is_empty() {
                job.append(&std::mem::take(&mut run), 0.0, colors.format(&style, font));
            }
            style.apply(params);
        }
    });
    if !run.is_empty() {
        job.append(&run, 0.0, colors.format(&style, font));
    }
}

/// Splits terminal output into lines that each stand alone: a line starts
/// with the codes for the style still in effect from the line before, and
/// escape sequences other than styling are dropped.
pub fn lines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut style = Style::default();
    let mut line = String::new();
    scan(text, |piece| match piece {
        Piece::Char('\n') => {
            out.push(std::mem::take(&mut line));
            if style != Style::default() {
                line = style.sgr();
            }
        }
        Piece::Char(c) => line.push(c),
        Piece::Sgr(params) => {
            style.apply(params);
            line.push_str(&format!("{ESC}[{params}m"));
        }
    });
    out.push(line);
    out
}

impl Color {
    fn sgr(self, base: u16, bright_base: u16, out: &mut Vec<String>) {
        match self {
            Color::Default => {}
            Color::Indexed(i @ 0..8) => out.push((base + i as u16).to_string()),
            Color::Indexed(i @ 8..16) => out.push((bright_base + i as u16 - 8).to_string()),
            Color::Indexed(i) => out.push(format!("{};5;{i}", base + 8)),
            Color::Rgb(r, g, b) => out.push(format!("{};2;{r};{g};{b}", base + 8)),
        }
    }
}

impl Style {
    /// An escape sequence that recreates this style from scratch.
    fn sgr(&self) -> String {
        let mut codes = vec!["0".to_string()];
        for (on, code) in [
            (self.bold, "1"),
            (self.dim, "2"),
            (self.italic, "3"),
            (self.underline, "4"),
            (self.inverse, "7"),
            (self.strike, "9"),
        ] {
            if on {
                codes.push(code.into());
            }
        }
        self.fg.sgr(30, 90, &mut codes);
        self.bg.sgr(40, 100, &mut codes);
        format!("{ESC}[{}m", codes.join(";"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sections(text: &str) -> Vec<(String, TextFormat)> {
        let palette = Palette::for_dark_mode(true);
        let job = job(text, FontId::monospace(12.0), &palette, true);
        job.sections.iter().map(|s| (job.text[s.byte_range.start.0..s.byte_range.end.0].to_string(), s.format.clone())).collect()
    }

    #[test]
    fn colours_and_reset() {
        let s = sections("\x1b[0;36m[D] blah\x1b[0m done");
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].0, "[D] blah");
        assert_eq!(s[0].1.color, named(6, true));
        assert_eq!(s[1].0, " done");
        assert_eq!(s[1].1.color, Palette::for_dark_mode(true).text);
    }

    #[test]
    fn bare_codes_without_esc() {
        let s = sections("[0;36m[D]]blah blah[0m");
        assert_eq!(s[0].0, "[D]]blah blah");
        assert_eq!(s[0].1.color, named(6, true));
        assert!(looks_like_ansi("[0;36m[D]]blah blah[0m"));
        assert!(!looks_like_ansi("plain [text] here"));
    }

    #[test]
    fn extended_colours_and_styles() {
        let s = sections("\x1b[38;5;196;48;2;1;2;3;4;3mX\x1b[1;31mB\x1b[7mI");
        assert_eq!(s[0].1.color, indexed(196, true));
        assert_eq!(s[0].1.background, Color32::from_rgb(1, 2, 3));
        assert!(s[0].1.italics && s[0].1.underline != Stroke::NONE);
        assert_eq!(s[1].1.color, named(9, true), "bold red shows bright red");
        assert_eq!(s[2].1.background, named(9, true), "inverse swaps");
    }

    #[test]
    fn other_sequences_are_dropped() {
        let s = sections("a\x1b[2K\x1b]0;title\x07b\r\nc\x1b[");
        let text: String = s.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(text, "ab\nc");
        assert_eq!(strip("\x1b]2;t\x1b\\x\x1b\u{e9}y[1;31mz"), "xyz");
    }

    #[test]
    fn lines_carry_style_across_breaks() {
        let l = lines("\x1b[1;38;5;200;44mred\nstill\x1b[0m\nplain\x1b[2K");
        assert_eq!(l.len(), 3);
        assert_eq!(l[2], "plain");
        // The second line alone renders in the same style as the end of the first.
        assert_eq!(sections(&l[1])[0].1, sections(&l[0])[0].1);
        assert_eq!(sections(&l[1])[0].0, "still");
    }
}
