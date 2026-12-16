//! The window: port tabs, the settings bar, the views, the Log / Send pane
//! and the status bar. Each tab's port runs on its own worker thread (see
//! `port`); this side sends it commands and draws what it reports.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Key, KeyboardShortcut, RichText, TextStyle};
use egui_extras::{Column, TableBuilder};
use egui_plot::{Legend, Line, Plot, PlotPoints};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::capture::{self, Capture};
use crate::config::{self, CaptureDefaults, Config, Macro, TabConfig};
use crate::framer::{self, Flags, LineEnd};
use crate::hexview::{self, HexStream};
use crate::keys::{self, Action};
use crate::theme::{self, ColorTheme};
use crate::port::{self, Command, Connection, Envelope, Event, PortInfo};
use crate::term::Term;

const MAX_FRAMES: usize = 20_000;
const MAX_POINTS: usize = 20_000;
const SAVE_DELAY: Duration = Duration::from_millis(500);

// ---------------------------------------------------------------- model

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dir {
    Rx,
    Tx,
}

#[derive(Clone)]
struct Frame {
    seq: u64,
    /// Seconds since the app started (for the plot and Δt).
    t: f64,
    dt: f64,
    wall: String,
    dir: Dir,
    data: Vec<u8>,
    flags: Flags,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Parity {
    None,
    Even,
    Odd,
}

impl Parity {
    const ALL: [Parity; 3] = [Parity::None, Parity::Even, Parity::Odd];
    fn letter(self) -> &'static str {
        match self {
            Parity::None => "N",
            Parity::Even => "E",
            Parity::Odd => "O",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Parity::None => "None",
            Parity::Even => "Even",
            Parity::Odd => "Odd",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Flow {
    None,
    RtsCts,
    XonXoff,
}

impl Flow {
    const ALL: [Flow; 3] = [Flow::None, Flow::RtsCts, Flow::XonXoff];
    fn label(self) -> &'static str {
        match self {
            Flow::None => "None",
            Flow::RtsCts => "RTS/CTS",
            Flow::XonXoff => "XON/XOFF",
        }
    }
}

/// What gets appended to a line sent from the Terminal's input line or the Send pane.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum SendEnd {
    None,
    Lf,
    Cr,
    CrLf,
}

impl SendEnd {
    const ALL: [SendEnd; 4] = [SendEnd::None, SendEnd::Lf, SendEnd::Cr, SendEnd::CrLf];
    fn label(self) -> &'static str {
        match self {
            SendEnd::None => "No ending",
            SendEnd::Lf => "LF",
            SendEnd::Cr => "CR",
            SendEnd::CrLf => "CRLF",
        }
    }
    fn bytes(self) -> &'static [u8] {
        match self {
            SendEnd::None => b"",
            SendEnd::Lf => b"\n",
            SendEnd::Cr => b"\r",
            SendEnd::CrLf => b"\r\n",
        }
    }
}

/// A port's settings (everything in the settings bar and "More settings").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    baud: u32,
    data_bits: u8,
    parity: Parity,
    stop_bits: u8,
    flow: Flow,
    framer: framer::Kind,
    max_len: usize,
    flush_ms: f64,
    send_end: SendEnd,
    local_echo: bool,
    tx_in_table: bool,
    reconnect: bool,
}

impl Default for Profile {
    fn default() -> Self {
        Profile {
            baud: 115_200,
            data_bits: 8,
            parity: Parity::None,
            stop_bits: 1,
            flow: Flow::None,
            framer: framer::Kind::Line(LineEnd::CrLf),
            max_len: 4096,
            flush_ms: 1000.0,
            send_end: SendEnd::CrLf,
            local_echo: false,
            tx_in_table: true,
            reconnect: true,
        }
    }
}

impl Profile {
    /// What the port worker needs.
    fn port_settings(&self, dtr: bool, rts: bool) -> port::Settings {
        port::Settings {
            baud: self.baud,
            data_bits: self.data_bits,
            parity: match self.parity {
                Parity::None => port::Parity::None,
                Parity::Even => port::Parity::Even,
                Parity::Odd => port::Parity::Odd,
            },
            stop_bits: self.stop_bits,
            flow: match self.flow {
                Flow::None => port::Flow::None,
                Flow::RtsCts => port::Flow::RtsCts,
                Flow::XonXoff => port::Flow::XonXoff,
            },
            framer: self.framer,
            max_len: self.max_len,
            flush_ms: self.flush_ms,
            reconnect: self.reconnect,
            dtr,
            rts,
        }
    }

    fn summary(&self) -> String {
        format!("{} {}{}{}", self.baud, self.data_bits, self.parity.letter(), self.stop_bits)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PortState {
    Opening,
    Open,
    /// Gone (or not there yet); the worker reopens it when it appears.
    Waiting,
    Closed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum View {
    Observe,
    Monitor,
    Terminal,
    Plot,
    Hex,
}

const VIEWS: [(View, &str, &str, Action); 5] = [
    (View::Observe, "🔍", "Observe", Action::ViewObserve),
    (View::Monitor, "👁", "Monitor", Action::ViewMonitor),
    (View::Terminal, "🖳", "Terminal", Action::ViewTerminal),
    (View::Plot, "📈", "Plot", Action::ViewPlot),
    (View::Hex, "🔢", "Hex", Action::ViewHex),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Auto,
    Text,
    Hex,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SendFormat {
    Text,
    Escaped,
    Hex,
}

/// A Plot value as saved: the name, regex and whether it is drawn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParserConfig {
    pub name: String,
    pub pattern: String,
    pub enabled: bool,
}

struct Parser {
    name: String,
    pattern: String,
    enabled: bool,
    re: Result<Regex, String>,
    points: Vec<[f64; 2]>,
}

impl Parser {
    fn new(name: &str, pattern: &str, enabled: bool) -> Self {
        Self { name: name.into(), pattern: pattern.into(), enabled, re: compile(pattern), points: Vec::new() }
    }
}

fn compile(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string().lines().last().unwrap_or("bad regex").to_string())
}

/// An upload in progress (the worker paces it and reports back).
struct Upload {
    name: String,
    sent: usize,
    total: usize,
}

struct SendPane {
    format: SendFormat,
    text: String,
    error: Option<String>,
    repeat: bool,
    interval: f64,
    next: f64,
    sent: u64,
    wait: bool,
    wait_secs: f64,
    wait_regex: String,
    waiting_until: Option<f64>,
    replies: Vec<Frame>,
}

struct Tab {
    id: u64,
    /// The device path, like /dev/ttyUSB0 (it can change when a USB device comes back).
    path: String,
    /// The USB serial number, to find the device again under another path.
    serial_number: Option<String>,
    profile: Profile,
    conn: Option<Connection>,
    state: PortState,
    /// Why it is closed or waiting, for the status bar.
    status: String,
    view: View,

    frames: VecDeque<Frame>,
    next_seq: u64,
    last_t: f64,
    selected: Option<u64>,
    filter: String,
    filter_parsed: (String, Result<Vec<FilterTerm>, String>),
    autoscroll: bool,
    view_mode: ViewMode,

    paused: bool,
    held: Vec<Frame>,
    held_term: Vec<u8>,

    monitor_filter: String,

    term: Term,
    term_input: String,
    history: Vec<String>,
    history_pos: Option<usize>,
    upload: Option<Upload>,
    upload_dialog: Option<UploadDialog>,
    line_delay_ms: f64,
    byte_delay_ms: f64,

    parsers: Vec<Parser>,
    plot_window: f64,

    send: SendPane,

    dtr: bool,
    rts: bool,
    lines: port::Lines,
    /// Line errors counted by the driver, where it counts them.
    errors: Option<port::Errors>,

    rx_bytes: u64,
    tx_bytes: u64,
    rate: f64,
    rate_bytes: u64,
    rate_since: f64,
    /// Data arrived while another tab was showing.
    unseen: bool,

    hex: HexStream,
    hex_follow: bool,
    /// Raw chunks held while paused, for the Hex view.
    held_hex: Vec<(f64, String, hexview::Dir, Vec<u8>)>,

    capture: Option<Capture>,
    capture_dialog: Option<CaptureDialog>,
    /// Why the capture stopped on its own, for the log.
    capture_failed: Option<String>,
}

struct CaptureDialog {
    path: String,
    format: capture::Format,
    include_tx: bool,
    error: Option<String>,
}

struct UploadDialog {
    path: String,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Info,
    Warn,
    Error,
}

struct LogLine {
    wall: String,
    port: String,
    level: Level,
    text: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Bottom {
    Log,
    Send,
}

pub struct App {
    start: Instant,
    ctx: egui::Context,
    /// Ports found on the system, refreshed every few seconds.
    ports: Vec<PortInfo>,
    ports_rx: Receiver<Vec<PortInfo>>,
    /// Typed into the port dropdown, for ports that aren't listed (ptys, symlinks).
    other_path: String,
    events_tx: Sender<Envelope>,
    events_rx: Receiver<Envelope>,
    generation: u64,
    /// Files picked in the (background) open dialog, for a tab's upload.
    picked: (Sender<(u64, PathBuf)>, Receiver<(u64, PathBuf)>),
    tabs: Vec<Tab>,
    current: usize,
    next_id: u64,
    /// The "More settings" window for the current tab.
    more_open: bool,
    show_bottom: bool,
    bottom: Bottom,
    log: Vec<LogLine>,
    term_focused: bool,
    /// Leave the Terminal was pressed: it gives up the keyboard next frame.
    leave_terminal: bool,

    config_path: Option<PathBuf>,
    /// The config as last loaded or saved; a different snapshot means unsaved changes.
    saved: Config,
    dirty_since: Option<Instant>,
    save_error: Option<String>,
    theme: String,
    opacity: f32,
    themes: Vec<ColorTheme>,
    applied_look: Option<(String, f32)>,
    keys: BTreeMap<String, String>,
    macros: Vec<Macro>,
    capture_defaults: CaptureDefaults,
    settings_open: bool,
    settings_page: SettingsPage,
    /// Waiting for a key press to assign.
    recording: Option<Recording>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    Appearance,
    Keys,
    Macros,
    Capture,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Recording {
    Action(Action),
    Macro(usize),
}

// ---------------------------------------------------------------- filter

enum FilterKind {
    Word(String),
    Re(Regex),
    Dir(Dir),
    LenGt(usize),
    LenLt(usize),
    Hex(Vec<u8>),
    Flag(&'static str),
}

struct FilterTerm {
    neg: bool,
    kind: FilterKind,
}

const FILTER_HELP: &str = "Space-separated terms; a frame must match all of them.\n\
    word — the text contains it (any case)\n\
    /regex/ — a regex on the text\n\
    dir:rx  dir:tx — direction\n\
    len:>20  len:<8 — length in bytes\n\
    hex:0D0A — contains these bytes\n\
    flag:partial  flag:truncated\n\
    -term — leave out what the term matches";

fn parse_filter(text: &str) -> Result<Vec<FilterTerm>, String> {
    let mut out = Vec::new();
    for word in text.split_whitespace() {
        let (neg, w) = match word.strip_prefix('-') {
            Some(rest) if !rest.is_empty() => (true, rest),
            _ => (false, word),
        };
        let kind = if let Some(re) = w.strip_prefix('/').and_then(|r| r.strip_suffix('/')) {
            FilterKind::Re(Regex::new(re).map_err(|_| format!("bad regex /{re}/"))?)
        } else if let Some(d) = w.strip_prefix("dir:") {
            match d {
                "rx" => FilterKind::Dir(Dir::Rx),
                "tx" => FilterKind::Dir(Dir::Tx),
                _ => return Err(format!("dir: takes rx or tx, not '{d}'")),
            }
        } else if let Some(n) = w.strip_prefix("len:>") {
            FilterKind::LenGt(n.parse().map_err(|_| format!("bad length '{n}'"))?)
        } else if let Some(n) = w.strip_prefix("len:<") {
            FilterKind::LenLt(n.parse().map_err(|_| format!("bad length '{n}'"))?)
        } else if let Some(h) = w.strip_prefix("hex:") {
            FilterKind::Hex(parse_hex(h)?)
        } else if let Some(f) = w.strip_prefix("flag:") {
            match f {
                "partial" => FilterKind::Flag("partial"),
                "truncated" => FilterKind::Flag("truncated"),
                _ => return Err(format!("unknown flag '{f}'")),
            }
        } else {
            FilterKind::Word(w.to_lowercase())
        };
        out.push(FilterTerm { neg, kind });
    }
    Ok(out)
}

fn frame_matches(f: &Frame, terms: &[FilterTerm]) -> bool {
    terms.iter().all(|t| {
        let hit = match &t.kind {
            FilterKind::Word(w) => String::from_utf8_lossy(&f.data).to_lowercase().contains(w),
            FilterKind::Re(re) => re.is_match(&String::from_utf8_lossy(&f.data)),
            FilterKind::Dir(d) => f.dir == *d,
            FilterKind::LenGt(n) => f.data.len() > *n,
            FilterKind::LenLt(n) => f.data.len() < *n,
            FilterKind::Hex(h) => !h.is_empty() && f.data.windows(h.len()).any(|w| w == h.as_slice()),
            FilterKind::Flag(name) => match *name {
                "partial" => f.flags.partial,
                _ => f.flags.truncated,
            },
        };
        hit != t.neg
    })
}

// ---------------------------------------------------------------- bytes

fn parse_hex(text: &str) -> Result<Vec<u8>, String> {
    let digits: String = text.chars().filter(|c| !c.is_whitespace() && *c != ',').collect();
    let digits = digits.replace("0x", "").replace("0X", "");
    if digits.len() % 2 != 0 {
        return Err("hex needs an even number of digits".into());
    }
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).map_err(|_| format!("'{}' is not hex", &digits[i..i + 2])))
        .collect()
}

pub fn parse_escaped(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            let mut buf = [0; 4];
            out.extend(c.encode_utf8(&mut buf).bytes());
            continue;
        }
        match chars.next() {
            Some('r') => out.push(b'\r'),
            Some('n') => out.push(b'\n'),
            Some('t') => out.push(b'\t'),
            Some('0') => out.push(0),
            Some('e') => out.push(0x1b),
            Some('\\') => out.push(b'\\'),
            Some('x') => {
                let h: String = chars.by_ref().take(2).collect();
                out.push(u8::from_str_radix(&h, 16).map_err(|_| format!("bad escape \\x{h}"))?);
            }
            Some(o) => return Err(format!("unknown escape \\{o}")),
            None => return Err("a trailing \\".into()),
        }
    }
    Ok(out)
}

fn is_texty(data: &[u8]) -> bool {
    std::str::from_utf8(data).is_ok_and(|s| s.chars().all(|c| !c.is_control() || matches!(c, '\t' | '\x1b' | '\r' | '\n')))
}

/// One-line preview for the table.
fn preview(data: &[u8]) -> String {
    if is_texty(data) {
        let s = String::from_utf8_lossy(data);
        strip_ansi(&s).replace('\t', "→").replace('\r', "\\r").replace('\n', "\\n")
    } else {
        data.iter().take(64).map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")
    }
}

/// Text with control characters written as escapes (\r, \n, \e, \xHH), for capture files.
fn escape_text(data: &[u8]) -> String {
    let mut out = String::new();
    for c in String::from_utf8_lossy(data).chars() {
        match c {
            '\r' => out += "\\r",
            '\n' => out += "\\n",
            '\t' => out += "\\t",
            '\x1b' => out += "\\e",
            '\\' => out += "\\\\",
            c if c.is_control() => out += &format!("\\x{:02X}", c as u32),
            c => out.push(c),
        }
    }
    out
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn hex_dump(data: &[u8]) -> String {
    let mut out = String::new();
    for (i, chunk) in data.chunks(16).enumerate() {
        out += &format!("{:08x}  ", i * 16);
        for j in 0..16 {
            out += &match chunk.get(j) {
                Some(b) => format!("{b:02x} "),
                None => "   ".into(),
            };
            if j == 7 {
                out.push(' ');
            }
        }
        out += " |";
        out.extend(chunk.iter().map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '.' }));
        out += "|\n";
    }
    out
}

fn human_bytes(n: u64) -> String {
    match n {
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.1} KB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

fn wall() -> String {
    chrono::Local::now().format("%H:%M:%S%.3f").to_string()
}

/// The wall-clock time when the app started; worker times (seconds since the
/// start) are shown relative to it, so a frame shows when it was read, not
/// when the window got to it.
static STARTED: std::sync::OnceLock<chrono::DateTime<chrono::Local>> = std::sync::OnceLock::new();

fn wall_at(t: f64) -> String {
    let start = *STARTED.get_or_init(chrono::Local::now);
    (start + chrono::Duration::microseconds((t * 1e6) as i64)).format("%H:%M:%S%.3f").to_string()
}

/// A port path without "/dev/": ttyUSB0, pts/3, COM3.
fn short(path: &str) -> &str {
    path.strip_prefix("/dev/").unwrap_or(path)
}

// ---------------------------------------------------------------- tab

impl Tab {
    fn new(id: u64, path: String, profile: Profile) -> Self {
        Self {
            id,
            path,
            serial_number: None,
            conn: None,
            state: PortState::Closed,
            status: String::new(),
            view: View::Observe,
            frames: VecDeque::new(),
            next_seq: 0,
            last_t: 0.0,
            selected: None,
            filter: String::new(),
            filter_parsed: (String::new(), Ok(Vec::new())),
            autoscroll: true,
            view_mode: ViewMode::Auto,
            paused: false,
            held: Vec::new(),
            held_term: Vec::new(),
            monitor_filter: "dir:rx".into(),
            term: Term::new(),
            term_input: String::new(),
            history: Vec::new(),
            history_pos: None,
            upload: None,
            upload_dialog: None,
            line_delay_ms: 0.0,
            byte_delay_ms: 0.0,
            parsers: Vec::new(),
            plot_window: 300.0,
            send: SendPane {
                format: SendFormat::Text,
                text: String::new(),
                error: None,
                repeat: false,
                interval: 1.0,
                next: 0.0,
                sent: 0,
                wait: true,
                wait_secs: 1.0,
                wait_regex: String::new(),
                waiting_until: None,
                replies: Vec::new(),
            },
            dtr: true,
            rts: true,
            lines: port::Lines::default(),
            errors: None,
            rx_bytes: 0,
            tx_bytes: 0,
            rate: 0.0,
            rate_bytes: 0,
            rate_since: 0.0,
            unseen: false,
            hex: HexStream::new(hexview::Layout { width: 16, gap_ms: 50.0, show_tx: true }),
            hex_follow: true,
            held_hex: Vec::new(),
            capture: None,
            capture_dialog: None,
            capture_failed: None,
            profile,
        }
    }

    fn from_config(id: u64, tc: &TabConfig) -> Self {
        let mut tab = Tab::new(id, tc.port.clone(), tc.settings.clone());
        tab.serial_number = tc.serial_number.clone();
        tab.view = tc.view;
        tab.filter = tc.filter.clone();
        tab.monitor_filter = tc.monitor_filter.clone();
        tab.parsers = tc.parsers.iter().map(|p| Parser::new(&p.name, &p.pattern, p.enabled)).collect();
        tab.plot_window = if tc.plot_window > 0.0 { tc.plot_window } else { f64::INFINITY };
        tab.send.format = tc.send_format;
        tab.send.text = tc.send_text.clone();
        tab.history = tc.history.clone();
        tab.dtr = tc.dtr;
        tab.rts = tc.rts;
        tab.hex.set_layout(hexview::Layout { width: tc.hex_width.clamp(1, 64), gap_ms: tc.hex_gap_ms, show_tx: tc.hex_show_tx });
        tab
    }

    fn to_config(&self) -> TabConfig {
        TabConfig {
            port: self.path.clone(),
            serial_number: self.serial_number.clone(),
            settings: self.profile.clone(),
            view: self.view,
            filter: self.filter.clone(),
            monitor_filter: self.monitor_filter.clone(),
            parsers: self
                .parsers
                .iter()
                .map(|p| ParserConfig { name: p.name.clone(), pattern: p.pattern.clone(), enabled: p.enabled })
                .collect(),
            plot_window: if self.plot_window.is_finite() { self.plot_window } else { 0.0 },
            send_format: self.send.format,
            send_text: self.send.text.clone(),
            history: self.history.iter().rev().take(100).rev().cloned().collect(),
            dtr: self.dtr,
            rts: self.rts,
            hex_width: self.hex.layout().width,
            hex_gap_ms: self.hex.layout().gap_ms,
            hex_show_tx: self.hex.layout().show_tx,
        }
    }

    /// Sends a command to the port's worker, if it has one.
    fn command(&self, cmd: Command) {
        if let Some(c) = &self.conn {
            c.send(cmd);
        }
    }

    /// The settings bar or "More settings" changed something.
    fn reconfigure(&self) {
        self.command(Command::Configure(self.profile.port_settings(self.dtr, self.rts)));
    }

    /// Runs `write` on the capture; a failure stops it and is kept for the log.
    fn capture_with(&mut self, write: impl FnOnce(&mut Capture) -> Result<(), String>) {
        if let Some(c) = &mut self.capture
            && let Err(e) = write(c)
        {
            self.capture_failed = Some(format!("capture to {} stopped: {e}", c.path.display()));
            self.capture = None;
        }
    }

    fn name(&self) -> &str {
        if self.path.is_empty() { "(no port)" } else { &self.path }
    }

    fn push_frame(&mut self, dir: Dir, data: Vec<u8>, flags: Flags, t: f64) {
        let frame = Frame { seq: self.next_seq, t, dt: t - self.last_t, wall: wall_at(t), dir, data, flags };
        self.next_seq += 1;
        self.last_t = t;
        if dir == Dir::Rx {
            if let Some(until) = self.send.waiting_until
                && t <= until
            {
                let ok = self.send.wait_regex.is_empty()
                    || Regex::new(&self.send.wait_regex).is_ok_and(|re| re.is_match(&String::from_utf8_lossy(&frame.data)));
                if ok {
                    self.send.replies.push(frame.clone());
                }
            }
            let text = String::from_utf8_lossy(&frame.data);
            for p in &mut self.parsers {
                if let Ok(re) = &p.re
                    && let Some(c) = re.captures(&text)
                    && let Some(v) = c.get(1).or_else(|| c.get(0)).and_then(|m| m.as_str().parse::<f64>().ok())
                {
                    p.points.push([t, v]);
                    if p.points.len() > MAX_POINTS {
                        p.points.drain(..MAX_POINTS / 10);
                    }
                }
            }
        }
        let text = is_texty(&frame.data).then(|| escape_text(&frame.data));
        let (wall, data) = (frame.wall.clone(), frame.data.clone());
        self.capture_with(|c| c.frame(&wall, dir == Dir::Tx, &data, text));
        if self.paused {
            self.held.push(frame);
        } else {
            self.store(frame);
        }
    }

    fn store(&mut self, frame: Frame) {
        self.frames.push_back(frame);
        while self.frames.len() > MAX_FRAMES {
            self.frames.pop_front();
        }
    }

    fn by_seq(&self, seq: u64) -> Option<&Frame> {
        let first = self.frames.front()?.seq;
        self.frames.get(seq.checked_sub(first)? as usize)
    }

    /// Bytes read by the worker, and the frames they completed.
    fn on_data(&mut self, t: f64, bytes: &[u8], frames: Vec<framer::Out>) {
        self.rx_bytes += bytes.len() as u64;
        self.rate_bytes += bytes.len() as u64;
        self.capture_with(|c| c.bytes(bytes, false));
        if self.paused {
            self.held_term.extend_from_slice(bytes);
            self.held_hex.push((t, wall_at(t), hexview::Dir::Rx, bytes.to_vec()));
        } else {
            self.term.feed(bytes);
            self.hex.push(t, &wall_at(t), hexview::Dir::Rx, bytes);
        }
        self.on_frames(frames);
    }

    fn on_frames(&mut self, frames: Vec<framer::Out>) {
        for (start, data, flags) in frames {
            self.push_frame(Dir::Rx, data, flags, start);
        }
    }

    /// Queues bytes for the port. An error (for the log) when it isn't open.
    fn tx(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.state != PortState::Open {
            return Err(format!("not sent: {} is not open", self.name()));
        }
        if !bytes.is_empty() {
            self.command(Command::Write(bytes.to_vec()));
        }
        Ok(())
    }

    /// Bytes the worker wrote.
    fn on_sent(&mut self, t: f64, bytes: &[u8]) {
        self.tx_bytes += bytes.len() as u64;
        self.capture_with(|c| c.bytes(bytes, true));
        if self.paused {
            self.held_hex.push((t, wall_at(t), hexview::Dir::Tx, bytes.to_vec()));
        } else {
            self.hex.push(t, &wall_at(t), hexview::Dir::Tx, bytes);
        }
        if self.profile.local_echo {
            self.term.echo(bytes);
        }
        if self.profile.tx_in_table {
            self.push_frame(Dir::Tx, bytes.to_vec(), Flags::default(), t);
        }
    }

    fn resume(&mut self) {
        self.paused = false;
        for f in std::mem::take(&mut self.held) {
            self.store(f);
        }
        let bytes = std::mem::take(&mut self.held_term);
        self.term.feed(&bytes);
        for (t, wall, dir, bytes) in std::mem::take(&mut self.held_hex) {
            self.hex.push(t, &wall, dir, &bytes);
        }
    }

    fn clear_view(&mut self) {
        match self.view {
            View::Observe | View::Monitor => {
                self.frames.clear();
                self.selected = None;
            }
            View::Terminal => self.term.clear(),
            View::Plot => self.parsers.iter_mut().for_each(|p| p.points.clear()),
            View::Hex => self.hex.clear(),
        }
    }

}

// ---------------------------------------------------------------- app

impl App {
    /// `path` is where settings are loaded from and saved to; `None` uses
    /// defaults and saves nothing (the tests).
    pub fn new(ctx: egui::Context, path: Option<PathBuf>) -> Self {
        let (config, message, can_save) = match &path {
            Some(p) => {
                let (c, m) = config::load(p);
                let bad = m.as_ref().is_some_and(|m| m.contains("not valid"));
                (c, m, !bad)
            }
            None => (Config::default(), None, false),
        };
        let (events_tx, events_rx) = mpsc::channel();
        let start = Instant::now();
        STARTED.get_or_init(chrono::Local::now);
        let mut app = Self {
            start,
            ports: port::list(),
            ports_rx: watch_ports(ctx.clone()),
            other_path: String::new(),
            events_tx,
            events_rx,
            generation: 0,
            picked: mpsc::channel(),
            ctx,
            tabs: Vec::new(),
            current: 0,
            next_id: 1,
            more_open: false,
            show_bottom: config.ui.show_bottom,
            bottom: config.ui.bottom,
            log: Vec::new(),
            term_focused: false,
            leave_terminal: false,
            config_path: if can_save { path } else { None },
            saved: config.clone(),
            dirty_since: None,
            save_error: None,
            theme: config.ui.theme.clone(),
            opacity: config.ui.opacity,
            themes: config.themes.clone(),
            applied_look: None,
            keys: config.keys.clone(),
            macros: config.macros.clone(),
            capture_defaults: config.capture.clone(),
            settings_open: false,
            settings_page: SettingsPage::Appearance,
            recording: None,
        };
        if let Some(m) = message {
            app.note(None, if m.starts_with("loaded") { Level::Info } else { Level::Warn }, m);
        }
        let found = app.ports.iter().map(|p| p.path.clone()).collect::<Vec<_>>().join(", ");
        app.note(None, Level::Info, if found.is_empty() { "no serial ports found".to_string() } else { format!("ports: {found}") });
        for tc in &config.tabs {
            if !tc.port.is_empty() && app.tabs.iter().any(|t| t.path == tc.port) {
                continue;
            }
            let mut tab = Tab::from_config(app.next_id, tc);
            app.next_id += 1;
            // The device may be back under another path (same USB serial number).
            if let Some(sn) = &tab.serial_number
                && let Some(p) = app.ports.iter().find(|p| p.serial_number.as_ref() == Some(sn))
            {
                tab.path = p.path.clone();
            }
            app.tabs.push(tab);
            let i = app.tabs.len() - 1;
            app.connect(i);
        }
        app.current = config.current.min(app.tabs.len().saturating_sub(1));
        app.saved = app.snapshot();
        app
    }

    /// Everything that is saved, as it stands now.
    fn snapshot(&self) -> Config {
        Config {
            tabs: self.tabs.iter().map(Tab::to_config).collect(),
            current: self.current,
            ui: config::Ui { theme: self.theme.clone(), opacity: self.opacity, show_bottom: self.show_bottom, bottom: self.bottom },
            capture: self.capture_defaults.clone(),
            keys: self.keys.clone(),
            macros: self.macros.clone(),
            themes: self.themes.clone(),
        }
    }

    fn save_if_due(&mut self, ctx: &egui::Context, force: bool) {
        let now = self.snapshot();
        if now == self.saved {
            self.dirty_since = None;
            return;
        }
        let since = *self.dirty_since.get_or_insert_with(Instant::now);
        if !force && since.elapsed() < SAVE_DELAY {
            ctx.request_repaint_after(SAVE_DELAY);
            return;
        }
        self.dirty_since = None;
        let Some(path) = self.config_path.clone() else {
            self.saved = now;
            return;
        };
        match config::save(&now, &path) {
            Ok(()) => {
                self.saved = now;
                self.save_error = None;
            }
            Err(e) => {
                if self.save_error.as_ref() != Some(&e) {
                    self.note(None, Level::Error, e.clone());
                    self.save_error = Some(e);
                }
                self.saved = now;
            }
        }
    }

    /// Sends a macro to the current tab, its parts spaced by their waits.
    fn run_macro(&mut self, i: usize) {
        let Some(m) = self.macros.get(i).cloned() else { return };
        let Some(tab) = self.tabs.get_mut(self.current) else { return };
        let path = tab.path.clone();
        let result = config::macro_steps(&m.text).and_then(|steps| {
            if tab.state != PortState::Open {
                return Err(format!("{} is not open", tab.name()));
            }
            tab.command(Command::Sequence(steps));
            Ok(())
        });
        match result {
            Ok(()) => self.note(Some(&path), Level::Info, format!("macro '{}'", m.name)),
            Err(e) => self.note(Some(&path), Level::Error, format!("macro '{}': {e}", m.name)),
        }
    }

    fn toggle_capture(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.current) else { return };
        let path = tab.path.clone();
        if let Some(c) = tab.capture.take() {
            let text = match c.stop() {
                Ok((file, bytes)) => format!("capture stopped: {} ({})", file.display(), human_bytes(bytes)),
                Err(e) => format!("capture stopped with an error: {e}"),
            };
            self.note(Some(&path), Level::Info, text);
            return;
        }
        let d = &self.capture_defaults;
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let dir = d.dir.trim_end_matches('/');
        tab.capture_dialog = Some(CaptureDialog {
            path: format!("{dir}/{}-{stamp}.{}", short(&path).replace(['/', '\\', ':'], "-"), d.format.ext()),
            format: d.format,
            include_tx: d.include_tx,
            error: None,
        });
    }

    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    fn note(&mut self, port: Option<&str>, level: Level, text: impl Into<String>) {
        self.log.push(LogLine { wall: wall(), port: port.map(short).unwrap_or("").to_string(), level, text: text.into() });
    }

    /// Starts (or restarts) the worker for tab `i`.
    fn connect(&mut self, i: usize) {
        let Some(tab) = self.tabs.get_mut(i) else { return };
        if tab.path.is_empty() {
            tab.state = PortState::Closed;
            tab.status = "pick a port".into();
            return;
        }
        self.generation += 1;
        tab.conn = None;
        tab.conn = Some(port::open(
            tab.path.clone(),
            tab.serial_number.clone(),
            tab.profile.port_settings(tab.dtr, tab.rts),
            self.start,
            tab.id,
            self.generation,
            self.events_tx.clone(),
            self.ctx.clone(),
        ));
        tab.state = PortState::Opening;
        tab.status.clear();
        tab.lines = port::Lines::default();
        tab.errors = None;
        tab.upload = None;
    }

    fn open_tab(&mut self, path: String, profile: Profile) {
        if let Some(i) = self.tabs.iter().position(|t| !path.is_empty() && t.path == path) {
            self.current = i;
            self.note(Some(&path), Level::Warn, "already open in a tab; switched to it");
            return;
        }
        self.tabs.push(Tab::new(self.next_id, path, profile));
        self.next_id += 1;
        self.current = self.tabs.len() - 1;
        self.connect(self.current);
    }

    fn close_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        let mut tab = self.tabs.remove(i);
        if let Some(c) = tab.capture.take() {
            let _ = c.stop();
        }
        // Dropping the connection stops the worker, which closes the port.
        self.note(Some(&tab.path), Level::Info, "closed");
        if self.current > i || self.current >= self.tabs.len() {
            self.current = self.current.saturating_sub(1);
        }
    }

    /// Takes what the port workers reported.
    fn drain_events(&mut self) {
        let mut notes: Vec<(String, Level, String)> = Vec::new();
        while let Ok(env) = self.events_rx.try_recv() {
            let current = self.tabs.get(self.current).map(|t| t.id);
            let Some(tab) = self.tabs.iter_mut().find(|t| t.id == env.tab) else { continue };
            if tab.conn.as_ref().map(|c| c.generation) != Some(env.generation) {
                continue; // from a connection since replaced or closed
            }
            let label = tab.path.clone();
            let mut note = |level, text: String| notes.push((label.clone(), level, text));
            match env.event {
                Event::Opened { path, serial_number } => {
                    if path != tab.path {
                        note(Level::Info, format!("found again at {path} (same USB serial number)"));
                        tab.path = path;
                    }
                    if serial_number.is_some() {
                        tab.serial_number = serial_number;
                    }
                    let was = tab.state;
                    tab.state = PortState::Open;
                    tab.status.clear();
                    let what = if was == PortState::Waiting { "reopened" } else { "opened" };
                    note(Level::Info, format!("{what} at {}, flow {}, frames {}", tab.profile.summary(), tab.profile.flow.label(), tab.profile.framer.label()));
                }
                Event::OpenFailed { error, retrying } => {
                    tab.state = if retrying { PortState::Waiting } else { PortState::Closed };
                    tab.status = error.clone();
                    if retrying {
                        note(Level::Warn, format!("{error}; will keep trying"));
                    } else {
                        note(Level::Error, error);
                        tab.conn = None;
                    }
                }
                Event::Data { t, bytes, frames } => {
                    tab.on_data(t, &bytes, frames);
                    if Some(tab.id) != current {
                        tab.unseen = true;
                    }
                }
                Event::Frames(frames) => tab.on_frames(frames),
                Event::Sent { t, bytes } => tab.on_sent(t, &bytes),
                Event::Lines(l) => tab.lines = l,
                Event::Errors(e) => tab.errors = Some(e),
                Event::Lost { error, waiting } => {
                    tab.lines = port::Lines::default();
                    tab.upload = None;
                    tab.status = error.clone();
                    if waiting {
                        tab.state = PortState::Waiting;
                        note(Level::Warn, format!("{error}; waiting for the device to come back"));
                    } else {
                        tab.state = PortState::Closed;
                        tab.conn = None;
                        note(Level::Error, error);
                    }
                }
                Event::Upload { sent, total, done } => {
                    let name = tab.upload.as_ref().map_or_else(String::new, |u| u.name.clone());
                    if done {
                        tab.upload = None;
                        let how = if sent >= total { "uploaded" } else { "upload stopped at" };
                        note(Level::Info, format!("{how} {name} ({} of {})", human_bytes(sent as u64), human_bytes(total as u64)));
                    } else if let Some(u) = &mut tab.upload {
                        u.sent = sent;
                        u.total = total;
                    }
                }
                Event::Problem(text) => note(Level::Warn, text),
            }
        }
        for (path, level, text) in notes {
            self.note(Some(&path), level, text);
        }
        if let Some(ports) = self.ports_rx.try_iter().last() {
            self.ports = ports;
        }
        while let Ok((id, path)) = self.picked.1.try_recv() {
            if let Some(d) = self.tabs.iter_mut().find(|t| t.id == id).and_then(|t| t.upload_dialog.as_mut()) {
                d.path = path.display().to_string();
                d.error = None;
            }
        }
    }

    fn tick(&mut self, ctx: &egui::Context) {
        self.drain_events();
        let now = self.now();
        let mut notes = Vec::new();
        let mut next_wake = 1.0_f64;
        for tab in &mut self.tabs {
            if let Some(e) = tab.capture_failed.take() {
                notes.push((tab.path.clone(), Level::Error, e));
            }
            if now - tab.rate_since >= 1.0 {
                tab.rate = tab.rate_bytes as f64 / (now - tab.rate_since);
                tab.rate_bytes = 0;
                tab.rate_since = now;
            }
            if let Some(u) = tab.send.waiting_until {
                if now > u {
                    tab.send.waiting_until = None;
                } else {
                    next_wake = next_wake.min(0.1);
                }
            }
            if tab.send.repeat {
                if now >= tab.send.next {
                    tab.send.next = now + tab.send.interval.max(0.01);
                    if let Err(e) = send_now(tab, now) {
                        tab.send.repeat = false;
                        notes.push((tab.path.clone(), Level::Error, format!("repeat stopped: {e}")));
                    }
                }
                next_wake = next_wake.min((tab.send.next - now).max(0.001));
            }
        }
        for (path, level, text) in notes {
            self.note(Some(&path), level, text);
        }
        ctx.request_repaint_after(Duration::from_secs_f64(next_wake));
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        // Assigning a key in Settings: the next key press is it.
        if let Some(target) = self.recording {
            let hit = ctx.input_mut(|i| {
                let hit = i.events.iter().find_map(|e| match e {
                    // Ctrl, Shift etc. alone don't end the recording: wait for the real key.
                    egui::Event::Key { key, pressed: true, modifiers, .. } if !keys::is_modifier(*key) => {
                        Some(keys::format(*modifiers, *key))
                    }
                    _ => None,
                });
                if hit.is_some() {
                    i.events.clear();
                }
                hit
            });
            if let Some(text) = hit {
                match target {
                    Recording::Action(a) => {
                        self.keys.insert(a.id().to_string(), text);
                    }
                    Recording::Macro(i) => {
                        if let Some(m) = self.macros.get_mut(i) {
                            m.key = text;
                        }
                    }
                }
                self.recording = None;
            }
            return;
        }
        // In the Terminal every key goes to the device, except the one that leaves it.
        if self.term_focused {
            if let Ok(Some(s)) = keys::parse(keys::get(&self.keys, Action::LeaveTerminal))
                && ctx.input_mut(|i| i.consume_shortcut(&s))
            {
                self.leave_terminal = true;
            }
            return;
        }

        // Most modifiers first, so Ctrl+Shift+W isn't taken by a Ctrl+W.
        let mut bound: Vec<(KeyboardShortcut, Option<Action>, usize)> = Vec::new();
        for a in Action::ALL {
            if let Ok(Some(s)) = keys::parse(keys::get(&self.keys, a)) {
                bound.push((s, Some(a), 0));
            }
        }
        for (i, m) in self.macros.iter().enumerate() {
            if let Ok(Some(s)) = keys::parse(&m.key) {
                bound.push((s, None, i));
            }
        }
        bound.sort_by_key(|(s, _, _)| std::cmp::Reverse(keys::weight(s)));
        let popup = egui::Popup::is_any_open(ctx);
        let typing = ctx.memory(|m| m.focused()).is_some_and(|id| egui::text_edit::TextEditState::load(ctx, id).is_some());
        for (shortcut, action, macro_index) in bound {
            // With a dropdown open, Esc only closes it; in a text field plain keys type.
            let plain = shortcut.modifiers.is_none() && !matches!(shortcut.logical_key, Key::F1 | Key::F2 | Key::F3 | Key::F4 | Key::F5 | Key::F6 | Key::F7 | Key::F8 | Key::F9 | Key::F10 | Key::F11 | Key::F12);
            if (popup || typing) && plain {
                continue;
            }
            if !ctx.input_mut(|i| i.consume_shortcut(&shortcut)) {
                continue;
            }
            match action {
                Some(a) => self.run(ctx, a),
                None => self.run_macro(macro_index),
            }
        }
    }

    fn run(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::TogglePane => self.show_bottom = !self.show_bottom,
            Action::NewTab => self.new_tab(),
            Action::CloseTab => self.close_tab(self.current),
            Action::NextTab if !self.tabs.is_empty() => self.current = (self.current + 1) % self.tabs.len(),
            Action::PrevTab if !self.tabs.is_empty() => self.current = (self.current + self.tabs.len() - 1) % self.tabs.len(),
            Action::OpenClose => self.toggle_open(),
            Action::Capture => self.toggle_capture(),
            Action::Settings => self.settings_open = !self.settings_open,
            Action::PortSettings => self.settings_dialog(),
            Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
        let Some(tab) = self.tabs.get_mut(self.current) else { return };
        let path = tab.path.clone();
        let note = match action {
            Action::Clear => {
                tab.clear_view();
                None
            }
            Action::Pause => {
                if tab.paused { tab.resume() } else { tab.paused = true }
                None
            }
            Action::Dtr => {
                tab.dtr = !tab.dtr;
                tab.command(Command::Dtr(tab.dtr));
                Some(format!("DTR {}", if tab.dtr { "on" } else { "off" }))
            }
            Action::Rts => {
                tab.rts = !tab.rts;
                tab.command(Command::Rts(tab.rts));
                Some(format!("RTS {}", if tab.rts { "on" } else { "off" }))
            }
            Action::Break => {
                tab.command(Command::Break(Duration::from_millis(250)));
                Some("break sent (250 ms)".to_string())
            }
            Action::ViewObserve => {
                tab.view = View::Observe;
                None
            }
            Action::ViewMonitor => {
                tab.view = View::Monitor;
                None
            }
            Action::ViewTerminal => {
                tab.view = View::Terminal;
                None
            }
            Action::ViewPlot => {
                tab.view = View::Plot;
                None
            }
            Action::ViewHex => {
                tab.view = View::Hex;
                None
            }
            _ => None,
        };
        if let Some(n) = note {
            self.note(Some(&path), Level::Info, n);
        }
    }

    /// "Ctrl+T"-style hint for an action's tooltip ("" when unbound).
    fn hint(&self, action: Action) -> String {
        keys::get(&self.keys, action).to_string()
    }

    /// Opens the first listed port that isn't open yet in a new tab (or an
    /// empty tab to pick one in); the settings bar then changes it.
    fn new_tab(&mut self) {
        let free = self.ports.iter().find(|p| !self.tabs.iter().any(|t| t.path == p.path)).map(|p| p.path.clone());
        if free.is_none() {
            self.note(None, Level::Info, "no free port found; pick or type one in the port list");
        }
        self.open_tab(free.unwrap_or_default(), Profile::default());
    }

    fn settings_dialog(&mut self) {
        if !self.tabs.is_empty() {
            self.more_open = true;
        }
    }

    fn toggle_open(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.current) else { return };
        if tab.conn.is_some() {
            tab.conn = None;
            tab.state = PortState::Closed;
            tab.status = "closed".into();
            tab.lines = port::Lines::default();
            tab.upload = None;
            let path = tab.path.clone();
            self.note(Some(&path), Level::Info, "closed (the tab stays; Ctrl+K reopens)");
        } else {
            self.connect(self.current);
        }
    }

    /// Points the current tab at another port (closing the old one).
    fn set_port(&mut self, path: String) {
        let Some(tab) = self.tabs.get_mut(self.current) else { return };
        if tab.path == path && tab.conn.is_some() {
            return;
        }
        if self.tabs.iter().enumerate().any(|(i, t)| i != self.current && t.path == path) {
            self.note(Some(&path), Level::Warn, "already open in another tab");
            return;
        }
        let tab = &mut self.tabs[self.current];
        let old = std::mem::replace(&mut tab.path, path);
        tab.serial_number = self.ports.iter().find(|p| p.path == tab.path).and_then(|p| p.serial_number.clone());
        if !old.is_empty() {
            self.note(Some(&old), Level::Info, "closed");
        }
        self.connect(self.current);
    }

    // ------------------------------------------------------------ chrome

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("Port", |ui| {
                if ui.add(egui::Button::new("➕ New port tab").shortcut_text("Ctrl+T")).clicked() {
                    self.new_tab();
                }
                let has = !self.tabs.is_empty();
                if ui.add_enabled(has, egui::Button::new("⚙ More port settings…").shortcut_text(self.hint(Action::PortSettings))).clicked() {
                    self.settings_dialog();
                }
                let capturing = self.tabs.get(self.current).is_some_and(|t| t.capture.is_some());
                let label = if capturing { "⏹ Stop capture" } else { "⏺ Capture to file…" };
                if ui.add_enabled(has, egui::Button::new(label).shortcut_text(self.hint(Action::Capture))).clicked() {
                    self.toggle_capture();
                }
                let open = self.tabs.get(self.current).is_some_and(|t| t.state != PortState::Closed);
                let label = if open { "⏏ Close port" } else { "🔌 Open port" };
                if ui.add_enabled(has, egui::Button::new(label).shortcut_text("Ctrl+K")).clicked() {
                    self.toggle_open();
                }
                if ui.add_enabled(has, egui::Button::new("✖ Close tab").shortcut_text("Ctrl+Shift+W")).clicked() {
                    self.close_tab(self.current);
                }
                ui.separator();
                if ui.add(egui::Button::new("Quit").shortcut_text("Ctrl+Q")).clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("View", |ui| {
                ui.checkbox(&mut self.show_bottom, "Log / Send pane");
                ui.separator();
                if ui.add(egui::Button::new("⚙ Settings…").shortcut_text(self.hint(Action::Settings))).clicked() {
                    self.settings_open = true;
                }
            });
            ui.menu_button("Macros", |ui| {
                let mut run = None;
                for (i, m) in self.macros.iter().enumerate() {
                    if ui.add(egui::Button::new(&m.name).shortcut_text(&m.key)).clicked() {
                        run = Some(i);
                    }
                }
                ui.separator();
                if ui.button("Edit macros…").clicked() {
                    self.settings_open = true;
                    self.settings_page = SettingsPage::Macros;
                }
                if let Some(i) = run {
                    self.run_macro(i);
                }
            });
            ui.menu_button("Help", |ui| {
                ui.strong(format!("sucklessSerial {}", env!("CARGO_PKG_VERSION")));
                ui.label("Ports in tabs; settings in the bar under them.");
                ui.label("In the Terminal every key goes to the device;");
                ui.label(format!("{} or a click outside leaves it.", self.hint(Action::LeaveTerminal)));
                ui.separator();
                match &self.config_path {
                    Some(p) => ui.weak(format!("Settings: {}", p.display())),
                    None => ui.weak("Settings are not being saved."),
                };
            });
        });
    }

    fn port_tabs(&mut self, ui: &mut egui::Ui) {
        let close_hint = self.hint(Action::CloseTab);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let mut close = None;
            let mut switch = None;
            for (i, tab) in self.tabs.iter().enumerate() {
                let selected = i == self.current;
                let (dot, color) = state_dot(tab.state);
                let fill = if selected { ui.visuals().panel_fill } else { ui.visuals().faint_bg_color };
                egui::Frame::new()
                    .fill(fill)
                    .corner_radius(egui::CornerRadius { nw: 5, ne: 5, sw: 0, se: 0 })
                    .inner_margin(egui::Margin { left: 8, right: 4, top: 4, bottom: 4 })
                    .stroke(if selected { ui.visuals().widgets.noninteractive.bg_stroke } else { egui::Stroke::NONE })
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(dot).monospace().color(color));
                            let mut text = RichText::new(format!("{}  {}", short(tab.name()), tab.profile.baud));
                            if selected {
                                text = text.strong();
                            }
                            let r = ui.add(egui::Label::new(text).sense(egui::Sense::click()));
                            if r.clicked() {
                                switch = Some(i);
                            }
                            if r.middle_clicked() {
                                close = Some(i);
                            }
                            let desc = self.ports.iter().find(|p| p.path == tab.path).map_or("", |p| p.desc.as_str());
                            r.on_hover_text(format!(
                                "{}\n{}\n{}  ·  {}",
                                tab.name(),
                                desc,
                                tab.profile.summary(),
                                tab.profile.framer.label()
                            ));
                            if tab.unseen {
                                ui.label(RichText::new("●").monospace().color(ui.visuals().selection.bg_fill))
                                    .on_hover_text("new data since you last looked");
                            }
                            if tab.paused {
                                ui.label(RichText::new("⏸").small()).on_hover_text("paused");
                            }
                            if tab.capture.is_some() {
                                ui.label(RichText::new("⏺").color(Color32::from_rgb(220, 70, 70)))
                                    .on_hover_text("capturing to a file");
                            }
                            let close_btn = egui::Button::new(RichText::new("✖").size(13.0))
                                .frame(false)
                                .min_size(egui::vec2(22.0, 22.0));
                            if ui.add(close_btn).on_hover_text(format!("Close tab ({})", close_hint)).clicked() {
                                close = Some(i);
                            }
                        });
                    });
            }
            if ui.add(egui::Button::new("➕").frame(false)).on_hover_text("Open the next free port in a new tab (Ctrl+T)").clicked() {
                self.new_tab();
            }
            if let Some(i) = switch {
                self.current = i;
            }
            if let Some(i) = close {
                self.close_tab(i);
            }
        });
        if let Some(tab) = self.tabs.get_mut(self.current) {
            tab.unseen = false;
        }
    }

    /// Every port setting of the current tab, as dropdowns. Changes apply at once.
    fn settings_bar(&mut self, ui: &mut egui::Ui) {
        let Some(tab) = self.tabs.get(self.current) else { return };
        let before = tab.profile.clone();
        let state = tab.state;
        let mut new_port = None;
        let mut toggle = false;
        let mut more = false;
        let mut rescan = false;

        // The port list: ports open in other tabs can't be picked.
        let taken: Vec<bool> =
            self.ports.iter().map(|p| self.tabs.iter().enumerate().any(|(i, t)| i != self.current && t.path == p.path)).collect();

        let tab = &mut self.tabs[self.current];
        let current_path = tab.path.clone();
        let p = &mut tab.profile;
        let other_path = &mut self.other_path;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let desc = self.ports.iter().find(|i| i.path == current_path).map_or("", |i| i.desc.as_str());
            let shown = if current_path.is_empty() { "Pick a port…".to_string() } else { format!("{current_path}  {desc}") };
            egui::ComboBox::from_id_salt("bar_port")
                .width(250.0)
                .selected_text(RichText::new(shown))
                .show_ui(ui, |ui| {
                    ui.set_min_width(360.0);
                    if self.ports.is_empty() {
                        ui.weak("No serial ports found.");
                    }
                    for (i, info) in self.ports.iter().enumerate() {
                        let enabled = !taken[i];
                        let r = ui.add_enabled_ui(enabled, |ui| {
                            ui.vertical(|ui| {
                                let r = ui.selectable_label(info.path == current_path, RichText::new(&info.path).monospace().strong());
                                let mut sub = info.desc.clone();
                                if let Some(usb) = &info.usb {
                                    sub += &format!("   USB {usb}");
                                }
                                if !enabled {
                                    sub += "   (open in another tab)";
                                }
                                ui.label(RichText::new(sub).small().weak());
                                r
                            })
                            .inner
                        });
                        if r.inner.clicked() {
                            new_port = Some(info.path.clone());
                        }
                        ui.add_space(2.0);
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        let edit = ui.add(
                            egui::TextEdit::singleline(other_path).hint_text("other path, e.g. /dev/pts/3").desired_width(220.0).font(TextStyle::Monospace),
                        );
                        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        if (ui.button("Use").clicked() || enter) && !other_path.trim().is_empty() {
                            new_port = Some(other_path.trim().to_string());
                            ui.close();
                        }
                    });
                    if ui.button("⟳ Rescan").clicked() {
                        rescan = true;
                    }
                });

            ui.separator();
            egui::ComboBox::from_id_salt("bar_baud").width(80.0).selected_text(p.baud.to_string()).show_ui(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Other");
                    ui.add(egui::DragValue::new(&mut p.baud).range(50..=12_000_000));
                });
                ui.separator();
                for b in [1200, 2400, 4800, 9600, 19_200, 38_400, 57_600, 115_200, 230_400, 460_800, 921_600, 1_000_000, 2_000_000, 4_000_000] {
                    ui.selectable_value(&mut p.baud, b, b.to_string());
                }
            })
            .response
            .on_hover_text("Baud rate");

            let format = format!("{}{}{}", p.data_bits, p.parity.letter(), p.stop_bits);
            egui::ComboBox::from_id_salt("bar_format").width(48.0).selected_text(format).show_ui(ui, |ui| {
                ui.set_min_width(230.0);
                ui.horizontal(|ui| {
                    for (d, par, s) in [(8, Parity::None, 1), (8, Parity::Even, 1), (8, Parity::Odd, 1), (7, Parity::Even, 1), (8, Parity::None, 2)] {
                        let label = format!("{d}{}{s}", par.letter());
                        let on = p.data_bits == d && p.parity == par && p.stop_bits == s;
                        if ui.selectable_label(on, label).clicked() {
                            (p.data_bits, p.parity, p.stop_bits) = (d, par, s);
                        }
                    }
                });
                ui.separator();
                egui::Grid::new("format_grid").num_columns(2).spacing([10.0, 4.0]).show(ui, |ui| {
                    ui.weak("Data bits");
                    ui.horizontal(|ui| {
                        for b in 5..=8 {
                            ui.selectable_value(&mut p.data_bits, b, b.to_string());
                        }
                    });
                    ui.end_row();
                    ui.weak("Parity");
                    ui.horizontal(|ui| {
                        for x in Parity::ALL {
                            ui.selectable_value(&mut p.parity, x, x.letter()).on_hover_text(x.label());
                        }
                    });
                    ui.end_row();
                    ui.weak("Stop bits");
                    ui.horizontal(|ui| {
                        for s in [1, 2] {
                            ui.selectable_value(&mut p.stop_bits, s, s.to_string());
                        }
                    });
                    ui.end_row();
                });
            })
            .response
            .on_hover_text("Data bits, parity, stop bits");

            egui::ComboBox::from_id_salt("bar_flow").width(80.0).selected_text(p.flow.label()).show_ui(ui, |ui| {
                for f in Flow::ALL {
                    ui.selectable_value(&mut p.flow, f, f.label());
                }
            })
            .response
            .on_hover_text("Flow control");

            ui.separator();
            ui.weak("Frames");
            let kind_label = match p.framer {
                framer::Kind::Line(_) => "Line",
                framer::Kind::IdleGap { .. } => "Idle gap",
                framer::Kind::Fixed { .. } => "Fixed",
                framer::Kind::Raw => "Raw",
            };
            egui::ComboBox::from_id_salt("bar_framer").width(70.0).selected_text(kind_label).show_ui(ui, |ui| {
                let char_ms = 11.0 * 1000.0 / p.baud as f64;
                for (label, k) in [
                    ("Line", framer::Kind::Line(LineEnd::CrLf)),
                    ("Idle gap", framer::Kind::IdleGap { ms: (char_ms * 3.5).max(1.0).ceil() }),
                    ("Fixed", framer::Kind::Fixed { len: 16 }),
                    ("Raw", framer::Kind::Raw),
                ] {
                    if ui.selectable_label(kind_label == label, label).clicked() && kind_label != label {
                        p.framer = k;
                    }
                }
                ui.add_enabled(false, egui::Button::new("Start/end bytes"));
                ui.add_enabled(false, egui::Button::new("SLIP / COBS"));
            })
            .response
            .on_hover_text("How the byte stream is split into frames (Observe, Monitor, Plot)");
            match &mut p.framer {
                framer::Kind::Line(end) => {
                    egui::ComboBox::from_id_salt("bar_line_end").width(70.0).selected_text(end.label()).show_ui(ui, |ui| {
                        for e in LineEnd::ALL {
                            ui.selectable_value(end, e, e.label());
                        }
                    })
                    .response
                    .on_hover_text("A frame ends at");
                }
                framer::Kind::IdleGap { ms } => {
                    ui.add(egui::DragValue::new(ms).range(0.5..=5000.0).suffix(" ms")).on_hover_text("of silence ends a frame");
                }
                framer::Kind::Fixed { len } => {
                    ui.add(egui::DragValue::new(len).range(1..=65536).suffix(" B")).on_hover_text("bytes per frame");
                }
                framer::Kind::Raw => {}
            }

            ui.separator();
            ui.weak("Send");
            egui::ComboBox::from_id_salt("bar_send_end").width(80.0).selected_text(p.send_end.label()).show_ui(ui, |ui| {
                for e in SendEnd::ALL {
                    ui.selectable_value(&mut p.send_end, e, e.label());
                }
            })
            .response
            .on_hover_text("Line ending added to lines sent from the Terminal and the Send pane");

            ui.separator();
            let label = if state == PortState::Closed { "🔌 Open" } else { "⏏ Close" };
            if ui.button(label).on_hover_text("Ctrl+K").clicked() {
                toggle = true;
            }
            if ui.button("⚙").on_hover_text("More port settings").clicked() {
                more = true;
            }
        });

        let after = tab.profile.clone();
        let framer_changed = after.framer != before.framer;
        let line_changed = (after.baud, after.data_bits, after.parity, after.stop_bits, after.flow)
            != (before.baud, before.data_bits, before.parity, before.stop_bits, before.flow);
        if framer_changed || line_changed {
            tab.reconfigure();
        }
        let path = tab.path.clone();
        if line_changed {
            self.note(Some(&path), Level::Info, format!("now {}, flow {}", after.summary(), after.flow.label()));
        }
        if framer_changed {
            self.note(Some(&path), Level::Info, format!("framer now {}", after.framer.label()));
        }
        if let Some(port) = new_port {
            self.set_port(port);
        }
        if rescan {
            self.ports = port::list();
            self.note(None, Level::Info, format!("found {} ports", self.ports.len()));
        }
        if toggle {
            self.toggle_open();
        }
        if more {
            self.settings_dialog();
        }
    }

    fn view_tabs(&mut self, ui: &mut egui::Ui) {
        let capture_hint = self.hint(Action::Capture);
        let view_hints: Vec<String> = VIEWS.iter().map(|v| self.hint(v.3)).collect();
        let mut toggle_capture = false;
        let Some(tab) = self.tabs.get_mut(self.current) else { return };
        ui.horizontal(|ui| {
            for (i, (view, icon, label, _)) in VIEWS.into_iter().enumerate() {
                if ui
                    .selectable_label(tab.view == view, format!("{icon} {label}"))
                    .on_hover_text(&view_hints[i])
                    .clicked()
                {
                    tab.view = view;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("🗑 Clear").on_hover_text("Clear this view (Esc)").clicked() {
                    tab.clear_view();
                }
                let label = if tab.paused { "▶ Resume" } else { "⏸ Pause" };
                if ui.selectable_label(tab.paused, label).on_hover_text("F1").clicked() {
                    if tab.paused { tab.resume() } else { tab.paused = true }
                }
                ui.separator();
                match &tab.capture {
                    Some(c) => {
                        let text = RichText::new(format!("⏹ Stop capture  {}", human_bytes(c.bytes))).color(Color32::from_rgb(230, 90, 90));
                        if ui.button(text).on_hover_text(format!("Writing {} ({capture_hint})", c.path.display())).clicked() {
                            toggle_capture = true;
                        }
                    }
                    None => {
                        if ui.button("⏺ Capture…").on_hover_text(format!("Save this port's traffic to a file ({capture_hint})")).clicked() {
                            toggle_capture = true;
                        }
                    }
                }
            });
        });
        if toggle_capture {
            self.toggle_capture();
        }
    }

    /// Port state and counters on the left; the control lines on the right.
    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let term_focused = self.term_focused;
        let leave_key = self.hint(Action::LeaveTerminal);
        let (dtr_key, rts_key, break_key) = (self.hint(Action::Dtr), self.hint(Action::Rts), self.hint(Action::Break));
        let Some(tab) = self.tabs.get_mut(self.current) else {
            ui.weak("No port open. Ctrl+T opens one.");
            return;
        };
        let path = tab.path.clone();
        let mut notes = Vec::new();
        ui.horizontal(|ui| {
            let (dot, color) = state_dot(tab.state);
            ui.label(RichText::new(dot).monospace().color(color));
            let state = match tab.state {
                PortState::Opening => "opening…",
                PortState::Open => "open",
                PortState::Waiting => "waiting for the device…",
                PortState::Closed => "closed",
            };
            let r = ui.label(state);
            if !tab.status.is_empty() {
                r.on_hover_text(&tab.status);
            }
            ui.separator();
            ui.label(format!("RX {} ({}/s)", human_bytes(tab.rx_bytes), human_bytes(tab.rate as u64)));
            ui.label(format!("TX {}", human_bytes(tab.tx_bytes)));
            ui.label(format!("{} frames", tab.next_seq));
            if let Some(e) = tab.errors
                && e.parity + e.framing + e.overrun + e.breaks > 0
            {
                ui.separator();
                ui.label(
                    RichText::new(format!("errors: parity {}, framing {}, overrun {}, breaks {}", e.parity, e.framing, e.overrun, e.breaks))
                        .color(ui.visuals().error_fg_color),
                )
                .on_hover_text("Counted by the driver since the port was opened");
            }
            if tab.paused {
                ui.separator();
                ui.label(RichText::new(format!("paused — {} frames held", tab.held.len())).color(Color32::from_rgb(230, 170, 60)));
            }
            if term_focused {
                ui.separator();
                let how = if leave_key.is_empty() { "click outside it".to_string() } else { format!("{leave_key} or click outside it") };
                ui.label(RichText::new(format!("⌨ Terminal has the keyboard: every key goes to the device. {how} to leave.")).color(ui.visuals().selection.bg_fill));
            }

            // Right to left: the last added sits leftmost.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let open = tab.state == PortState::Open;
                if ui.add_enabled(open, egui::Button::new("Break").small()).on_hover_text(format!("Hold TX low for 250 ms ({break_key})")).clicked() {
                    tab.command(Command::Break(Duration::from_millis(250)));
                    notes.push("break sent (250 ms)".to_string());
                }
                if ui.selectable_label(tab.rts, RichText::new("RTS").small()).on_hover_text(format!("Request to send ({rts_key})")).clicked() {
                    tab.rts = !tab.rts;
                    tab.command(Command::Rts(tab.rts));
                    notes.push(format!("RTS {}", if tab.rts { "on" } else { "off" }));
                }
                if ui.selectable_label(tab.dtr, RichText::new("DTR").small()).on_hover_text(format!("Data terminal ready ({dtr_key})")).clicked() {
                    tab.dtr = !tab.dtr;
                    tab.command(Command::Dtr(tab.dtr));
                    notes.push(format!("DTR {}", if tab.dtr { "on" } else { "off" }));
                }
                ui.separator();
                let l = tab.lines;
                for (name, value, tip) in [
                    ("CD", l.cd, "Carrier detect"),
                    ("RI", l.ri, "Ring indicator"),
                    ("DSR", l.dsr, "Data set ready"),
                    ("CTS", l.cts, "Clear to send"),
                ] {
                    let tip = match value {
                        Some(true) => format!("{tip}: on"),
                        Some(false) => format!("{tip}: off"),
                        None => format!("{tip}: this port doesn't report it"),
                    };
                    led(ui, name, value).on_hover_text(tip);
                }
            });
        });
        for n in notes {
            self.note(Some(&path), Level::Info, n);
        }
    }

    fn bottom_pane(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.bottom, Bottom::Log, "📃 Log");
            ui.selectable_value(&mut self.bottom, Bottom::Send, "📤 Send");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("⬇").on_hover_text("Hide (F12)").clicked() {
                    self.show_bottom = false;
                }
                if self.bottom == Bottom::Log && ui.small_button("🗑").on_hover_text("Clear the log").clicked() {
                    self.log.clear();
                }
            });
        });
        ui.separator();
        match self.bottom {
            Bottom::Log => self.log_view(ui),
            Bottom::Send => self.send_view(ui),
        }
    }

    fn log_view(&mut self, ui: &mut egui::Ui) {
        let row_h = ui.text_style_height(&TextStyle::Monospace) + 2.0;
        egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink(false).show_rows(ui, row_h, self.log.len(), |ui, range| {
            for line in &self.log[range] {
                ui.horizontal(|ui| {
                    ui.monospace(RichText::new(&line.wall).weak());
                    ui.monospace(RichText::new(format!("{:<8}", line.port)).weak());
                    let color = match line.level {
                        Level::Info => ui.visuals().text_color(),
                        Level::Warn => Color32::from_rgb(230, 170, 60),
                        Level::Error => ui.visuals().error_fg_color,
                    };
                    ui.label(RichText::new(&line.text).color(color));
                });
            }
        });
    }

    fn send_view(&mut self, ui: &mut egui::Ui) {
        let now = self.now();
        let macros: Vec<(String, String)> = self.macros.iter().map(|m| (m.name.clone(), m.key.clone())).collect();
        let mut run_macro = None;
        let Some(tab) = self.tabs.get_mut(self.current) else {
            ui.weak("No port open.");
            return;
        };
        let path = tab.path.clone();
        let mut note = None;
        egui::Panel::right("replies").resizable(true).default_size(380.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Replies");
                if let Some(until) = tab.send.waiting_until {
                    ui.spinner();
                    ui.weak(format!("{:.1} s left", (until - now).max(0.0)));
                }
                ui.weak(format!("{}", tab.send.replies.len()));
            });
            egui::ScrollArea::vertical().auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
                if tab.send.replies.is_empty() {
                    ui.weak("Frames received within the wait time after a send show here.");
                }
                for f in &tab.send.replies {
                    ui.horizontal(|ui| {
                        ui.monospace(RichText::new(format!("+{:>4.0} ms", f.dt * 1000.0)).weak());
                        ui.add(egui::Label::new(RichText::new(preview(&f.data)).monospace()).truncate());
                    });
                }
            });
        });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut tab.send.format, SendFormat::Text, "Text");
                ui.selectable_value(&mut tab.send.format, SendFormat::Escaped, "Escaped").on_hover_text(r"\r \n \t \e \0 \xHH \\");
                ui.selectable_value(&mut tab.send.format, SendFormat::Hex, "Hex").on_hover_text("DE AD BE EF, or deadbeef");
                ui.separator();
                let end = if tab.send.format == SendFormat::Hex { "no line ending in hex" } else { tab.profile.send_end.label() };
                ui.weak(format!("+ {end}")).on_hover_text("Set by Send in the settings bar");
            });
            let hint = match tab.send.format {
                SendFormat::Text => "Text to send",
                SendFormat::Escaped => r"Text with escapes, e.g. AT+GMR\r\n",
                SendFormat::Hex => "01 03 00 00 00 04 44 09",
            };
            let h = (ui.available_height() - 90.0).max(40.0);
            ui.add_sized(
                [ui.available_width(), h],
                egui::TextEdit::multiline(&mut tab.send.text).hint_text(hint).font(TextStyle::Monospace),
            );
            if let Some(e) = &tab.send.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            ui.horizontal(|ui| {
                if ui.button("📤 Send").clicked() {
                    match send_now(tab, now) {
                        Ok(()) => tab.send.error = None,
                        Err(e) => tab.send.error = Some(e),
                    }
                }
                ui.separator();
                if ui.checkbox(&mut tab.send.repeat, "Repeat every").changed() && tab.send.repeat {
                    tab.send.next = now;
                    note = Some(format!("repeating every {:.2} s", tab.send.interval));
                }
                ui.add(egui::DragValue::new(&mut tab.send.interval).range(0.01..=3600.0).speed(0.05).suffix(" s"));
                ui.separator();
                ui.checkbox(&mut tab.send.wait, "Wait for reply");
                ui.add_enabled_ui(tab.send.wait, |ui| {
                    ui.add(egui::DragValue::new(&mut tab.send.wait_secs).range(0.05..=60.0).speed(0.05).suffix(" s"));
                    ui.add(egui::TextEdit::singleline(&mut tab.send.wait_regex).hint_text("matching regex (optional)").desired_width(160.0));
                });
                ui.weak(format!("sent {}", tab.send.sent));
            });
            run_macro = macro_bar(ui, &macros);
        });
        if let Some(n) = note {
            self.note(Some(&path), Level::Info, n);
        }
        if let Some(i) = run_macro {
            self.run_macro(i);
        }
    }

    // ------------------------------------------------------------ views

    fn observe(&mut self, ui: &mut egui::Ui) {
        let Some(tab) = self.tabs.get_mut(self.current) else { return };
        if tab.filter_parsed.0 != tab.filter {
            tab.filter_parsed = (tab.filter.clone(), parse_filter(&tab.filter));
        }
        let rows: Vec<usize> = match &tab.filter_parsed.1 {
            Ok(terms) if !terms.is_empty() => (0..tab.frames.len()).filter(|&i| frame_matches(&tab.frames[i], terms)).collect(),
            _ => (0..tab.frames.len()).collect(),
        };
        egui::Panel::top("filter_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("🔎");
                ui.add(
                    egui::TextEdit::singleline(&mut tab.filter)
                        .hint_text("filter: word  /regex/  dir:rx  len:>20  hex:0D0A  -term")
                        .desired_width(420.0),
                )
                .on_hover_text(FILTER_HELP);
                match &tab.filter_parsed.1 {
                    Err(e) => {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                    Ok(t) if !t.is_empty() => {
                        ui.weak(format!("showing {} of {}", rows.len(), tab.frames.len()));
                    }
                    _ => {}
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.checkbox(&mut tab.autoscroll, "Follow");
                    ui.checkbox(&mut tab.profile.tx_in_table, "Show TX");
                });
            });
        });
        egui::Panel::bottom("viewer").resizable(true).default_size(220.0).min_size(60.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut tab.view_mode, ViewMode::Auto, "Auto");
                ui.selectable_value(&mut tab.view_mode, ViewMode::Text, "Text");
                ui.selectable_value(&mut tab.view_mode, ViewMode::Hex, "Hex");
                ui.add_enabled(false, egui::Button::new("Decoded…").small())
                    .on_disabled_hover_text("Later: frames piped to an external decoder (plan.md, 'Later: external decoders')");
            });
            ui.separator();
            let frame = tab.selected.and_then(|s| tab.by_seq(s)).cloned();
            frame_view(ui, frame.as_ref(), tab.view_mode, "Select a frame (click a row).");
        });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let row_h = ui.text_style_height(&TextStyle::Body) + 4.0;
            let tx_color = ui.visuals().selection.bg_fill;
            TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .sense(egui::Sense::click())
                .stick_to_bottom(tab.autoscroll)
                .animate_scrolling(false)
                .column(Column::initial(56.0).at_least(40.0))
                .column(Column::initial(96.0).at_least(60.0))
                .column(Column::initial(70.0).at_least(40.0))
                .column(Column::initial(40.0))
                .column(Column::initial(50.0))
                .column(Column::remainder().clip(true))
                .min_scrolled_height(0.0)
                .header(row_h, |mut h| {
                    for t in ["#", "Time", "Δt", "Dir", "Len", "Data"] {
                        h.col(|ui| {
                            ui.strong(t);
                        });
                    }
                })
                .body(|body| {
                    body.rows(row_h, rows.len(), |mut row| {
                        let f = &tab.frames[rows[row.index()]];
                        row.set_selected(tab.selected == Some(f.seq));
                        let seq = f.seq;
                        row.col(|ui| {
                            ui.monospace(RichText::new(seq.to_string()).weak());
                        });
                        row.col(|ui| {
                            ui.monospace(&f.wall[..12.min(f.wall.len())]);
                        });
                        row.col(|ui| {
                            ui.monospace(RichText::new(format_dt(f.dt)).weak());
                        });
                        row.col(|ui| {
                            let (t, c) = match f.dir {
                                Dir::Rx => ("RX", ui.visuals().text_color()),
                                Dir::Tx => ("TX", tx_color),
                            };
                            ui.label(RichText::new(t).color(c).monospace());
                        });
                        row.col(|ui| {
                            ui.monospace(f.data.len().to_string());
                        });
                        row.col(|ui| {
                            if f.flags.partial {
                                ui.label(RichText::new("…").weak()).on_hover_text("partial: flushed after the timeout");
                            }
                            if f.flags.truncated {
                                ui.label(RichText::new("✂").weak()).on_hover_text("cut at the max frame length");
                            }
                            let mut text = RichText::new(preview(&f.data)).monospace();
                            if f.dir == Dir::Tx {
                                text = text.color(tx_color);
                            }
                            ui.add(egui::Label::new(text).truncate().selectable(false));
                        });
                        if row.response().clicked() {
                            tab.selected = Some(seq);
                            tab.autoscroll = false;
                        }
                    });
                });
        });
    }

    fn monitor(&mut self, ui: &mut egui::Ui) {
        let now = self.now();
        let Some(tab) = self.tabs.get_mut(self.current) else { return };
        let terms = parse_filter(&tab.monitor_filter);
        egui::Panel::top("monitor_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Newest frame matching");
                ui.add(egui::TextEdit::singleline(&mut tab.monitor_filter).desired_width(360.0)).on_hover_text(FILTER_HELP);
                if let Err(e) = &terms {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
            });
        });
        let found = terms.ok().and_then(|t| tab.frames.iter().rev().find(|f| frame_matches(f, &t)).cloned());
        let matches = found.as_ref().map(|_| ());
        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(f) = &found {
                egui::Grid::new("meta").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                    ui.weak("Time");
                    ui.monospace(&f.wall);
                    ui.end_row();
                    ui.weak("Age");
                    ui.monospace(format!("{:.1} s", now - f.t));
                    ui.end_row();
                    ui.weak("Direction");
                    ui.monospace(if f.dir == Dir::Rx { "RX" } else { "TX" });
                    ui.end_row();
                    ui.weak("Length");
                    ui.monospace(format!("{} B", f.data.len()));
                    ui.end_row();
                    ui.weak("Δt");
                    ui.monospace(format_dt(f.dt));
                    ui.end_row();
                    ui.weak("Type");
                    ui.monospace(if is_texty(&f.data) { "text" } else { "binary" });
                    ui.end_row();
                });
                ui.separator();
            }
            let _ = matches;
            frame_view(ui, found.as_ref(), ViewMode::Auto, "No frame matches yet.");
        });
    }

    fn terminal(&mut self, ui: &mut egui::Ui) {
        let macros: Vec<(String, String)> = self.macros.iter().map(|m| (m.name.clone(), m.key.clone())).collect();
        let mut run_macro = None;
        let leave = std::mem::take(&mut self.leave_terminal);
        let Some(tab) = self.tabs.get_mut(self.current) else { return };
        let path = tab.path.clone();
        let term_id = egui::Id::unique(("term", tab.id));
        let mut notes: Vec<(Level, String)> = Vec::new();

        egui::Panel::bottom("term_input").show(ui, |ui| {
            ui.add_space(2.0);
            let mut cancel = false;
            if let Some(up) = &tab.upload {
                ui.horizontal(|ui| {
                    ui.label(format!("Uploading {}", up.name));
                    ui.add(
                        egui::ProgressBar::new(up.sent as f32 / up.total.max(1) as f32)
                            .desired_width(240.0)
                            .text(format!("{} / {}", human_bytes(up.sent as u64), human_bytes(up.total as u64))),
                    );
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            }
            if cancel {
                // The worker reports where it stopped.
                tab.command(Command::CancelUpload);
            }
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 330.0).max(120.0);
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut tab.term_input)
                        .hint_text("Type a line — Enter sends it, Up/Down for history")
                        .font(TextStyle::Monospace)
                        .desired_width(w),
                );
                if edit.has_focus() && !tab.history.is_empty() {
                    let (up, down) = ui.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
                    if up {
                        let p = tab.history_pos.map_or(tab.history.len() - 1, |p| p.saturating_sub(1));
                        tab.history_pos = Some(p);
                        tab.term_input = tab.history[p].clone();
                    }
                    if down {
                        match tab.history_pos {
                            Some(p) if p + 1 < tab.history.len() => {
                                tab.history_pos = Some(p + 1);
                                tab.term_input = tab.history[p + 1].clone();
                            }
                            _ => {
                                tab.history_pos = None;
                                tab.term_input.clear();
                            }
                        }
                    }
                }
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if enter || ui.button("Send").clicked() {
                    let mut bytes = tab.term_input.clone().into_bytes();
                    bytes.extend_from_slice(tab.profile.send_end.bytes());
                    match tab.tx(&bytes) {
                        Ok(()) => {
                            if !tab.term_input.is_empty() && tab.history.last() != Some(&tab.term_input) {
                                tab.history.push(tab.term_input.clone());
                            }
                            tab.term_input.clear();
                            tab.history_pos = None;
                        }
                        Err(e) => notes.push((Level::Error, e)),
                    }
                    edit.request_focus();
                }
                if ui.add_enabled(tab.upload.is_none(), egui::Button::new("📁 Upload file…")).clicked() {
                    tab.upload_dialog = Some(UploadDialog { path: String::new(), error: None });
                }
                ui.checkbox(&mut tab.profile.local_echo, "Echo").on_hover_text("Show what you type (for devices that don't echo)");
                ui.checkbox(&mut tab.term.show_ctrl, "Ctrl bytes").on_hover_text("Show non-printable bytes as their hex value");
            });
            run_macro = macro_bar(ui, &macros);
            ui.add_space(2.0);
        });

        egui::CentralPanel::default().show(ui, |ui| {
            let dark = ui.visuals().dark_mode;
            let bg = ui.visuals().extreme_bg_color;
            let fg = ui.visuals().text_color();
            let focused = ui.memory(|m| m.has_focus(term_id));
            let stroke = if focused {
                egui::Stroke::new(1.5, ui.visuals().selection.bg_fill)
            } else {
                ui.visuals().widgets.noninteractive.bg_stroke
            };
            let frame = egui::Frame::new().fill(bg).stroke(stroke).inner_margin(6).corner_radius(3);
            let inner = frame.show(ui, |ui| {
                let rect = ui.available_rect_before_wrap();
                let resp = ui.interact(rect, term_id, egui::Sense::click());
                if resp.clicked() {
                    resp.request_focus();
                }
                if leave {
                    resp.surrender_focus();
                }
                let font = TextStyle::Monospace.resolve(ui.style());
                let row_h = ui.text_style_height(&TextStyle::Monospace);
                let cw = ui.painter().layout_no_wrap("M".into(), font.clone(), fg).size().x;
                ui.spacing_mut().item_spacing.y = 0.0;
                let lines = tab.term.lines.len();
                egui::ScrollArea::both()
                    .id_salt(("term_scroll", tab.id))
                    .stick_to_bottom(true)
                    .auto_shrink(false)
                    .show_rows(ui, row_h, lines, |ui, range| {
                        for i in range {
                            let job = tab.term.line_job(i, &font, dark, fg);
                            let r = ui.add(egui::Label::new(job).selectable(false).wrap_mode(egui::TextWrapMode::Extend));
                            if i == tab.term.row && focused {
                                let x = r.rect.left() + cw * tab.term.col as f32;
                                let cur = egui::Rect::from_min_size(egui::pos2(x, r.rect.top()), egui::vec2(cw, row_h));
                                ui.painter().rect_filled(cur, 0.0, fg.gamma_multiply(0.6));
                            } else if i == tab.term.row {
                                let x = r.rect.left() + cw * tab.term.col as f32;
                                let cur = egui::Rect::from_min_size(egui::pos2(x, r.rect.top()), egui::vec2(cw, row_h));
                                ui.painter().rect_stroke(cur, 0.0, egui::Stroke::new(1.0, fg.gamma_multiply(0.5)), egui::StrokeKind::Inside);
                            }
                        }
                    });
                if !focused && tab.term.lines.len() <= 1 && tab.term.lines[0].is_empty() {
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "Click here to type straight to the device",
                        TextStyle::Body.resolve(ui.style()),
                        fg.gamma_multiply(0.5),
                    );
                }
                resp
            });
            let resp = inner.inner;
            if resp.has_focus() {
                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        term_id,
                        egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
                    )
                });
                let bytes = ui.input(|i| keys_to_bytes(&i.events));
                if !bytes.is_empty()
                    && let Err(e) = tab.tx(&bytes)
                {
                    notes.push((Level::Error, e));
                }
            }
        });

        // A file dropped on the window while the Terminal shows opens the upload dialog with it.
        if let Some(dropped) = ui.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf())) {
            tab.upload_dialog = Some(UploadDialog { path: dropped.display().to_string(), error: None });
        }
        let mut browse = false;
        if let Some(dialog) = &mut tab.upload_dialog {
            let mut open = true;
            let mut start = None;
            egui::Window::new("Upload file")
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ui.ctx(), |ui| {
                    ui.label(format!("Sends a file's contents to {path} as raw bytes."));
                    ui.horizontal(|ui| {
                        ui.label("File");
                        ui.add_sized([360.0, 20.0], egui::TextEdit::singleline(&mut dialog.path).hint_text("/path/to/firmware.hex"));
                        if ui.button("Browse…").clicked() {
                            browse = true;
                        }
                    });
                    ui.weak("You can also drop a file on the Terminal.");
                    egui::Grid::new("pacing").num_columns(2).show(ui, |ui| {
                        ui.label("Delay per line");
                        ui.add(egui::DragValue::new(&mut tab.line_delay_ms).range(0.0..=5000.0).suffix(" ms"));
                        ui.end_row();
                        ui.label("Delay per byte");
                        ui.add(egui::DragValue::new(&mut tab.byte_delay_ms).range(0.0..=1000.0).suffix(" ms"));
                        ui.end_row();
                    });
                    if let Some(e) = &dialog.error {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                    if ui.add_enabled(tab.state == PortState::Open, egui::Button::new("Upload")).clicked() {
                        match std::fs::read(expand_home(dialog.path.trim())) {
                            Ok(data) => start = Some(data),
                            Err(e) => dialog.error = Some(format!("can't read it: {e}")),
                        }
                    }
                });
            if let Some(data) = start {
                let name = std::path::Path::new(dialog.path.trim()).file_name().map_or_else(|| dialog.path.clone(), |n| n.to_string_lossy().into_owned());
                notes.push((Level::Info, format!("uploading {name} ({})", human_bytes(data.len() as u64))));
                tab.upload = Some(Upload { name, sent: 0, total: data.len() });
                tab.command(Command::Upload { data, byte_delay_ms: tab.byte_delay_ms, line_delay_ms: tab.line_delay_ms });
                tab.upload_dialog = None;
            } else if !open {
                tab.upload_dialog = None;
            }
        }
        if browse {
            // The picker runs on its own thread so the window keeps drawing.
            let (tx, id, ctx) = (self.picked.0.clone(), tab.id, ui.ctx().clone());
            std::thread::spawn(move || {
                if let Some(file) = rfd::FileDialog::new().set_title("Upload file").pick_file() {
                    let _ = tx.send((id, file));
                    ctx.request_repaint();
                }
            });
        }
        for (level, text) in notes {
            self.note(Some(&path), level, text);
        }
        if let Some(i) = run_macro {
            self.run_macro(i);
        }
    }

    /// The raw stream as a hex dump: time, direction, offset, hex, ASCII.
    fn hex(&mut self, ui: &mut egui::Ui) {
        let Some(tab) = self.tabs.get_mut(self.current) else { return };
        let mut layout = tab.hex.layout();
        let colors = ByteColors::new(ui.visuals());
        egui::Panel::top("hex_bar").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Bytes per row");
                for w in [8, 16, 24, 32] {
                    ui.selectable_value(&mut layout.width, w, w.to_string());
                }
                ui.separator();
                ui.label("New row after");
                ui.add(egui::DragValue::new(&mut layout.gap_ms).range(0.0..=10_000.0).suffix(" ms"))
                    .on_hover_text("A pause this long starts a new row, so bursts line up; 0 never does");
                ui.separator();
                ui.checkbox(&mut layout.show_tx, "Show TX");
                ui.checkbox(&mut tab.hex_follow, "Follow");
                ui.separator();
                for (text, color, tip) in [
                    ("00", colors.zero, "zero byte"),
                    ("ctrl", colors.ctrl, "other control bytes (00–1F, 7F)"),
                    ("CR LF TAB", colors.space, "line breaks and tabs"),
                    ("80+", colors.high, "bytes 80–FF"),
                ] {
                    ui.label(RichText::new(text).monospace().color(color)).on_hover_text(tip);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.weak(format!(
                        "RX {}  TX {}  ·  {} rows",
                        human_bytes(tab.hex.total[0]),
                        human_bytes(tab.hex.total[1]),
                        tab.hex.rows.len()
                    ));
                });
            });
        });
        tab.hex.set_layout(layout);

        egui::CentralPanel::no_frame().show(ui, |ui| {
            let font = TextStyle::Monospace.resolve(ui.style());
            let cw = ui.painter().layout_no_wrap("0".into(), font.clone(), Color32::WHITE).size().x;
            let width = layout.width;
            let hex_w = cw * (width * 3 + width / 8) as f32 + 8.0;
            let row_h = ui.text_style_height(&TextStyle::Monospace) + 4.0;
            let tx_color = ui.visuals().selection.bg_fill;
            let mut copy = None;
            TableBuilder::new(ui)
                .striped(true)
                .sense(egui::Sense::click())
                .stick_to_bottom(tab.hex_follow)
                .animate_scrolling(false)
                .column(Column::exact(96.0))
                .column(Column::exact(30.0))
                .column(Column::exact(cw * 9.0 + 8.0))
                .column(Column::exact(hex_w))
                .column(Column::remainder())
                .min_scrolled_height(0.0)
                .header(row_h, |mut h| {
                    for t in ["Time", "Dir", "Offset", "Hex", "ASCII"] {
                        h.col(|ui| {
                            ui.strong(t);
                        });
                    }
                })
                .body(|body| {
                    body.rows(row_h, tab.hex.rows.len(), |mut row| {
                        let r = &tab.hex.rows[row.index()];
                        row.col(|ui| {
                            ui.monospace(RichText::new(&r.wall[..12.min(r.wall.len())]).weak());
                        });
                        row.col(|ui| {
                            let (t, c) = match r.dir {
                                hexview::Dir::Rx => ("RX", ui.visuals().text_color()),
                                hexview::Dir::Tx => ("TX", tx_color),
                            };
                            ui.label(RichText::new(t).monospace().color(c));
                        });
                        row.col(|ui| {
                            ui.monospace(RichText::new(format!("{:08X}", r.offset)).weak());
                        });
                        row.col(|ui| {
                            ui.add(egui::Label::new(hex_job(&r.bytes, &font, &colors)).selectable(false).wrap_mode(egui::TextWrapMode::Extend));
                        });
                        row.col(|ui| {
                            ui.add(egui::Label::new(ascii_job(&r.bytes, &font, &colors)).selectable(false).wrap_mode(egui::TextWrapMode::Extend));
                        });
                        row.response().context_menu(|ui| {
                            if ui.button("Copy hex").clicked() {
                                copy = Some(r.bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" "));
                            }
                            if ui.button("Copy as escaped text").clicked() {
                                copy = Some(escape_text(&r.bytes));
                            }
                            if ui.button("Copy offset").clicked() {
                                copy = Some(format!("{:08X}", r.offset));
                            }
                        });
                    });
                });
            if let Some(text) = copy {
                ui.ctx().copy_text(text);
            }
        });
    }

    fn plot(&mut self, ui: &mut egui::Ui) {
        let now = self.now();
        let Some(tab) = self.tabs.get_mut(self.current) else { return };
        egui::Panel::left("parsers").resizable(true).default_size(300.0).min_size(220.0).show(ui, |ui| {
            ui.strong("Values");
            ui.weak("Each regex pulls a number from every RX text frame (the first group, or the whole match). One line each.");
            ui.separator();
            let mut remove = None;
            for (i, p) in tab.parsers.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut p.enabled, "");
                    ui.add(egui::TextEdit::singleline(&mut p.name).desired_width(90.0));
                    if ui.small_button("✖").clicked() {
                        remove = Some(i);
                    }
                    ui.weak(format!("{} pts", p.points.len()));
                });
                if ui.add(egui::TextEdit::singleline(&mut p.pattern).font(TextStyle::Monospace).desired_width(f32::INFINITY)).changed() {
                    p.re = compile(&p.pattern);
                }
                if let Err(e) = &p.re {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
                ui.add_space(4.0);
            }
            if let Some(i) = remove {
                tab.parsers.remove(i);
            }
            ui.horizontal(|ui| {
                if ui.button("➕ Add").clicked() {
                    tab.parsers.push(Parser::new("value", r"(-?\d+(?:\.\d+)?)", true));
                }
                ui.menu_button("From library…", |ui| {
                    for (name, re) in [
                        ("First number", r"(-?\d+(?:\.\d+)?)"),
                        ("key=value", r"=\s*(-?\d+(?:\.\d+)?)"),
                        ("Percentage", r"(-?\d+(?:\.\d+)?)\s*%"),
                        ("JSON \"value\"", r#""value"\s*:\s*(-?[\d.eE+-]+)"#),
                    ] {
                        if ui.button(name).clicked() {
                            tab.parsers.push(Parser::new(name, re, true));
                        }
                    }
                });
            });
        });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Window");
                for (secs, label) in [(60.0, "1m"), (300.0, "5m"), (600.0, "10m"), (3600.0, "1h"), (f64::INFINITY, "all")] {
                    ui.selectable_value(&mut tab.plot_window, secs, label);
                }
            });
            if tab.parsers.is_empty() {
                ui.add_space(20.0);
                ui.weak("No values to plot. Add a regex on the left.");
                if tab.frames.iter().any(|f| !is_texty(&f.data)) {
                    ui.weak("This port's frames are binary; parsers read text. Binary values will come from external decoders later.");
                }
                return;
            }
            let from = now - tab.plot_window;
            Plot::new(("plot", tab.id)).legend(Legend::default()).x_axis_label("seconds").show(ui, |plot_ui| {
                for p in tab.parsers.iter().filter(|p| p.enabled) {
                    let start = p.points.partition_point(|pt| pt[0] < from);
                    let pts: Vec<[f64; 2]> = p.points[start..].iter().map(|pt| [pt[0] - now, pt[1]]).collect();
                    plot_ui.line(Line::new(p.name.as_str(), PlotPoints::from(pts)));
                }
            });
        });
    }

    /// The settings that don't earn a place in the bar.
    fn more_dialog(&mut self, ctx: &egui::Context) {
        if !self.more_open {
            return;
        }
        let Some(tab) = self.tabs.get_mut(self.current) else {
            self.more_open = false;
            return;
        };
        let mut open = true;
        let before = tab.profile.clone();
        let title = format!("More settings — {}", short(tab.name()));
        egui::Window::new(title)
            .id(egui::Id::unique("more_settings"))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let p = &mut tab.profile;
                egui::Grid::new("more_grid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.label("Max frame length");
                    ui.add(egui::DragValue::new(&mut p.max_len).range(16..=1 << 20).suffix(" B"))
                        .on_hover_text("Longer frames are cut here and marked ✂");
                    ui.end_row();
                    ui.label("Flush a partial frame after");
                    ui.add(egui::DragValue::new(&mut p.flush_ms).range(10.0..=60_000.0).suffix(" ms"))
                        .on_hover_text("So a device that never sends a line ending still shows up");
                    ui.end_row();
                });
                ui.separator();
                ui.checkbox(&mut p.local_echo, "Local echo in the Terminal");
                ui.checkbox(&mut p.tx_in_table, "Show sent frames in Observe");
                ui.checkbox(&mut p.reconnect, "Reopen when the device comes back (match by USB serial)");
            });
        if (tab.profile.max_len, tab.profile.flush_ms, tab.profile.reconnect) != (before.max_len, before.flush_ms, before.reconnect) {
            tab.reconfigure();
        }
        if !open {
            self.more_open = false;
        }
    }

    fn capture_dialog(&mut self, ctx: &egui::Context) {
        let Some(tab) = self.tabs.get_mut(self.current) else { return };
        let Some(d) = &mut tab.capture_dialog else { return };
        let path = tab.path.clone();
        let mut open = true;
        let mut start = false;
        egui::Window::new(format!("Capture {}", short(&path)))
            .id(egui::Id::unique("capture_dialog"))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label("Writes this port's traffic to a file until you stop it.");
                egui::Grid::new("capture_grid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.label("File");
                    ui.add_sized([420.0, 20.0], egui::TextEdit::singleline(&mut d.path).font(TextStyle::Monospace));
                    ui.end_row();
                    ui.label("Format");
                    ui.vertical(|ui| {
                        for f in capture::Format::ALL {
                            if ui.radio_value(&mut d.format, f, f.label()).changed() {
                                for other in capture::Format::ALL {
                                    if let Some(stem) = d.path.strip_suffix(&format!(".{}", other.ext())) {
                                        d.path = format!("{stem}.{}", f.ext());
                                        break;
                                    }
                                }
                            }
                        }
                    });
                    ui.end_row();
                    ui.label("");
                    ui.checkbox(&mut d.include_tx, "Include what is sent (TX)");
                    ui.end_row();
                });
                ui.weak("Frames: one line per frame — time, RX/TX, length, then text (escaped) or hex.");
                if let Some(e) = &d.error {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
                ui.separator();
                if ui.button("⏺ Start capture").clicked() {
                    start = true;
                }
            });
        if start {
            let file = expand_home(d.path.trim());
            match Capture::start(file, d.format, d.include_tx) {
                Ok(c) => {
                    let text = format!("capturing to {}", c.path.display());
                    self.capture_defaults.format = d.format;
                    self.capture_defaults.include_tx = d.include_tx;
                    tab.capture = Some(c);
                    tab.capture_dialog = None;
                    self.note(Some(&path), Level::Info, text);
                }
                Err(e) => d.error = Some(e),
            }
        } else if !open {
            tab.capture_dialog = None;
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let mut open = true;
        egui::Window::new("⚙ Settings")
            .id(egui::Id::unique("settings"))
            .collapsible(false)
            .resizable(true)
            .default_size([760.0, 640.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.settings_page, SettingsPage::Appearance, "🎨 Appearance");
                    ui.selectable_value(&mut self.settings_page, SettingsPage::Keys, "⌨ Keys");
                    ui.selectable_value(&mut self.settings_page, SettingsPage::Macros, "▶ Macros");
                    ui.selectable_value(&mut self.settings_page, SettingsPage::Capture, "⏺ Capture");
                });
                ui.separator();
                egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| match self.settings_page {
                    SettingsPage::Appearance => self.appearance_page(ui),
                    SettingsPage::Keys => self.keys_page(ui),
                    SettingsPage::Macros => self.macros_page(ui),
                    SettingsPage::Capture => self.capture_page(ui),
                });
                ui.separator();
                match &self.config_path {
                    Some(p) => ui.weak(format!("Saved automatically to {}", p.display())),
                    None => ui.weak("Not saved (no config file)."),
                };
            });
        if !open {
            self.settings_open = false;
            self.recording = None;
        }
    }

    fn appearance_page(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("look").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("Theme");
            egui::ComboBox::from_id_salt("theme").width(200.0).selected_text(&self.theme).show_ui(ui, |ui| {
                for name in theme::names(&self.themes) {
                    ui.selectable_value(&mut self.theme, name.clone(), name);
                }
            });
            ui.end_row();
            ui.label("Opacity");
            ui.add(egui::Slider::new(&mut self.opacity, theme::MIN_OPACITY..=1.0).fixed_decimals(2))
                .on_hover_text("Lets the desktop show through the window (needs a compositor)");
            ui.end_row();
        });
        ui.add_space(8.0);
        ui.weak("Themes are listed under `themes:` in the config file as #rrggbb colours; copy one to make your own.");
    }

    fn keys_page(&mut self, ui: &mut egui::Ui) {
        let record_hint = recording_hint(ui);
        ui.weak("Like Ctrl+Shift+W, F12 or Escape; empty for none. While the Terminal has focus only Leave the Terminal works.");
        ui.add_space(4.0);
        let mut seen: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        // Wide enough for the longest shortcut (at least "Ctrl+Shift+PageDown").
        let font = TextStyle::Monospace.resolve(ui.style());
        let widest = Action::ALL
            .iter()
            .map(|a| keys::get(&self.keys, *a).to_string())
            .chain(["Ctrl+Shift+PageDown".to_string()])
            .map(|t| ui.painter().layout_no_wrap(t, font.clone(), Color32::WHITE).size().x)
            .fold(0.0, f32::max);
        let key_w = widest + 24.0;
        egui::Grid::new("keys_grid").num_columns(4).striped(true).spacing([10.0, 4.0]).show(ui, |ui| {
            for a in Action::ALL {
                ui.label(a.label());
                let entry = self.keys.entry(a.id().to_string()).or_insert_with(|| a.default_key().to_string());
                let parsed = keys::parse(entry);
                let mut edit = egui::TextEdit::singleline(entry).font(TextStyle::Monospace);
                if parsed.is_err() {
                    edit = edit.text_color(ui.visuals().error_fg_color);
                }
                let r = ui.add_sized([key_w, 20.0], edit);
                if let Err(e) = &parsed {
                    r.on_hover_text(e);
                }
                if let Ok(Some(s)) = parsed {
                    seen.entry(keys::format(s.modifiers, s.logical_key)).or_default().push(a.label());
                }
                let recording = self.recording == Some(Recording::Action(a));
                if ui.selectable_label(recording, if recording { record_hint.as_str() } else { "Record" }).clicked() {
                    self.recording = if recording { None } else { Some(Recording::Action(a)) };
                }
                if ui.add_enabled(entry != a.default_key(), egui::Button::new("Default").small()).clicked() {
                    *entry = a.default_key().to_string();
                }
                ui.end_row();
            }
        });
        for m in &self.macros {
            if let Ok(Some(s)) = keys::parse(&m.key) {
                seen.entry(keys::format(s.modifiers, s.logical_key)).or_default().push("a macro");
            }
        }
        for (key, users) in seen.iter().filter(|(_, u)| u.len() > 1) {
            ui.colored_label(Color32::from_rgb(230, 170, 60), format!("{key} is used by: {}", users.join(", ")));
        }
    }

    fn macros_page(&mut self, ui: &mut egui::Ui) {
        let record_hint = recording_hint(ui);
        ui.weak(r"Each macro sends its text to the current tab's port. Escapes: \r \n \t \e \0 \xHH \\ — and \w(ms) waits, e.g. AT\r\w(300)ATI\r");
        ui.add_space(4.0);
        let mut remove = None;
        let mut swap = None;
        let count = self.macros.len();
        for (i, m) in self.macros.iter_mut().enumerate() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut m.name).hint_text("name").desired_width(160.0));
                    let bad = keys::parse(&m.key).is_err();
                    let mut edit = egui::TextEdit::singleline(&mut m.key).hint_text("no key").font(TextStyle::Monospace);
                    if bad {
                        edit = edit.text_color(ui.visuals().error_fg_color);
                    }
                    ui.add_sized([200.0, 20.0], edit);
                    let recording = self.recording == Some(Recording::Macro(i));
                    if ui.selectable_label(recording, if recording { record_hint.as_str() } else { "Record" }).clicked() {
                        self.recording = if recording { None } else { Some(Recording::Macro(i)) };
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("✖").on_hover_text("Delete").clicked() {
                            remove = Some(i);
                        }
                        if ui.add_enabled(i + 1 < count, egui::Button::new("⬇").small()).clicked() {
                            swap = Some((i, i + 1));
                        }
                        if ui.add_enabled(i > 0, egui::Button::new("⬆").small()).clicked() {
                            swap = Some((i - 1, i));
                        }
                    });
                });
                ui.add(egui::TextEdit::singleline(&mut m.text).hint_text(r"text, e.g. reboot\r").desired_width(f32::INFINITY).font(TextStyle::Monospace));
                match config::macro_steps(&m.text) {
                    Ok(steps) => {
                        let bytes: usize = steps.iter().map(|(_, b)| b.len()).sum();
                        let wait: f64 = steps.iter().map(|(w, _)| w).sum();
                        let mut text = format!("{bytes} bytes");
                        if steps.len() > 1 {
                            text += &format!(" in {} parts over {:.0} ms", steps.len(), wait * 1000.0);
                        }
                        ui.weak(text);
                    }
                    Err(e) => {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                }
            });
        }
        if let Some(i) = remove {
            self.macros.remove(i);
            self.recording = None;
        }
        if let Some((a, b)) = swap {
            self.macros.swap(a, b);
        }
        if ui.button("➕ Add macro").clicked() {
            self.macros.push(Macro::default());
        }
    }

    fn capture_page(&mut self, ui: &mut egui::Ui) {
        let d = &mut self.capture_defaults;
        egui::Grid::new("capture_defaults").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("Folder for new captures");
            ui.add_sized([320.0, 20.0], egui::TextEdit::singleline(&mut d.dir).font(TextStyle::Monospace));
            ui.end_row();
            ui.label("Format");
            egui::ComboBox::from_id_salt("cap_fmt").selected_text(d.format.label()).show_ui(ui, |ui| {
                for f in capture::Format::ALL {
                    ui.selectable_value(&mut d.format, f, f.label());
                }
            });
            ui.end_row();
            ui.label("");
            ui.checkbox(&mut d.include_tx, "Include what is sent (TX)");
            ui.end_row();
        });
        ui.weak("Files are named <port>-<date>-<time>.bin or .log; the name can be changed when a capture starts.");
    }
}

/// Lists the ports every two seconds on a background thread, sending the list when it changes.
fn watch_ports(ctx: egui::Context) -> Receiver<Vec<PortInfo>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("port-watch".into())
        .spawn(move || {
            let mut last = port::list();
            loop {
                std::thread::sleep(Duration::from_secs(2));
                let now = port::list();
                if now != last {
                    if tx.send(now.clone()).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                    last = now;
                }
            }
        })
        .expect("spawn port watcher");
    rx
}

/// `~/x` to the home directory.
fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().map_or_else(|| PathBuf::from(path), |h| h.join(rest)),
        None => PathBuf::from(path),
    }
}

fn send_now(tab: &mut Tab, now: f64) -> Result<(), String> {
    let mut bytes = match tab.send.format {
        SendFormat::Text => tab.send.text.clone().into_bytes(),
        SendFormat::Escaped => parse_escaped(&tab.send.text)?,
        SendFormat::Hex => parse_hex(&tab.send.text)?,
    };
    if tab.send.format != SendFormat::Hex {
        bytes.extend_from_slice(tab.profile.send_end.bytes());
    }
    if tab.send.wait {
        tab.send.replies.clear();
        tab.send.waiting_until = Some(now + tab.send.wait_secs);
    }
    tab.tx(&bytes)?;
    tab.send.sent += 1;
    Ok(())
}

/// Keystrokes as a terminal would send them. Everything goes: Ctrl and
/// Ctrl+Shift letters as control codes, Alt as an Esc prefix, function keys
/// as their VT sequences.
fn keys_to_bytes(events: &[egui::Event]) -> Vec<u8> {
    let mut out = Vec::new();
    for ev in events {
        match ev {
            egui::Event::Text(t) => out.extend(t.bytes()),
            egui::Event::Copy => out.push(0x03),
            egui::Event::Cut => out.push(0x18),
            egui::Event::Paste(t) => out.extend(t.bytes()),
            egui::Event::Key { key, pressed: true, modifiers, .. } => {
                if modifiers.alt && !modifiers.ctrl {
                    let name = key.name();
                    if name.len() == 1 {
                        out.push(0x1b);
                        let c = name.as_bytes()[0];
                        out.push(if modifiers.shift { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() });
                        continue;
                    }
                }
                if modifiers.ctrl || modifiers.command {
                    // Ctrl+C/X/V arrive as Copy/Cut/Paste above.
                    let name = key.name();
                    if name.len() == 1 && !matches!(*key, Key::C | Key::X | Key::V) {
                        let c = name.as_bytes()[0].to_ascii_uppercase();
                        if c.is_ascii_uppercase() {
                            out.push(c - b'@');
                            continue;
                        }
                    }
                    match key {
                        Key::OpenBracket => out.push(0x1b),
                        Key::Backslash => out.push(0x1c),
                        Key::CloseBracket => out.push(0x1d),
                        Key::Space => out.push(0x00),
                        _ => {}
                    }
                }
                let seq: &[u8] = match key {
                    Key::Enter => b"\r",
                    Key::Backspace => b"\x7f",
                    Key::Tab if modifiers.shift => b"\x1b[Z",
                    Key::Tab => b"\t",
                    Key::Escape => b"\x1b",
                    Key::ArrowUp => b"\x1b[A",
                    Key::ArrowDown => b"\x1b[B",
                    Key::ArrowRight => b"\x1b[C",
                    Key::ArrowLeft => b"\x1b[D",
                    Key::Home => b"\x1b[H",
                    Key::End => b"\x1b[F",
                    Key::Insert => b"\x1b[2~",
                    Key::Delete => b"\x1b[3~",
                    Key::PageUp => b"\x1b[5~",
                    Key::PageDown => b"\x1b[6~",
                    Key::F1 => b"\x1bOP",
                    Key::F2 => b"\x1bOQ",
                    Key::F3 => b"\x1bOR",
                    Key::F4 => b"\x1bOS",
                    Key::F5 => b"\x1b[15~",
                    Key::F6 => b"\x1b[17~",
                    Key::F7 => b"\x1b[18~",
                    Key::F8 => b"\x1b[19~",
                    Key::F9 => b"\x1b[20~",
                    Key::F10 => b"\x1b[21~",
                    Key::F11 => b"\x1b[23~",
                    Key::F12 => b"\x1b[24~",
                    _ => b"",
                };
                out.extend_from_slice(seq);
            }
            _ => {}
        }
    }
    out
}

/// "press a key…", or the modifiers held so far ("Ctrl+Shift+…").
fn recording_hint(ui: &egui::Ui) -> String {
    let held = keys::held(ui.input(|i| i.modifiers));
    if held.is_empty() { "press a key…".into() } else { format!("{held}…") }
}

/// A row of macro buttons; returns the one clicked.
fn macro_bar(ui: &mut egui::Ui, macros: &[(String, String)]) -> Option<usize> {
    if macros.is_empty() {
        return None;
    }
    let mut hit = None;
    ui.horizontal_wrapped(|ui| {
        ui.weak("Macros");
        for (i, (name, key)) in macros.iter().enumerate() {
            let text = if key.is_empty() { name.clone() } else { format!("{name}  {key}") };
            if ui.small_button(text).clicked() {
                hit = Some(i);
            }
        }
    });
    hit
}

/// Colours for the classes of byte in the Hex view.
struct ByteColors {
    text: Color32,
    zero: Color32,
    ctrl: Color32,
    space: Color32,
    high: Color32,
}

impl ByteColors {
    fn new(v: &egui::Visuals) -> Self {
        let dark = v.dark_mode;
        let pick = |d: [u8; 3], l: [u8; 3]| {
            let [r, g, b] = if dark { d } else { l };
            Color32::from_rgb(r, g, b)
        };
        Self {
            text: v.text_color(),
            zero: v.text_color().gamma_multiply(0.35),
            ctrl: pick([229, 192, 123], [160, 105, 0]),
            space: pick([97, 175, 239], [30, 90, 200]),
            high: pick([198, 120, 221], [150, 40, 160]),
        }
    }

    fn of(&self, b: u8) -> Color32 {
        match b {
            0 => self.zero,
            b'\r' | b'\n' | b'\t' => self.space,
            0x20..=0x7e => self.text,
            0x80..=0xff => self.high,
            _ => self.ctrl,
        }
    }
}

/// "48 65 6C 6C  6F …", coloured by byte class, with a gap every 8 bytes.
fn hex_job(bytes: &[u8], font: &egui::FontId, c: &ByteColors) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    for (i, &b) in bytes.iter().enumerate() {
        let sep = if i + 1 < bytes.len() && (i + 1) % 8 == 0 { "  " } else { " " };
        job.append(&format!("{b:02X}{sep}"), 0.0, egui::TextFormat::simple(font.clone(), c.of(b)));
    }
    job
}

/// The bytes as ASCII, with "." for anything not printable.
fn ascii_job(bytes: &[u8], font: &egui::FontId, c: &ByteColors) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    for &b in bytes {
        let ch = if (0x20..0x7f).contains(&b) { b as char } else { '.' };
        job.append(&ch.to_string(), 0.0, egui::TextFormat::simple(font.clone(), c.of(b)));
    }
    job
}

fn frame_view(ui: &mut egui::Ui, frame: Option<&Frame>, mode: ViewMode, empty: &str) {
    let Some(f) = frame else {
        ui.weak(empty);
        return;
    };
    let mode = match mode {
        ViewMode::Auto if is_texty(&f.data) => ViewMode::Text,
        ViewMode::Auto => ViewMode::Hex,
        m => m,
    };
    let text = match mode {
        ViewMode::Text => strip_ansi(&String::from_utf8_lossy(&f.data)),
        _ => hex_dump(&f.data),
    };
    egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
        ui.add(egui::Label::new(RichText::new(text).monospace()).wrap_mode(egui::TextWrapMode::Extend));
    });
}

fn format_dt(dt: f64) -> String {
    if dt >= 1.0 { format!("+{dt:.2} s") } else { format!("+{:.1} ms", dt * 1000.0) }
}

fn state_dot(state: PortState) -> (&'static str, Color32) {
    match state {
        PortState::Open => ("●", Color32::from_rgb(90, 190, 110)),
        PortState::Waiting | PortState::Opening => ("◐", Color32::from_rgb(230, 170, 60)),
        PortState::Closed => ("○", Color32::GRAY),
    }
}

/// An input line's state: a lamp (green on, dark off, hollow unknown) and its name.
fn led(ui: &mut egui::Ui, name: &str, on: Option<bool>) -> egui::Response {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        let (rect, _) = ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
        let off = ui.visuals().widgets.inactive.bg_fill;
        match on {
            Some(true) => ui.painter().circle_filled(rect.center(), 4.0, Color32::from_rgb(90, 200, 110)),
            Some(false) => ui.painter().circle_filled(rect.center(), 4.0, off),
            None => ui.painter().circle_stroke(rect.center(), 3.5, egui::Stroke::new(1.0, ui.visuals().weak_text_color())),
        };
        let mut text = RichText::new(name).small();
        if on.is_none() {
            text = text.weak();
        }
        ui.label(text);
    })
    .response
}

impl eframe::App for App {
    /// See-through when the opacity is below 1.
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        if self.opacity < 1.0 { [0.0; 4] } else { visuals.panel_fill.to_normalized_gamma_f32() }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let look = (self.theme.clone(), self.opacity);
        if self.applied_look.as_ref() != Some(&look) {
            if let Err(e) = theme::apply(&ctx, &look.0, look.1, &self.themes) {
                self.note(None, Level::Error, format!("{e}; using the system theme"));
            }
            self.applied_look = Some(look);
        }
        // Ctrl+plus/minus belong to the device while the Terminal has focus.
        ctx.options_mut(|o| o.zoom_with_keyboard = !self.term_focused);
        self.tick(&ctx);
        self.handle_keys(&ctx);

        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        egui::Panel::top("port_tabs")
            .frame(egui::Frame::new().fill(ui.visuals().extreme_bg_color).inner_margin(egui::Margin { left: 6, right: 6, top: 4, bottom: 0 }))
            .show_separator_line(true)
            .show(ui, |ui| self.port_tabs(ui));
        if !self.tabs.is_empty() {
            egui::Panel::top("settings_bar")
                .frame(egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(8, 5)))
                .show(ui, |ui| self.settings_bar(ui));
            egui::Panel::top("views").show(ui, |ui| self.view_tabs(ui));
        }
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        if self.show_bottom {
            egui::Panel::bottom("bottom").resizable(true).default_size(220.0).min_size(80.0).show(ui, |ui| self.bottom_pane(ui));
        }

        let view = self.tabs.get(self.current).map(|t| t.view);
        match view {
            None => {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.centered_and_justified(|ui| ui.weak("No ports open. Click ➕ above, or press Ctrl+T."));
                });
            }
            Some(View::Observe) => {
                egui::CentralPanel::default().show(ui, |ui| self.observe(ui));
            }
            Some(View::Monitor) => {
                egui::CentralPanel::default().show(ui, |ui| self.monitor(ui));
            }
            Some(View::Terminal) => {
                egui::CentralPanel::default().show(ui, |ui| self.terminal(ui));
            }
            Some(View::Plot) => {
                egui::CentralPanel::default().show(ui, |ui| self.plot(ui));
            }
            Some(View::Hex) => {
                egui::CentralPanel::default().show(ui, |ui| self.hex(ui));
            }
        }
        self.more_dialog(&ctx);
        self.capture_dialog(&ctx);
        self.settings_window(&ctx);

        self.term_focused = match self.tabs.get(self.current) {
            Some(t) if t.view == View::Terminal => ctx.memory(|m| m.has_focus(egui::Id::unique(("term", t.id)))),
            _ => false,
        };
        let closing = ctx.input(|i| i.viewport().close_requested());
        if closing {
            for tab in &mut self.tabs {
                if let Some(c) = tab.capture.take() {
                    let _ = c.stop();
                }
            }
        }
        self.save_if_due(&ctx, closing);
    }
}

/// Pseudo-terminal "devices" for the tests: the app opens the pty's device
/// end like any serial port; a thread on the other end plays the device.
#[cfg(all(test, unix))]
mod fake {
    use std::io::{Read, Write};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use serialport::{SerialPort, TTYPort};

    pub struct Device {
        pub path: String,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for Device {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    pub enum Kind {
        /// Prints "temp=… hum=…" lines; answers "id".
        Sensor,
        /// Echoes keystrokes; runs help/ls/uptime with ANSI colours.
        Shell,
        /// A binary request every 300 ms and its reply 30 ms later.
        Meter,
        /// Records what it receives into `got`.
        Sink(Arc<std::sync::Mutex<Vec<u8>>>),
    }

    const PROMPT: &str = "\x1b[1;32mroot@router\x1b[0m:\x1b[1;34m~\x1b[0m# ";

    pub fn start(kind: Kind) -> Device {
        let (mut master, slave) = TTYPort::pair().expect("pty pair");
        let path = slave.name().unwrap();
        drop(slave);
        master.set_timeout(Duration::from_millis(10)).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            let t0 = Instant::now();
            let mut next = 0.0;
            let mut n = 0u32;
            let mut line = Vec::new();
            let mut pending: Vec<(f64, Vec<u8>)> = Vec::new();
            let mut buf = [0u8; 256];
            if let Kind::Shell = kind {
                let _ = master.write_all(format!("\r\nBusyBox v1.36.1 built-in shell (ash)\r\n\r\n{PROMPT}").as_bytes());
            }
            while !flag.load(Ordering::Relaxed) {
                let now = t0.elapsed().as_secs_f64();
                let input = match master.read(&mut buf) {
                    Ok(k) => buf[..k].to_vec(),
                    Err(_) => Vec::new(),
                };
                let mut out = Vec::new();
                pending.retain(|(t, b)| {
                    if *t <= now {
                        out.extend_from_slice(b);
                        false
                    } else {
                        true
                    }
                });
                match &kind {
                    Kind::Sensor => {
                        if now >= next {
                            next = now + 0.1;
                            n += 1;
                            let x = now * 2.0;
                            out.extend(format!("temp={:.2} hum={:.1}\r\n", 21.0 + 2.0 * x.sin(), 45.0 + 4.0 * x.cos()).bytes());
                        }
                        line.extend_from_slice(&input);
                        while let Some(p) = line.iter().position(|&b| b == b'\r' || b == b'\n') {
                            let cmd: Vec<u8> = line.drain(..=p).collect();
                            match String::from_utf8_lossy(&cmd).trim() {
                                "" => {}
                                "id" => pending.push((now + 0.05, b"sensor v1.4 (serial 8573)\r\n".to_vec())),
                                "help" => pending.push((now + 0.05, b"cmds: help, id\r\n".to_vec())),
                                other => pending.push((now + 0.05, format!("\x1b[31mERR\x1b[0m '{other}'\r\n").into_bytes())),
                            }
                        }
                    }
                    Kind::Shell => {
                        for &b in &input {
                            match b {
                                b'\r' => {
                                    out.extend(b"\r\n");
                                    let cmd = String::from_utf8_lossy(&line).trim().to_string();
                                    line.clear();
                                    out.extend(
                                        match cmd.as_str() {
                                            "" => String::new(),
                                            "help" => "Built-in commands:\r\n  help ls uptime\r\n".into(),
                                            "ls" => "\x1b[1;34mbin\x1b[0m  \x1b[1;34metc\x1b[0m  \x1b[1;32minit\x1b[0m  \x1b[36mlinuxrc\x1b[0m -> bin/busybox\r\n".into(),
                                            "uptime" => " 14:12:09 up 13 min,  load average: 0.08, 0.03, 0.01\r\n".into(),
                                            other => format!("-ash: {other}: not found\r\n"),
                                        }
                                        .bytes(),
                                    );
                                    out.extend(PROMPT.bytes());
                                }
                                0x7f => {
                                    if line.pop().is_some() {
                                        out.extend(b"\x08 \x08");
                                    }
                                }
                                0x03 => {
                                    line.clear();
                                    out.extend(format!("^C\r\n{PROMPT}").bytes());
                                }
                                0x20..=0x7e => {
                                    line.push(b);
                                    out.push(b);
                                }
                                _ => {}
                            }
                        }
                    }
                    Kind::Meter => {
                        if now >= next {
                            next = now + 0.3;
                            n += 1;
                            out.extend([0x01, 0x03, 0x00, 0x00, 0x00, 0x04, 0x44, 0x09]);
                            let v = (2300 + n % 40) as u16;
                            let mut reply = vec![0x01, 0x03, 0x08];
                            reply.extend(v.to_be_bytes());
                            reply.extend([0x00, 0x32, 0x13, 0x88, 0x00, 0x00, 0xa5, 0x5a]);
                            pending.push((now + 0.03, reply));
                        }
                    }
                    Kind::Sink(got) => got.lock().unwrap().extend_from_slice(&input),
                }
                if !out.is_empty() {
                    let _ = master.write_all(&out);
                }
            }
        });
        Device { path, stop, thread: Some(thread) }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    fn step_for(harness: &mut Harness<'_, App>, secs: f64) {
        let until = Instant::now() + Duration::from_secs_f64(secs);
        while Instant::now() < until {
            harness.step();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_until(harness: &mut Harness<'_, App>, what: &str, mut done: impl FnMut(&App) -> bool) {
        let until = Instant::now() + Duration::from_secs(5);
        while !done(harness.state()) {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            harness.step();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Renders each view, against pty devices, to target/ui-snapshots/ (cargo test -- --ignored).
    #[test]
    #[ignore]
    fn render_views() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/ui-snapshots");
        std::fs::create_dir_all(&dir).unwrap();
        let sensor = fake::start(fake::Kind::Sensor);
        let shell = fake::start(fake::Kind::Shell);
        let meter = fake::start(fake::Kind::Meter);
        let mut harness = Harness::builder()
            .with_size([1400.0, 900.0])
            .with_accessibility_check(false)
            .wgpu()
            .build_eframe(|cc| App::new(cc.egui_ctx.clone(), None));
        {
            let app = harness.state_mut();
            app.open_tab(sensor.path.clone(), Profile::default());
            app.tabs[0].parsers = vec![Parser::new("temp", r"temp=(-?[\d.]+)", true), Parser::new("hum", r"hum=(-?[\d.]+)", true)];
            app.tabs[0].send.text = "id".into();
            app.open_tab(shell.path.clone(), Profile { framer: framer::Kind::Line(LineEnd::Any), send_end: SendEnd::Cr, ..Default::default() });
            app.tabs[1].view = View::Terminal;
            let meter_profile = Profile {
                baud: 9600,
                parity: Parity::Even,
                framer: framer::Kind::IdleGap { ms: 10.0 },
                send_end: SendEnd::None,
                ..Default::default()
            };
            app.open_tab(meter.path.clone(), meter_profile);
            app.current = 0;
        }
        wait_until(&mut harness, "all three open", |a| a.tabs.iter().all(|t| t.state == PortState::Open));
        step_for(&mut harness, 2.0);
        let shoot = |harness: &mut Harness<'_, App>, name: &str| {
            for _ in 0..3 {
                harness.step();
            }
            harness.render().unwrap().save(dir.join(format!("{name}.png"))).unwrap();
        };
        shoot(&mut harness, "1-observe-sensor");
        harness.state_mut().tabs[0].view = View::Plot;
        shoot(&mut harness, "2-plot-sensor");
        {
            let app = harness.state_mut();
            app.current = 2;
            app.tabs[2].monitor_filter = "dir:rx len:>8".into();
            app.tabs[2].view = View::Monitor;
        }
        shoot(&mut harness, "3-monitor-meter");
        harness.state_mut().tabs[2].view = View::Observe;
        shoot(&mut harness, "3b-observe-meter");
        {
            let app = harness.state_mut();
            app.current = 1;
            for cmd in ["help\r", "ls\r", "uptime\r", "frobnicate\r"] {
                app.tabs[1].tx(cmd.as_bytes()).unwrap();
            }
        }
        step_for(&mut harness, 0.5);
        shoot(&mut harness, "4-terminal-shell");
        harness.state_mut().tabs[1].view = View::Hex;
        shoot(&mut harness, "4b-hex-shell");
        {
            let app = harness.state_mut();
            app.current = 0;
            app.tabs[0].view = View::Observe;
            app.bottom = Bottom::Send;
            let now = app.now();
            send_now(&mut app.tabs[0], now).unwrap();
        }
        step_for(&mut harness, 0.4);
        shoot(&mut harness, "5-send-sensor");
        harness.state_mut().settings_dialog();
        shoot(&mut harness, "6-more-settings");
        harness.state_mut().more_open = false;
        let combo = |harness: &Harness<'_, App>, n: usize| {
            harness.get_all_by_role(egui::accesskit::Role::ComboBox).nth(n).unwrap().click();
        };
        combo(&harness, 0);
        shoot(&mut harness, "7-port-dropdown");
        harness.key_press(egui::Key::Escape);
        {
            let app = harness.state_mut();
            app.theme = "Nord Light".into();
            app.settings_open = true;
            app.settings_page = SettingsPage::Keys;
        }
        shoot(&mut harness, "8-settings-keys-nord-light");
        {
            let app = harness.state_mut();
            app.settings_open = false;
            app.theme = "Dracula".into();
            app.toggle_capture();
        }
        shoot(&mut harness, "9-capture-dialog-dracula");

        // A real capture, in a temp dir, with a macro sent during it.
        let cap = std::env::temp_dir().join(format!("sucklessSerial-cap-{}", std::process::id()));
        {
            let app = harness.state_mut();
            app.tabs[0].capture_dialog = None;
            app.tabs[0].capture = Some(Capture::start(cap.join("cap.log"), capture::Format::Frames, true).unwrap());
            app.run_macro(0); // "help\r"
        }
        step_for(&mut harness, 0.5);
        harness.state_mut().toggle_capture();
        let text = std::fs::read_to_string(cap.join("cap.log")).unwrap();
        assert!(text.contains(" TX ") && text.contains("help\\r"), "{text}");
        assert!(text.contains("cmds: help, id"), "the device's reply is captured: {text}");
        let _ = std::fs::remove_dir_all(cap);

        // Unplugging: the device goes away, the tab waits.
        drop(meter);
        wait_until(&mut harness, "the meter tab to wait", |a| a.tabs[2].state == PortState::Waiting);
        harness.state_mut().current = 2;
        shoot(&mut harness, "10-waiting-for-device");
    }

    /// In the Terminal, Ctrl+T goes to the device (0x14) instead of opening a
    /// tab; Ctrl+Shift+Esc leaves the Terminal, after which Ctrl+T opens a tab.
    #[test]
    fn terminal_is_raw_until_leave_key() {
        let got = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let dev = fake::start(fake::Kind::Sink(got.clone()));
        let mut harness = Harness::builder()
            .with_size([1200.0, 800.0])
            .with_accessibility_check(false)
            .build_eframe(|cc| App::new(cc.egui_ctx.clone(), None));
        harness.state_mut().open_tab(dev.path.clone(), Profile::default());
        harness.state_mut().tabs[0].view = View::Terminal;
        wait_until(&mut harness, "open", |a| a.tabs[0].state == PortState::Open);
        // What a real keyboard sends on Linux/Windows: Ctrl sets both ctrl and command.
        let ctrl = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
        let ctrl_shift = ctrl | egui::Modifiers::SHIFT;
        let id = egui::Id::unique(("term", harness.state().tabs[0].id));
        harness.ctx.memory_mut(|m| m.request_focus(id));
        harness.run_steps(2);
        assert!(harness.state().term_focused);

        harness.key_press_modifiers(ctrl, Key::T);
        wait_until(&mut harness, "0x14 at the device", |_| got.lock().unwrap().contains(&0x14));
        assert_eq!(harness.state().tabs.len(), 1, "Ctrl+T must not open a tab from the Terminal");

        harness.key_press_modifiers(ctrl_shift, Key::Escape);
        harness.run_steps(2);
        assert!(!harness.state().term_focused, "Ctrl+Shift+Esc leaves the Terminal");
        harness.key_press_modifiers(ctrl, Key::T);
        harness.run_steps(2);
        assert_eq!(harness.state().tabs.len(), 2, "outside the Terminal Ctrl+T opens a tab");
    }

    /// Pressing Ctrl, then R (as a real keyboard sends it) records "Ctrl+R", not "ControlLeft".
    #[test]
    fn records_modifier_combos() {
        let mut harness = Harness::builder()
            .with_size([1200.0, 800.0])
            .with_accessibility_check(false)
            .build_eframe(|cc| App::new(cc.egui_ctx.clone(), None));
        let ctrl = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
        harness.state_mut().recording = Some(Recording::Action(Action::Rts));
        harness.run_steps(2);
        harness.key_press_modifiers(ctrl, Key::ControlLeft);
        harness.run_steps(2);
        assert_eq!(harness.state().recording, Some(Recording::Action(Action::Rts)), "Ctrl alone keeps recording");
        harness.key_press_modifiers(ctrl, Key::R);
        harness.run_steps(2);
        assert_eq!(harness.state().recording, None);
        assert_eq!(keys::get(&harness.state().keys, Action::Rts), "Ctrl+R");

        harness.state_mut().recording = Some(Recording::Macro(0));
        harness.key_press_modifiers(ctrl | egui::Modifiers::SHIFT, Key::ShiftLeft);
        harness.key_press_modifiers(ctrl | egui::Modifiers::SHIFT, Key::F9);
        harness.run_steps(2);
        assert_eq!(harness.state().macros[0].key, "Ctrl+Shift+F9");
    }

    /// Settings survive a restart: tabs (by path), their port settings, theme, keys, macros.
    #[test]
    fn saves_and_restores() {
        let a = fake::start(fake::Kind::Sensor);
        let b = fake::start(fake::Kind::Shell);
        let dir = std::env::temp_dir().join(format!("sucklessSerial-cfg-{}", std::process::id()));
        let path = dir.join("config.yaml");
        let ctx = egui::Context::default();
        {
            let mut app = App::new(ctx.clone(), Some(path.clone()));
            assert!(app.tabs.is_empty(), "a first run opens nothing by itself");
            app.open_tab(a.path.clone(), Profile::default());
            app.open_tab(b.path.clone(), Profile::default());
            app.tabs[0].profile.baud = 19_200;
            app.tabs[0].profile.parity = Parity::Odd;
            app.tabs[0].view = View::Plot;
            app.tabs[0].send.text = "hello".into();
            app.tabs[1].dtr = false;
            app.theme = "Dracula".into();
            app.opacity = 0.8;
            app.keys.insert("quit".into(), "Ctrl+Shift+Q".into());
            app.macros.push(Macro { name: "boot".into(), key: "Alt+B".into(), text: r"boot\r".into() });
            app.current = 1;
            app.save_if_due(&ctx, true);
        }
        let app = App::new(ctx, Some(path.clone()));
        let paths: Vec<&str> = app.tabs.iter().map(|t| t.path.as_str()).collect();
        assert_eq!(paths, [a.path.as_str(), b.path.as_str()]);
        let t = &app.tabs[0];
        assert_eq!((t.profile.baud, t.profile.parity, t.view), (19_200, Parity::Odd, View::Plot));
        assert_eq!(t.send.text, "hello");
        assert!(!app.tabs[1].dtr);
        assert_eq!((app.theme.as_str(), app.opacity, app.current), ("Dracula", 0.8, 1));
        assert_eq!(keys::get(&app.keys, Action::Quit), "Ctrl+Shift+Q");
        assert_eq!(app.macros.last().unwrap().name, "boot");
        if std::env::var_os("SHOW_CONFIG").is_some() {
            eprintln!("{}", std::fs::read_to_string(&path).unwrap());
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod glyphs {
    /// Every non-ASCII character in the sources must be in egui's bundled fonts (else it shows as a box).
    #[test]
    fn all_glyphs_exist() {
        let ctx = egui::Context::default();
        let src: String = ["app.rs", "term.rs", "framer.rs", "port.rs", "config.rs", "keys.rs", "capture.rs", "theme.rs", "hexview.rs"]
            .iter()
            .map(|f| std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(f)).unwrap())
            .collect();
        let mut chars: Vec<char> = src.chars().filter(|c| !c.is_ascii()).collect();
        chars.sort();
        chars.dedup();
        let mut missing = Vec::new();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            for &c in &chars {
                for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                    let id = egui::FontId::new(14.0, family.clone());
                    if !ui.ctx().fonts_mut(|f| f.has_glyph(&id, c)) {
                        missing.push(format!("{c} U+{:04X} {family:?}", c as u32));
                    }
                }
            }
        });
        out.textures_delta.clear();
        // Only ever drawn in monospace (dots, the table preview, the terminal).
        missing.retain(|m| !(m.ends_with("Proportional") && "●→⟨⟩◐".contains(m.chars().next().unwrap())));
        assert!(missing.is_empty(), "missing:\n{}", missing.join("\n"));
    }
}
