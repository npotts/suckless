//! Byte stream -> frames. Just enough of the plan's framers to try the UI.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum LineEnd {
    Lf,
    Cr,
    CrLf,
    Any,
}

impl LineEnd {
    pub const ALL: [LineEnd; 4] = [LineEnd::Lf, LineEnd::Cr, LineEnd::CrLf, LineEnd::Any];
    pub fn label(self) -> &'static str {
        match self {
            LineEnd::Lf => "LF",
            LineEnd::Cr => "CR",
            LineEnd::CrLf => "CRLF",
            LineEnd::Any => "CR or LF",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Kind {
    Line(LineEnd),
    IdleGap { ms: f64 },
    Fixed { len: usize },
    Raw,
}

impl Kind {
    pub fn label(self) -> String {
        match self {
            Kind::Line(e) => format!("Line ({})", e.label()),
            Kind::IdleGap { ms } => format!("Idle gap ({ms:.0} ms)"),
            Kind::Fixed { len } => format!("Fixed ({len} B)"),
            Kind::Raw => "Raw reads".into(),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Flags {
    pub partial: bool,
    pub truncated: bool,
}

pub struct Framer {
    pub kind: Kind,
    pub max_len: usize,
    pub flush_ms: f64,
    buf: Vec<u8>,
    started: f64,
    last: f64,
}

pub type Out = (f64, Vec<u8>, Flags);

impl Framer {
    pub fn new(kind: Kind) -> Self {
        Self { kind, max_len: 4096, flush_ms: 1000.0, buf: Vec::new(), started: 0.0, last: 0.0 }
    }

    fn take(&mut self, flags: Flags, out: &mut Vec<Out>) {
        if !self.buf.is_empty() {
            out.push((self.started, std::mem::take(&mut self.buf), flags));
        }
    }

    pub fn push(&mut self, bytes: &[u8], now: f64) -> Vec<Out> {
        let mut out = Vec::new();
        if bytes.is_empty() {
            return out;
        }
        if let Kind::IdleGap { ms } = self.kind
            && !self.buf.is_empty()
            && (now - self.last) * 1000.0 >= ms
        {
            self.take(Flags::default(), &mut out);
        }
        if let Kind::Raw = self.kind {
            out.push((now, bytes.to_vec(), Flags::default()));
            return out;
        }
        for &b in bytes {
            if self.buf.is_empty() {
                self.started = now;
            }
            match self.kind {
                Kind::Line(end) => {
                    let is_end = match end {
                        LineEnd::Lf => b == b'\n',
                        LineEnd::Cr => b == b'\r',
                        LineEnd::CrLf => b == b'\n' && self.buf.last() == Some(&b'\r'),
                        LineEnd::Any => b == b'\r' || b == b'\n',
                    };
                    if is_end {
                        if end == LineEnd::CrLf {
                            self.buf.pop();
                        }
                        self.take(Flags::default(), &mut out);
                        continue;
                    }
                    self.buf.push(b);
                }
                Kind::Fixed { len } => {
                    self.buf.push(b);
                    if self.buf.len() >= len {
                        self.take(Flags::default(), &mut out);
                    }
                }
                Kind::IdleGap { .. } => self.buf.push(b),
                Kind::Raw => unreachable!(),
            }
            if self.buf.len() >= self.max_len {
                self.take(Flags { truncated: true, ..Default::default() }, &mut out);
            }
        }
        self.last = now;
        out
    }

    /// Time-based endings: the idle gap, and flushing a partial frame.
    pub fn tick(&mut self, now: f64) -> Vec<Out> {
        let mut out = Vec::new();
        if self.buf.is_empty() {
            return out;
        }
        let idle_ms = (now - self.last) * 1000.0;
        match self.kind {
            Kind::IdleGap { ms } if idle_ms >= ms => self.take(Flags::default(), &mut out),
            _ if idle_ms >= self.flush_ms => self.take(Flags { partial: true, ..Default::default() }, &mut out),
            _ => {}
        }
        out
    }
}
