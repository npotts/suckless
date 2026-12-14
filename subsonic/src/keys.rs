//! Configurable keyboard shortcuts.
//!
//! config.yaml lists only the shortcuts that differ from the defaults:
//!
//! ```yaml
//! keys:
//!   repeat: shift+r
//!   replace: r
//!   remove: delete, x     # several keys for one command
//! ```
//!
//! A binding is `[ctrl+][alt+][shift+]key`; key names are letters, digits,
//! `space`, `enter`, `esc`, `tab`, `delete`, `backspace`, `up`/`down`/`left`/`right`,
//! `home`, `end`, `pageup`, `pagedown`, `f1`–`f12`, or punctuation such as `/`.
//! An empty binding disables the command.

use std::collections::BTreeMap;

use eframe::egui::{InputState, Key, Modifiers};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmd {
    PlayPause,
    Next,
    Prev,
    SeekForward,
    SeekBack,
    Shuffle,
    Repeat,
    Add,
    Replace,
    Cache,
    Uncache,
    Remove,
    SelectDown,
    SelectUp,
    ExtendDown,
    ExtendUp,
    Deselect,
    Files,
    Search,
    Log,
}

/// (command, config id, description, default binding)
pub const CMDS: [(Cmd, &str, &str, &str); 20] = [
    (Cmd::PlayPause, "play_pause", "play / pause", "space"),
    (Cmd::Next, "next", "next track", "n"),
    (Cmd::Prev, "prev", "previous track", "p"),
    (Cmd::SeekForward, "seek_forward", "seek forward 10 s", "right"),
    (Cmd::SeekBack, "seek_back", "seek back 10 s", "left"),
    (Cmd::Shuffle, "shuffle", "toggle shuffle", "s"),
    (Cmd::Repeat, "repeat", "cycle repeat: off, queue, song", "r"),
    (Cmd::Add, "add", "add selection to the queue", "a"),
    (Cmd::Replace, "replace", "replace the queue with the selection and play", "shift+r"),
    (Cmd::Cache, "cache", "cache selection for offline", "c"),
    (Cmd::Uncache, "uncache", "remove selection from the cache", "shift+c"),
    (Cmd::Remove, "remove", "remove selected queue rows", "delete, x"),
    (Cmd::SelectDown, "select_down", "queue: move selection down", "down"),
    (Cmd::SelectUp, "select_up", "queue: move selection up", "up"),
    (Cmd::ExtendDown, "extend_down", "queue: extend selection down", "shift+down"),
    (Cmd::ExtendUp, "extend_up", "queue: extend selection up", "shift+up"),
    (Cmd::Deselect, "deselect", "queue: clear selection (closes song info)", "esc"),
    (Cmd::Files, "files", "show the files tab", "f"),
    (Cmd::Search, "search", "focus search", "/"),
    (Cmd::Log, "log", "show / hide the log", "l"),
];

pub fn default_binding(cmd: Cmd) -> &'static str {
    CMDS.iter().find(|c| c.0 == cmd).map(|c| c.3).unwrap_or("")
}

pub fn id(cmd: Cmd) -> &'static str {
    CMDS.iter().find(|c| c.0 == cmd).map(|c| c.1).unwrap_or("")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Binding {
    pub key: Key,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Binding {
    /// Punctuation often needs shift on some layouts (`/`, `?`, `:`), so an
    /// unshifted punctuation binding also fires with shift held.
    fn shift_matters(&self) -> bool {
        !matches!(
            self.key,
            Key::Slash
                | Key::Backslash
                | Key::Questionmark
                | Key::Exclamationmark
                | Key::Colon
                | Key::Semicolon
                | Key::Comma
                | Key::Period
                | Key::Minus
                | Key::Plus
                | Key::Equals
                | Key::Pipe
                | Key::Quote
                | Key::Backtick
                | Key::OpenBracket
                | Key::CloseBracket
                | Key::OpenCurlyBracket
                | Key::CloseCurlyBracket
        )
    }

    fn matches(&self, m: Modifiers) -> bool {
        m.command == self.ctrl && m.alt == self.alt && (m.shift == self.shift || (!self.shift_matters() && !self.shift))
    }
}

fn parse_key(name: &str) -> Option<Key> {
    let n = name.trim();
    let alias = match n.to_ascii_lowercase().as_str() {
        "esc" | "escape" => Some(Key::Escape),
        "del" | "delete" => Some(Key::Delete),
        "up" => Some(Key::ArrowUp),
        "down" => Some(Key::ArrowDown),
        "left" => Some(Key::ArrowLeft),
        "right" => Some(Key::ArrowRight),
        "pageup" | "pgup" => Some(Key::PageUp),
        "pagedown" | "pgdn" => Some(Key::PageDown),
        "return" => Some(Key::Enter),
        _ => None,
    };
    if alias.is_some() {
        return alias;
    }
    let mut cap = n.to_ascii_lowercase();
    if let Some(f) = cap.get_mut(0..1) {
        f.make_ascii_uppercase();
    }
    Key::from_name(n).or_else(|| Key::from_name(&cap)).or_else(|| Key::from_name(&n.to_ascii_uppercase()))
}

/// Parse `"shift+r"`, `"delete, x"`, … into bindings. Empty = no binding.
pub fn parse(s: &str) -> Result<Vec<Binding>, String> {
    let mut out = Vec::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        // "+" itself may be the key ("shift++"); split on the last '+' that isn't the key.
        let (mods, key) = match part.rfind('+') {
            Some(i) if i + 1 < part.len() => (&part[..i], &part[i + 1..]),
            Some(i) if i > 0 => (&part[..i - 1], "+"),
            _ => ("", part),
        };
        let mut b = Binding { key: parse_key(key).ok_or_else(|| format!("unknown key '{key}'"))?, ctrl: false, alt: false, shift: false };
        for m in mods.split('+').map(|m| m.trim().to_ascii_lowercase()).filter(|m| !m.is_empty()) {
            match m.as_str() {
                "ctrl" | "control" | "cmd" => b.ctrl = true,
                "alt" | "option" => b.alt = true,
                "shift" => b.shift = true,
                other => return Err(format!("unknown modifier '{other}'")),
            }
        }
        out.push(b);
    }
    Ok(out)
}

fn key_name(k: Key) -> String {
    match k {
        Key::ArrowUp => "up".into(),
        Key::ArrowDown => "down".into(),
        Key::ArrowLeft => "left".into(),
        Key::ArrowRight => "right".into(),
        Key::Escape => "esc".into(),
        Key::PageUp => "pageup".into(),
        Key::PageDown => "pagedown".into(),
        k => {
            let sym = k.symbol_or_name();
            if sym.chars().count() == 1 && !sym.chars().all(char::is_alphanumeric) { sym.to_string() } else { k.name().to_ascii_lowercase() }
        }
    }
}

pub fn format(b: &Binding) -> String {
    let mut s = String::new();
    if b.ctrl {
        s += "ctrl+";
    }
    if b.alt {
        s += "alt+";
    }
    if b.shift {
        s += "shift+";
    }
    s + &key_name(b.key)
}

/// Resolved shortcuts.
#[derive(Clone)]
pub struct Keymap(Vec<(Cmd, Vec<Binding>)>);

impl Keymap {
    /// Defaults with the config's overrides applied; bad entries keep their default.
    pub fn from_config(over: &BTreeMap<String, String>) -> (Self, Vec<String>) {
        let mut errs = Vec::new();
        for k in over.keys() {
            if !CMDS.iter().any(|c| c.1 == k) {
                errs.push(format!("keys.{k}: unknown command"));
            }
        }
        let map = CMDS
            .iter()
            .map(|(cmd, id, _, def)| {
                let s = over.get(*id).map(String::as_str).unwrap_or(def);
                let b = parse(s).unwrap_or_else(|e| {
                    errs.push(format!("keys.{id}: {e} — using '{def}'"));
                    parse(def).unwrap_or_default()
                });
                (*cmd, b)
            })
            .collect();
        (Self(map), errs)
    }

    pub fn bindings(&self, cmd: Cmd) -> &[Binding] {
        self.0.iter().find(|(c, _)| *c == cmd).map(|(_, b)| b.as_slice()).unwrap_or(&[])
    }

    /// Was this command's key pressed this frame?
    pub fn pressed(&self, i: &InputState, cmd: Cmd) -> bool {
        self.bindings(cmd).iter().any(|b| i.key_pressed(b.key) && b.matches(i.modifiers))
    }

    /// Consume the key press (so text fields don't also see it); true if pressed.
    pub fn consume(&self, i: &mut InputState, cmd: Cmd) -> bool {
        let mut hit = false;
        for b in self.bindings(cmd) {
            if b.matches(i.modifiers) && i.consume_key(i.modifiers, b.key) {
                hit = true;
            }
        }
        hit
    }

    /// Shortcut text for tooltips, e.g. "shift+r".
    pub fn hint(&self, cmd: Cmd) -> String {
        self.bindings(cmd).iter().map(format).collect::<Vec<_>>().join(", ")
    }
}

impl Default for Keymap {
    fn default() -> Self {
        Self::from_config(&BTreeMap::new()).0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_parse() {
        let (km, errs) = Keymap::from_config(&BTreeMap::new());
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(km.hint(Cmd::Repeat), "r");
        assert_eq!(km.hint(Cmd::Replace), "shift+r");
        assert_eq!(km.hint(Cmd::Remove), "delete, x");
        assert_eq!(km.hint(Cmd::Search), "/");
        assert_eq!(km.hint(Cmd::Deselect), "esc");
    }

    #[test]
    fn overrides_and_errors() {
        let over = BTreeMap::from([
            ("replace".to_string(), "ctrl+Enter".to_string()),
            ("next".to_string(), "".to_string()),
            ("prev".to_string(), "hyper+p".to_string()),
            ("bogus".to_string(), "x".to_string()),
        ]);
        let (km, errs) = Keymap::from_config(&over);
        assert_eq!(km.hint(Cmd::Replace), "ctrl+enter");
        assert!(km.bindings(Cmd::Next).is_empty(), "empty disables");
        assert_eq!(km.hint(Cmd::Prev), "p", "bad binding keeps default");
        assert_eq!(errs.len(), 2);
    }

    #[test]
    fn shift_is_exact_except_punctuation() {
        let down = parse("down").unwrap()[0];
        let shift = Modifiers { shift: true, ..Default::default() };
        assert!(down.matches(Modifiers::NONE));
        assert!(!down.matches(shift), "shift+down must not trigger plain down");
        let slash = parse("/").unwrap()[0];
        assert!(slash.matches(shift), "'/' needs shift on some layouts");
        assert!(!parse("r").unwrap()[0].matches(shift));
        assert!(parse("shift+r").unwrap()[0].matches(shift));
    }

    #[test]
    fn format_roundtrips() {
        for (_, _, _, def) in CMDS {
            let b = parse(def).unwrap();
            let s = b.iter().map(format).collect::<Vec<_>>().join(", ");
            assert_eq!(parse(&s).unwrap(), b, "{def} -> {s}");
        }
    }
}
