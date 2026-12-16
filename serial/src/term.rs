//! A small terminal screen: enough of VT100 to show a shell or a debug
//! console (SGR colours, CR, LF, BS, TAB, erase line/screen). Bytes go in
//! unframed, straight from the port.

use std::collections::VecDeque;

use eframe::egui::{Color32, FontId, text::LayoutJob, TextFormat};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    /// 0–15 ANSI colour, or None for the default.
    pub fg: Option<u8>,
    pub bold: bool,
    /// Shown as ⟨0x..⟩ (a non-printable byte), not a real character.
    pub ctrl: bool,
    /// Typed locally (local echo), not received.
    pub echo: bool,
}

#[derive(Clone, Copy)]
pub struct Cell {
    pub ch: char,
    pub style: Style,
}

enum Esc {
    None,
    Esc,
    Csi(String),
}

pub struct Term {
    pub lines: VecDeque<Vec<Cell>>,
    /// Cursor row as an index into `lines`, and column.
    pub row: usize,
    pub col: usize,
    style: Style,
    esc: Esc,
    utf8: Vec<u8>,
    pub show_ctrl: bool,
    max_lines: usize,
}

impl Term {
    pub fn new() -> Self {
        let mut lines = VecDeque::new();
        lines.push_back(Vec::new());
        Self { lines, row: 0, col: 0, style: Style::default(), esc: Esc::None, utf8: Vec::new(), show_ctrl: false, max_lines: 10_000 }
    }

    pub fn clear(&mut self) {
        let show_ctrl = self.show_ctrl;
        *self = Self::new();
        self.show_ctrl = show_ctrl;
    }

    fn put(&mut self, ch: char, style: Style) {
        let line = &mut self.lines[self.row];
        let cell = Cell { ch, style };
        if self.col < line.len() {
            line[self.col] = cell;
        } else {
            while line.len() < self.col {
                line.push(Cell { ch: ' ', style: Style::default() });
            }
            line.push(cell);
        }
        self.col += 1;
    }

    fn newline(&mut self) {
        self.row += 1;
        if self.row >= self.lines.len() {
            self.lines.push_back(Vec::new());
        }
        if self.lines.len() > self.max_lines {
            self.lines.pop_front();
            self.row -= 1;
        }
    }

    fn ctrl(&mut self, b: u8) {
        if self.show_ctrl {
            for ch in format!("⟨{b:02X}⟩").chars() {
                self.put(ch, Style { ctrl: true, ..Default::default() });
            }
        }
    }

    /// Text typed locally, shown when local echo is on.
    pub fn echo(&mut self, bytes: &[u8]) {
        let saved = self.style;
        self.style = Style { echo: true, ..Default::default() };
        self.feed(bytes);
        self.style = saved;
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            match std::mem::replace(&mut self.esc, Esc::None) {
                Esc::Esc => {
                    if b == b'[' {
                        self.esc = Esc::Csi(String::new());
                    }
                    continue;
                }
                Esc::Csi(mut params) => {
                    if (0x40..=0x7e).contains(&b) {
                        self.csi(&params, b as char);
                    } else {
                        params.push(b as char);
                        self.esc = Esc::Csi(params);
                    }
                    continue;
                }
                Esc::None => {}
            }
            if !self.utf8.is_empty() || b >= 0x80 {
                self.utf8.push(b);
                let need = match self.utf8[0] {
                    0xc0..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0..=0xf7 => 4,
                    _ => 1,
                };
                if self.utf8.len() >= need {
                    let bytes = std::mem::take(&mut self.utf8);
                    match std::str::from_utf8(&bytes) {
                        Ok(s) => s.chars().for_each(|c| self.put(c, self.style)),
                        Err(_) => bytes.iter().for_each(|&b| self.ctrl(b)),
                    }
                }
                continue;
            }
            match b {
                0x1b => self.esc = Esc::Esc,
                b'\r' => self.col = 0,
                b'\n' => self.newline(),
                0x08 => self.col = self.col.saturating_sub(1),
                b'\t' => self.col = (self.col / 8 + 1) * 8,
                0x07 => {}
                0x20..=0x7e => self.put(b as char, self.style),
                _ => self.ctrl(b),
            }
        }
    }

    fn csi(&mut self, params: &str, cmd: char) {
        let nums: Vec<u32> = params.split(';').map(|p| p.parse().unwrap_or(0)).collect();
        match cmd {
            'm' => {
                for &n in &nums {
                    match n {
                        0 => self.style = Style { echo: self.style.echo, ..Default::default() },
                        1 => self.style.bold = true,
                        22 => self.style.bold = false,
                        30..=37 => self.style.fg = Some((n - 30) as u8),
                        39 => self.style.fg = None,
                        90..=97 => self.style.fg = Some((n - 90 + 8) as u8),
                        _ => {}
                    }
                }
            }
            'K' => self.lines[self.row].truncate(self.col),
            'J' if nums.first() == Some(&2) => {
                // Clear screen: start a fresh page, keeping the scrollback.
                self.lines.push_back(Vec::new());
                self.row = self.lines.len() - 1;
                self.col = 0;
            }
            'H' => self.col = 0,
            'D' => self.col = self.col.saturating_sub(nums[0].max(1) as usize),
            'C' => self.col += nums[0].max(1) as usize,
            _ => {}
        }
    }

    pub fn line_job(&self, index: usize, font: &FontId, dark: bool, default: Color32) -> LayoutJob {
        let mut job = LayoutJob::default();
        let line = &self.lines[index];
        let mut i = 0;
        while i < line.len() {
            let style = line[i].style;
            let mut text = String::new();
            while i < line.len() && line[i].style == style {
                text.push(line[i].ch);
                i += 1;
            }
            let mut color = match style.fg {
                Some(c) => ansi_color(c, style.bold, dark),
                None => default,
            };
            if style.ctrl {
                color = Color32::from_rgb(200, 120, 220);
            }
            let mut fmt = TextFormat::simple(font.clone(), color);
            if style.echo {
                fmt.background = if dark { Color32::from_rgb(40, 55, 75) } else { Color32::from_rgb(220, 232, 250) };
            }
            job.append(&text, 0.0, fmt);
        }
        if line.is_empty() {
            job.append(" ", 0.0, TextFormat::simple(font.clone(), default));
        }
        job
    }
}

fn ansi_color(c: u8, bold: bool, dark: bool) -> Color32 {
    let c = if bold && c < 8 { c + 8 } else { c };
    let (d, l): ([u8; 3], [u8; 3]) = match c {
        0 => ([80, 80, 80], [0, 0, 0]),
        1 => ([224, 108, 117], [180, 30, 30]),
        2 => ([152, 195, 121], [30, 130, 30]),
        3 => ([229, 192, 123], [150, 110, 0]),
        4 => ([97, 175, 239], [30, 70, 190]),
        5 => ([198, 120, 221], [150, 40, 160]),
        6 => ([86, 182, 194], [0, 130, 140]),
        7 => ([200, 200, 200], [90, 90, 90]),
        8 => ([128, 128, 128], [100, 100, 100]),
        9 => ([255, 130, 140], [220, 40, 40]),
        10 => ([170, 230, 140], [40, 160, 40]),
        11 => ([255, 220, 140], [180, 130, 0]),
        12 => ([130, 200, 255], [40, 90, 220]),
        13 => ([230, 150, 250], [180, 50, 190]),
        14 => ([120, 220, 230], [0, 150, 160]),
        _ => ([255, 255, 255], [40, 40, 40]),
    };
    let [r, g, b] = if dark { d } else { l };
    Color32::from_rgb(r, g, b)
}
