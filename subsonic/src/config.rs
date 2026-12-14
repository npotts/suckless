//! YAML configuration: servers (each with internal/external addresses), the
//! cache database path, volume and theme. Written atomically with mode 0600.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::theme::ThemeConfig;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Server to connect to at startup.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub default_server: String,
    /// Playback volume, 0.0 – 1.0.
    pub volume: f32,
    /// SQLite database holding the queue, playback state and cached music.
    pub cache: String,
    pub servers: Vec<ServerConfig>,
    pub theme: ThemeConfig,
    /// Minimize to a system tray icon (on Wayland the window runs via XWayland
    /// so it can be hidden). Takes effect on restart.
    #[serde(skip_serializing_if = "is_true")]
    pub tray: bool,
    /// Use the OS title bar instead of our own (window buttons and drag area in the top bar).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub system_titlebar: bool,
    /// Shortcut overrides by command id (see `keys.rs`); only differences from the defaults.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub keys: std::collections::BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_server: String::new(),
            volume: 0.8,
            cache: default_cache_path(),
            servers: Vec::new(),
            theme: ThemeConfig::default(),
            keys: Default::default(),
            tray: true,
            system_titlebar: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Prefer {
    /// Internal, then external, then offline.
    #[default]
    Auto,
    Internal,
    External,
    Offline,
}

impl Prefer {
    pub const ALL: [Prefer; 4] = [Prefer::Auto, Prefer::Internal, Prefer::External, Prefer::Offline];

    pub fn label(self) -> &'static str {
        match self {
            Prefer::Auto => "auto",
            Prefer::Internal => "internal",
            Prefer::External => "external",
            Prefer::Offline => "offline",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Prefer::Auto => "🔄",
            Prefer::Internal => "🏠",
            Prefer::External => "🌐",
            Prefer::Offline => "💾",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub internal_url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub external_url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub username: String,
    /// Plain-text password (the file is 0600).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub password: String,
    /// Shell command whose first line of output is the password.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub password_cmd: String,
    /// OpenSubsonic API key; used instead of username/password when set.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_key: String,
    #[serde(skip_serializing_if = "is_default")]
    pub prefer: Prefer,
    /// Ask the server to transcode down to this bitrate (kbps); 0 = no limit.
    #[serde(skip_serializing_if = "is_default")]
    pub max_bitrate: u32,
    /// Ask the server to transcode to this format (e.g. `mp3`); empty or `raw` = original.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub format: String,
    /// Accept self-signed / invalid TLS certificates.
    #[serde(skip_serializing_if = "is_default")]
    pub insecure: bool,
}

fn is_true(v: &bool) -> bool {
    *v
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

impl ServerConfig {
    pub fn named(name: impl Into<String>) -> Self {
        Self { name: name.into(), ..Default::default() }
    }

    pub fn resolve_password(&self) -> Result<String> {
        if !self.password_cmd.trim().is_empty() {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(&self.password_cmd)
                .output()
                .context("running password_cmd")?;
            if !out.status.success() {
                bail!("password_cmd exited with {}", out.status);
            }
            let s = String::from_utf8_lossy(&out.stdout);
            return Ok(s.lines().next().unwrap_or("").to_string());
        }
        Ok(self.password.clone())
    }

    /// True when the server is asked to transcode (so cached bytes differ from the original).
    pub fn transcodes(&self) -> bool {
        self.max_bitrate > 0 || !matches!(self.format.trim(), "" | "raw")
    }
}

pub fn default_path() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("subsonicsuckless").join("config.yaml")
}

fn default_cache_path() -> String {
    "~/.local/share/subsonicsuckless/cache.db".to_string()
}

/// Expand a leading `~/` to the home directory.
pub fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => PathBuf::from(path),
    }
}

impl Config {
    /// Load the config; a missing or empty file yields the defaults.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(s) if s.trim().is_empty() => Ok(Self::default()),
            Ok(s) => serde_yaml_ng::from_str(&s).with_context(|| format!("parsing {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Write atomically (temp file + rename) with owner-only permissions.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let yaml = serde_yaml_ng::to_string(self)?;
        let tmp = path.with_extension("yaml.tmp");
        {
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
            f.write_all(yaml.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn server(&self, name: &str) -> Option<&ServerConfig> {
        self.servers.iter().find(|s| s.name == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_minimal_yaml() {
        let yaml = "default_server: home\nservers:\n  - name: home\n    internal_url: http://10.0.0.2:4747\n    external_url: https://music.example.com\n    username: me\n    password_cmd: echo secret\n    prefer: offline\ntheme:\n  preset: dracula\n";
        let cfg: Config = serde_yaml_ng::from_str(yaml).unwrap();
        assert_eq!(cfg.volume, 0.8);
        let s = &cfg.servers[0];
        assert_eq!(s.prefer, Prefer::Offline);
        assert_eq!(s.resolve_password().unwrap(), "secret");
        assert_eq!(cfg.theme.preset, "dracula");
        let out = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(!out.contains("api_key"), "empty fields are omitted: {out}");
        let back: Config = serde_yaml_ng::from_str(&out).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn save_and_load() {
        let dir = std::env::temp_dir().join(format!("sss-cfg-{}", std::process::id()));
        let path = dir.join("config.yaml");
        let mut cfg = Config::default();
        cfg.servers.push(ServerConfig::named("a"));
        cfg.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), cfg);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_dir_all(dir).ok();
    }
}
