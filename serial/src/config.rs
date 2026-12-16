//! Everything the app remembers between runs, in one YAML file:
//! `~/.config/sucklessSerial/config.yaml` (per XDG; the platform's config
//! folder elsewhere). Saved half a second after a change, and on quit.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::app::{Bottom, ParserConfig, Profile, SendFormat, View};
use crate::capture;
use crate::keys;
use crate::theme::{self, ColorTheme};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub tabs: Vec<TabConfig>,
    pub current: usize,
    pub ui: Ui,
    pub capture: CaptureDefaults,
    /// Action id -> shortcut ("Ctrl+Shift+W", "F12", "" for none).
    pub keys: BTreeMap<String, String>,
    pub macros: Vec<Macro>,
    pub themes: Vec<ColorTheme>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            current: 0,
            ui: Ui::default(),
            capture: CaptureDefaults::default(),
            keys: keys::defaults(),
            macros: default_macros(),
            themes: theme::defaults(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ui {
    pub theme: String,
    pub opacity: f32,
    pub show_bottom: bool,
    pub bottom: Bottom,
}

impl Default for Ui {
    fn default() -> Self {
        Self { theme: "Nord Dark".into(), opacity: 1.0, show_bottom: true, bottom: Bottom::Log }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureDefaults {
    /// Where new captures go; `~` is the home directory.
    pub dir: String,
    pub format: capture::Format,
    pub include_tx: bool,
}

impl Default for CaptureDefaults {
    fn default() -> Self {
        Self { dir: "~/serial-captures".into(), format: capture::Format::Frames, include_tx: true }
    }
}

/// One port tab: the port (by path), its settings, and what it was showing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabConfig {
    pub port: String,
    /// The device's USB serial number, to find it again under another path.
    pub serial_number: Option<String>,
    pub settings: Profile,
    pub view: View,
    pub filter: String,
    pub monitor_filter: String,
    pub parsers: Vec<ParserConfig>,
    /// Plot window in seconds; 0 for everything.
    pub plot_window: f64,
    pub send_format: SendFormat,
    pub send_text: String,
    pub history: Vec<String>,
    pub dtr: bool,
    pub rts: bool,
    /// Hex view: bytes per row, a new row after this much silence (0: never), and TX shown.
    pub hex_width: usize,
    pub hex_gap_ms: f64,
    pub hex_show_tx: bool,
}

impl Default for TabConfig {
    fn default() -> Self {
        Self {
            port: String::new(),
            serial_number: None,
            settings: Profile::default(),
            view: View::Observe,
            filter: String::new(),
            monitor_filter: String::new(),
            parsers: Vec::new(),
            plot_window: 300.0,
            send_format: SendFormat::Text,
            send_text: String::new(),
            history: Vec::new(),
            dtr: true,
            rts: true,
            hex_width: 16,
            hex_gap_ms: 50.0,
            hex_show_tx: true,
        }
    }
}

/// A key that sends a sequence of bytes to the current tab's port.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Macro {
    pub name: String,
    /// Shortcut, like "F5" or "Alt+1"; "" for none (button only).
    pub key: String,
    /// Escaped text: \r \n \t \e \0 \xHH \\, and \w(ms) to wait between parts.
    pub text: String,
}

impl Default for Macro {
    fn default() -> Self {
        Self { name: "New macro".into(), key: String::new(), text: String::new() }
    }
}

fn default_macros() -> Vec<Macro> {
    let m = |name: &str, key: &str, text: &str| Macro { name: name.into(), key: key.into(), text: text.into() };
    vec![
        m("help", "F5", r"help\r"),
        m("AT probe", "F6", r"AT\r\w(300)ATI\r"),
        m("Ctrl+C ×2", "F7", r"\x03\w(100)\x03"),
        m("Modbus read", "F8", r"\x01\x03\x00\x00\x00\x04\x44\x09"),
    ]
}

/// A macro's text as timed parts: wait this long, then send these bytes.
pub fn macro_steps(text: &str) -> Result<Vec<(f64, Vec<u8>)>, String> {
    let mut steps = vec![(0.0, Vec::new())];
    let mut rest = text;
    while let Some(i) = rest.find(r"\w(") {
        let (before, after) = rest.split_at(i);
        steps.last_mut().unwrap().1.extend(crate::app::parse_escaped(before)?);
        let close = after.find(')').ok_or("\\w( needs a closing )")?;
        let ms: f64 = after[3..close].trim().parse().map_err(|_| format!("bad wait '{}'", &after[3..close]))?;
        steps.push((ms / 1000.0, Vec::new()));
        rest = &after[close + 1..];
    }
    steps.last_mut().unwrap().1.extend(crate::app::parse_escaped(rest)?);
    Ok(steps)
}

pub fn default_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("sucklessSerial").join("config.yaml"))
}

/// The config at `path`, or defaults (with a note) when it's missing or unreadable.
pub fn load(path: &Path) -> (Config, Option<String>) {
    match fs::read_to_string(path) {
        Ok(text) => match serde_saphyr::from_str::<Config>(&text) {
            Ok(mut c) => {
                for (id, key) in keys::defaults() {
                    c.keys.entry(id).or_insert(key);
                }
                (c, Some(format!("loaded {}", path.display())))
            }
            Err(e) => (Config::default(), Some(format!("{} is not valid ({e}); using defaults and not saving over it", path.display()))),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Config::default(), None),
        Err(e) => (Config::default(), Some(format!("cannot read {}: {e}", path.display()))),
    }
}

pub fn save(config: &Config, path: &Path) -> Result<(), String> {
    let yaml = serde_saphyr::to_string(config).map_err(|e| format!("serialize config: {e}"))?;
    let dir = path.parent().ok_or("config path has no parent directory")?;
    fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let tmp = path.with_extension("yaml.tmp");
    let write = || -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(b"# sucklessSerial settings. Rewritten by the app; edit it while the app is closed.\n")?;
        f.write_all(yaml.as_bytes())?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    };
    write().map_err(|e| format!("save {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let mut c = Config::default();
        c.tabs.push(TabConfig { port: "/dev/ttyUSB0".into(), send_text: "id".into(), ..Default::default() });
        let yaml = serde_saphyr::to_string(&c).unwrap();
        let back: Config = serde_saphyr::from_str(&yaml).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn macro_steps_wait() {
        let s = macro_steps(r"AT\r\w(300)ATI\r").unwrap();
        assert_eq!(s, vec![(0.0, b"AT\r".to_vec()), (0.3, b"ATI\r".to_vec())]);
        assert!(macro_steps(r"\w(abc)").is_err());
        for m in default_macros() {
            macro_steps(&m.text).unwrap();
            keys::parse(&m.key).unwrap();
        }
    }
}
