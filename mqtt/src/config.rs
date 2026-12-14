//! Persistent configuration: one YAML file in the platform config directory
//! (`$XDG_CONFIG_HOME/mqttsuckless/config.yaml` on Linux). Every section
//! defaults when missing so older files keep loading as sections are added.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::log::Level;
use crate::mqtt::Settings;

const APP_DIR: &str = "mqttsuckless";
const FILE_NAME: &str = "config.yaml";
const HEADER: &str = "# mqttsuckless configuration. Edit while the app is closed; it rewrites this file.\n";
/// Written to the config path on first run: the defaults, with comments.
const PACKAGED: &str = include_str!("../assets/default-config.yaml");

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub connections: Vec<Profile>,
    /// Name of the connection selected when the app last ran.
    pub last_connection: Option<String>,
    pub ui: UiConfig,
    /// How the payload viewer lays out each format.
    pub decoders: Decoders,
    /// Keyboard shortcuts.
    pub keys: crate::keys::Keys,
    /// Named regexes and JSON paths for pulling numbers out of payloads (Plot tab).
    #[serde(default = "default_parsers")]
    pub parsers: Vec<Parser>,
    /// Colour themes to pick from (`ui.theme`).
    #[serde(default = "default_themes")]
    pub themes: Vec<ColorTheme>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Parser {
    pub name: String,
    /// A regex, or a JSON path when it starts with `$` (the key keeps its old name).
    pub regex: String,
}

fn parser(name: &str, regex: &str) -> Parser {
    Parser { name: name.into(), regex: regex.into() }
}

pub fn default_parsers() -> Vec<Parser> {
    vec![
        parser("First number", r"(-?\d+(?:\.\d+)?(?:[eE][-+]?\d+)?)"),
        parser("JSON \"value\"", r#""value"\s*:\s*(-?[\d.eE+-]+)"#),
        parser("JSON \"temp\" / \"temperature\"", r#""temp(?:erature)?"\s*:\s*(-?[\d.eE+-]+)"#),
        parser("JSON path $.value", "$.value"),
        parser("JSON path $.temperature", "$.temperature"),
        parser("JSON path $.ENERGY.Power (Tasmota)", "$.ENERGY.Power"),
        parser("JSON path first in a list", "$.readings[0].value"),
        parser("JSON path last in a list", "$.readings[-1].value"),
        parser("JSON path true/false as 1/0", "$.occupancy"),
        parser("key=value (after =)", r"=\s*(-?\d+(?:\.\d+)?)"),
        parser("Percentage", r"(-?\d+(?:\.\d+)?)\s*%"),
        parser("XML <value>", r"<value>\s*(-?[\d.eE+-]+)\s*</value>"),
    ]
}

impl Default for Config {
    fn default() -> Self {
        Self {
            connections: vec![Profile::new("localhost")],
            last_connection: None,
            ui: UiConfig::default(),
            decoders: Decoders::default(),
            keys: crate::keys::Keys::default(),
            parsers: default_parsers(),
            themes: default_themes(),
        }
    }
}

/// Layout of the payload viewer's JSON, XML, Hex and Base64 views (and the
/// Send pane's Pretty button).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Decoders {
    /// Spaces per indent level in pretty JSON.
    pub json_indent: usize,
    /// Spaces per indent level in pretty XML.
    pub xml_indent: usize,
    /// Bytes per hex dump line.
    pub hex_bytes_per_line: usize,
    /// Characters per Base64 line, a multiple of 4; 0: no line breaks.
    pub base64_line_chars: usize,
}

impl Decoders {
    pub const MAX_INDENT: usize = 8;
    pub const MAX_HEX_BYTES: usize = 64;
    pub const MAX_BASE64_CHARS: usize = 1024;

    pub fn json_indent(&self) -> usize {
        self.json_indent.min(Self::MAX_INDENT)
    }

    pub fn xml_indent(&self) -> usize {
        self.xml_indent.min(Self::MAX_INDENT)
    }

    pub fn hex_bytes_per_line(&self) -> usize {
        self.hex_bytes_per_line.clamp(1, Self::MAX_HEX_BYTES)
    }

    /// Payload bytes per Base64 line (each 3 bytes are 4 characters), or
    /// `None` for no line breaks. Hand-edited odd widths round down to a
    /// multiple of 4, so each line encodes on its own.
    pub fn base64_bytes_per_line(&self) -> Option<usize> {
        match self.base64_line_chars.min(Self::MAX_BASE64_CHARS) {
            0 => None,
            chars => Some((chars / 4).max(1) * 3),
        }
    }
}

impl Default for Decoders {
    fn default() -> Self {
        Self { json_indent: 2, xml_indent: 2, hex_bytes_per_line: 16, base64_line_chars: 76 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub show_log: bool,
    pub tab: Tab,
    /// Text Stream columns.
    pub stream_time: bool,
    pub stream_topic: bool,
    /// Which tab of the bottom pane (shown with `show_log`).
    pub bottom: BottomTab,
    /// The floating MQTT 5 properties pane (MQTT 5 connections only).
    pub show_props: bool,
    /// Name of the colour theme: "System", "Dark", "Light", or one of `themes`.
    pub theme: String,
    /// Window opacity, 0.3 to 1 (needs a compositor to show through).
    pub opacity: f32,
    /// Icons on buttons, tabs and menus.
    pub icons: bool,
    /// Draw our own title bar (with the menu items in it) instead of the system's.
    pub custom_title_bar: bool,
}

/// A colour theme. Colours are "#rrggbb"; anything not set here comes
/// from egui's own dark or light look.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColorTheme {
    pub name: String,
    pub dark: bool,
    /// Panels and windows.
    pub background: String,
    /// Text fields, plots, the tab strip.
    pub field: String,
    pub button: String,
    pub hover: String,
    pub text: String,
    /// Selection and links.
    pub accent: String,
    /// Text on the accent colour.
    pub on_accent: String,
    pub border: String,
}

#[allow(clippy::too_many_arguments)]
fn theme(name: &str, dark: bool, background: &str, field: &str, button: &str, hover: &str, text: &str, accent: &str, on_accent: &str, border: &str) -> ColorTheme {
    let s = |v: &str| v.to_string();
    ColorTheme {
        name: s(name),
        dark,
        background: s(background),
        field: s(field),
        button: s(button),
        hover: s(hover),
        text: s(text),
        accent: s(accent),
        on_accent: s(on_accent),
        border: s(border),
    }
}

pub fn default_themes() -> Vec<ColorTheme> {
    vec![
        theme("Nord", true, "#2e3440", "#242933", "#3b4252", "#434c5e", "#d8dee9", "#88c0d0", "#2e3440", "#4c566a"),
        theme("Dracula", true, "#282a36", "#21222c", "#44475a", "#6272a4", "#f8f8f2", "#bd93f9", "#282a36", "#44475a"),
        theme("Solarized", true, "#002b36", "#001e26", "#073642", "#0d4654", "#93a1a1", "#268bd2", "#fdf6e3", "#2a525e"),
        theme("Classic", false, "#d4d0c8", "#ffffff", "#d4d0c8", "#e4e0d8", "#000000", "#0a246a", "#ffffff", "#808080"),
    ]
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BottomTab {
    #[default]
    Log,
    Send,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            show_log: true,
            tab: Tab::Monitor,
            stream_time: true,
            stream_topic: true,
            bottom: BottomTab::Log,
            show_props: false,
            theme: "System".into(),
            opacity: 1.0,
            icons: true,
            custom_title_bar: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tab {
    /// "Observe": subscriptions, message table and the selected message.
    #[default]
    Monitor,
    /// "Monitor Topic": the newest message for one chosen subscription, full size.
    #[serde(alias = "latest")]
    Watch,
    /// A scrolling log of the text messages on one chosen subscription.
    Stream,
    /// Numbers from one chosen subscription, plotted over time.
    Plot,
}

/// A named connection: broker settings plus the subscriptions that go with it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub name: String,
    /// Selected when the app starts. At most one connection has this set.
    pub default: bool,
    /// Connect at start; only applies to the default connection.
    pub auto_connect: bool,
    #[serde(flatten)]
    pub broker: Settings,
    pub subscriptions: Vec<Subscription>,
    /// Topic filter of the subscription shown on the Watch tab. Subscribed
    /// on its own, whether or not that subscription is ticked for Monitor.
    pub watch: Option<String>,
    /// Topic filter of the Text Stream tab's subscription; independent too.
    pub stream: Option<String>,
    /// The Send pane's last settings for this connection.
    pub publish: PublishSettings,
    /// Topic filter of the Plot tab's subscription; independent too.
    pub plot: Option<String>,
    pub plot_options: PlotOptions,
    /// The Observe table's filter query (see `filter`); empty shows everything.
    pub table_filter: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlotOptions {
    /// Pulls the value out of a payload: a JSON path when it starts with `$`,
    /// else a regex (its first capture group, or the whole match). Empty: the
    /// payload itself must be a number.
    pub regex: String,
    pub window: PlotWindow,
}

/// How much time the Plot tab's X axis spans, ending now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlotWindow {
    #[serde(rename = "1m")]
    Min1,
    #[serde(rename = "5m")]
    Min5,
    #[default]
    #[serde(rename = "10m")]
    Min10,
    #[serde(rename = "1h")]
    Hour1,
    #[serde(rename = "6h")]
    Hour6,
    #[serde(rename = "24h")]
    Hour24,
    #[serde(rename = "forever")]
    Forever,
}

impl PlotWindow {
    pub const ALL: [PlotWindow; 7] = [
        PlotWindow::Min1,
        PlotWindow::Min5,
        PlotWindow::Min10,
        PlotWindow::Hour1,
        PlotWindow::Hour6,
        PlotWindow::Hour24,
        PlotWindow::Forever,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PlotWindow::Min1 => "1m",
            PlotWindow::Min5 => "5m",
            PlotWindow::Min10 => "10m",
            PlotWindow::Hour1 => "1h",
            PlotWindow::Hour6 => "6h",
            PlotWindow::Hour24 => "24h",
            PlotWindow::Forever => "forever",
        }
    }

    pub fn seconds(self) -> Option<f64> {
        match self {
            PlotWindow::Min1 => Some(60.0),
            PlotWindow::Min5 => Some(300.0),
            PlotWindow::Min10 => Some(600.0),
            PlotWindow::Hour1 => Some(3600.0),
            PlotWindow::Hour6 => Some(6.0 * 3600.0),
            PlotWindow::Hour24 => Some(24.0 * 3600.0),
            PlotWindow::Forever => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PublishSettings {
    pub topic: String,
    pub qos: u8,
    pub retain: bool,
    pub format: PayloadFormat,
    /// The Text/JSON/XML body (a file payload is not saved).
    pub text: String,
    /// Where replies are expected; empty for none.
    pub response_topic: String,
    /// How long to collect replies after sending.
    pub timeout_secs: f32,
    /// Send repeatedly, every `interval_secs`, for `duration_secs` (0: until stopped).
    pub repeat: bool,
    pub interval_secs: f32,
    pub duration_secs: f32,
}

impl Default for PublishSettings {
    fn default() -> Self {
        Self {
            topic: String::new(),
            qos: 0,
            retain: false,
            format: PayloadFormat::Text,
            text: String::new(),
            response_topic: String::new(),
            timeout_secs: 5.0,
            repeat: false,
            interval_secs: 1.0,
            duration_secs: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PayloadFormat {
    #[default]
    Text,
    Json,
    Xml,
    File,
}

impl Default for Profile {
    fn default() -> Self {
        Self::new("")
    }
}

impl Profile {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            default: false,
            auto_connect: false,
            broker: Settings::default(),
            subscriptions: vec![Subscription { topic: "#".into(), qos: 0, enabled: true }],
            watch: None,
            stream: None,
            publish: PublishSettings::default(),
            plot: None,
            plot_options: PlotOptions::default(),
            table_filter: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Subscription {
    pub topic: String,
    pub qos: u8,
    pub enabled: bool,
}

impl Default for Subscription {
    fn default() -> Self {
        Self { topic: String::new(), qos: 0, enabled: true }
    }
}

impl Config {
    /// Index of the connection marked default (the first, should several be).
    pub fn default_index(&self) -> Option<usize> {
        self.connections.iter().position(|p| p.default)
    }
}

pub fn default_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join(APP_DIR).join(FILE_NAME))
}

pub struct Loaded {
    pub config: Config,
    /// Where to save; `None` disables saving (no config dir, or the file
    /// exists but could not be read, so we must not overwrite it).
    pub path: Option<PathBuf>,
    pub messages: Vec<(Level, String)>,
}

pub fn load(path: Option<PathBuf>) -> Loaded {
    let mut messages = Vec::new();
    let Some(path) = path else {
        messages.push((Level::Warn, "no config directory on this system; settings will not be saved".into()));
        return Loaded { config: Config::default(), path: None, messages };
    };
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // First run: install the packaged config, then use it.
            let install = path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::write(&path, PACKAGED));
            match install {
                Ok(()) => messages.push((Level::Info, format!("created {} from the packaged defaults", path.display()))),
                Err(e) => messages.push((Level::Warn, format!("cannot create {}: {e}; using defaults", path.display()))),
            }
            let config = serde_saphyr::from_str(PACKAGED).unwrap_or_default();
            return Loaded { config, path: Some(path), messages };
        }
        Err(e) => {
            messages.push((
                Level::Error,
                format!("cannot read {}: {e}; settings will not be saved this session", path.display()),
            ));
            return Loaded { config: Config::default(), path: None, messages };
        }
    };
    match serde_saphyr::from_str::<Config>(&text) {
        Ok(mut config) => {
            if config.connections.is_empty() {
                config.connections.push(Profile::new("localhost"));
            }
            messages.push((Level::Info, format!("loaded {}", path.display())));
            Loaded { config, path: Some(path), messages }
        }
        Err(e) => {
            // Keep the broken file around instead of silently overwriting it.
            let backup = path.with_extension(format!("yaml.bad-{}", chrono::Local::now().format("%Y%m%d-%H%M%S")));
            let note = match fs::rename(&path, &backup) {
                Ok(()) => format!("moved it to {}", backup.display()),
                Err(re) => format!("could not back it up ({re})"),
            };
            messages.push((Level::Error, format!("{} is invalid: {e}; {note}; starting with defaults", path.display())));
            Loaded { config: Config::default(), path: Some(path), messages }
        }
    }
}

/// Write via a temp file + rename so a crash never leaves half a config.
pub fn save(config: &Config, path: &Path) -> Result<(), String> {
    let yaml = serde_saphyr::to_string(config).map_err(|e| format!("serialize config: {e}"))?;
    let dir = path.parent().ok_or("config path has no parent directory")?;
    fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let tmp = path.with_extension("yaml.tmp");
    let write = || -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        // The file holds broker passwords.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(HEADER.as_bytes())?;
        f.write_all(yaml.as_bytes())?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    };
    write().map_err(|e| format!("save {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mqtt::{Protocol, Transport};

    #[test]
    fn roundtrip_through_disk() {
        let dir = std::env::temp_dir().join(format!("mqttsuckless-test-{}", std::process::id()));
        let path = dir.join("config.yaml");
        let mut config = Config::default();
        let mut p = Profile::new("Prod: broker #1");
        p.broker.host = "mqtt.example.com".into();
        p.broker.transport = Transport::Wss;
        p.broker.protocol = Protocol::V5;
        p.broker.password = "p@ss: 'quoted' \"x\"".into();
        p.subscriptions.push(Subscription { topic: "a/+/c".into(), qos: 2, enabled: false });
        p.default = true;
        p.auto_connect = true;
        config.connections.push(p);
        config.last_connection = Some("Prod: broker #1".into());

        save(&config, &path).unwrap();
        let loaded = load(Some(path.clone()));
        assert_eq!(loaded.config, config);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("transport: wss"), "{text}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn packaged_config_matches_the_defaults() {
        let packaged: Config = serde_saphyr::from_str(PACKAGED).expect("packaged config parses");
        assert_eq!(packaged, Config::default(), "assets/default-config.yaml is out of step with Config::default()");
    }

    #[test]
    fn first_run_installs_the_packaged_config() {
        let dir = std::env::temp_dir().join(format!("mqttsuckless-first-{}", std::process::id()));
        let path = dir.join("sub").join("config.yaml");
        let loaded = load(Some(path.clone()));
        assert_eq!(fs::read_to_string(&path).unwrap(), PACKAGED);
        assert_eq!(loaded.config, Config::default());
        assert!(loaded.messages.iter().any(|(_, m)| m.starts_with("created ")));
        // Second run reads it like any other config.
        assert!(load(Some(path)).messages.iter().any(|(_, m)| m.starts_with("loaded ")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_fields_default() {
        let config: Config = serde_saphyr::from_str("connections:\n  - name: x\n    host: h\n").unwrap();
        let p = &config.connections[0];
        assert_eq!(p.broker.host, "h");
        assert_eq!(p.broker.port, 1883);
        assert!(config.ui.show_log);
    }

    #[test]
    fn old_ui_keys_are_ignored() {
        let config: Config = serde_saphyr::from_str("ui:\n  show_log: false\n  show_latest: true\n").unwrap();
        assert!(!config.ui.show_log);
        assert_eq!(config.ui.tab, Tab::Monitor);
        let config: Config = serde_saphyr::from_str("ui:\n  tab: latest\n").unwrap();
        assert_eq!(config.ui.tab, Tab::Watch);
    }

    #[test]
    fn broken_file_is_backed_up() {
        let dir = std::env::temp_dir().join(format!("mqttsuckless-bad-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.yaml");
        fs::write(&path, "connections: [ {name: x, port: notanumber} ]").unwrap();
        let loaded = load(Some(path.clone()));
        assert!(loaded.messages.iter().any(|(l, _)| *l == Level::Error));
        assert!(!path.exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }
}
