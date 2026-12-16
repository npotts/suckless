//! Capturing a port's traffic to a file, from Start until Stop.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    /// The bytes as received (and sent, when included), nothing added.
    Raw,
    /// One line per frame: time, direction, then text (escaped) or hex.
    Frames,
}

impl Format {
    pub const ALL: [Format; 2] = [Format::Raw, Format::Frames];
    pub fn label(self) -> &'static str {
        match self {
            Format::Raw => "Raw bytes (.bin)",
            Format::Frames => "Timestamped frames (.log)",
        }
    }
    pub fn ext(self) -> &'static str {
        match self {
            Format::Raw => "bin",
            Format::Frames => "log",
        }
    }
}

pub struct Capture {
    pub path: PathBuf,
    pub format: Format,
    pub include_tx: bool,
    pub bytes: u64,
    pub frames: u64,
    out: BufWriter<File>,
}

impl Capture {
    pub fn start(path: PathBuf, format: Format, include_tx: bool) -> Result<Self, String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        }
        let file = File::create(&path).map_err(|e| format!("create {}: {e}", path.display()))?;
        Ok(Self { path, format, include_tx, bytes: 0, frames: 0, out: BufWriter::new(file) })
    }

    /// Unframed bytes, for Raw.
    pub fn bytes(&mut self, data: &[u8], tx: bool) -> Result<(), String> {
        if self.format != Format::Raw || (tx && !self.include_tx) {
            return Ok(());
        }
        self.bytes += data.len() as u64;
        self.out.write_all(data).map_err(|e| e.to_string())
    }

    /// One frame, for Frames.
    pub fn frame(&mut self, wall: &str, tx: bool, data: &[u8], text: Option<String>) -> Result<(), String> {
        if self.format != Format::Frames || (tx && !self.include_tx) {
            return Ok(());
        }
        let body = text.unwrap_or_else(|| data.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" "));
        let line = format!("{wall} {} {:>5} {body}\n", if tx { "TX" } else { "RX" }, data.len());
        self.bytes += line.len() as u64;
        self.frames += 1;
        self.out.write_all(line.as_bytes()).map_err(|e| e.to_string())
    }

    pub fn stop(mut self) -> Result<(PathBuf, u64), String> {
        self.out.flush().map_err(|e| e.to_string())?;
        Ok((self.path, self.bytes))
    }
}
