//! Keyboard shortcuts, from the config's `keys:` section. Each is written
//! like "Ctrl+Shift+P", "F12" or "Escape" ("Ctrl" is Cmd on a Mac); empty
//! means the action has no key.

use eframe::egui::{Key, KeyboardShortcut, Modifiers};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Clear,
    TogglePane,
    ToggleProps,
    Pause,
    Connect,
    Settings,
    TabObserve,
    TabMonitor,
    TabStream,
    TabPlot,
    Quit,
}

impl Action {
    pub const ALL: [Action; 11] = [
        Action::Clear,
        Action::TogglePane,
        Action::ToggleProps,
        Action::Pause,
        Action::Connect,
        Action::Settings,
        Action::TabObserve,
        Action::TabMonitor,
        Action::TabStream,
        Action::TabPlot,
        Action::Quit,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Action::Clear => "Clear the current tab and the log (or close Settings)",
            Action::TogglePane => "Show / hide the Log / Send pane",
            Action::ToggleProps => "Show / hide the MQTT 5 properties pane",
            Action::Pause => "Pause / resume",
            Action::Connect => "Connect / disconnect",
            Action::Settings => "Open Settings",
            Action::TabObserve => "Observe tab",
            Action::TabMonitor => "Monitor Topic tab",
            Action::TabStream => "Text Stream tab",
            Action::TabPlot => "Plot tab",
            Action::Quit => "Quit",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keys {
    pub clear: String,
    pub toggle_pane: String,
    pub toggle_props: String,
    pub pause: String,
    pub connect: String,
    pub settings: String,
    pub tab_observe: String,
    pub tab_monitor: String,
    pub tab_stream: String,
    pub tab_plot: String,
    pub quit: String,
}

impl Default for Keys {
    fn default() -> Self {
        let s = |v: &str| v.to_string();
        Self {
            clear: s("Escape"),
            toggle_pane: s("F12"),
            toggle_props: s("F11"),
            pause: s("F1"),
            connect: s("Ctrl+K"),
            settings: s("Ctrl+Comma"),
            tab_observe: s("Ctrl+1"),
            tab_monitor: s("Ctrl+2"),
            tab_stream: s("Ctrl+3"),
            tab_plot: s("Ctrl+4"),
            quit: s("Ctrl+Q"),
        }
    }
}

impl Keys {
    pub fn get(&self, action: Action) -> &String {
        match action {
            Action::Clear => &self.clear,
            Action::TogglePane => &self.toggle_pane,
            Action::ToggleProps => &self.toggle_props,
            Action::Pause => &self.pause,
            Action::Connect => &self.connect,
            Action::Settings => &self.settings,
            Action::TabObserve => &self.tab_observe,
            Action::TabMonitor => &self.tab_monitor,
            Action::TabStream => &self.tab_stream,
            Action::TabPlot => &self.tab_plot,
            Action::Quit => &self.quit,
        }
    }

    pub fn get_mut(&mut self, action: Action) -> &mut String {
        match action {
            Action::Clear => &mut self.clear,
            Action::TogglePane => &mut self.toggle_pane,
            Action::ToggleProps => &mut self.toggle_props,
            Action::Pause => &mut self.pause,
            Action::Connect => &mut self.connect,
            Action::Settings => &mut self.settings,
            Action::TabObserve => &mut self.tab_observe,
            Action::TabMonitor => &mut self.tab_monitor,
            Action::TabStream => &mut self.tab_stream,
            Action::TabPlot => &mut self.tab_plot,
            Action::Quit => &mut self.quit,
        }
    }

    /// The shortcut for `action`; `None` if unbound or unreadable.
    pub fn shortcut(&self, action: Action) -> Option<KeyboardShortcut> {
        parse(self.get(action)).ok().flatten()
    }

    /// The shortcut as it should read in a menu or tooltip ("" if none).
    pub fn text(&self, action: Action) -> String {
        self.shortcut(action).map(|s| format(&s)).unwrap_or_default()
    }

    /// Other actions bound to the same shortcut as `action`.
    pub fn clashes(&self, action: Action) -> Vec<Action> {
        let Some(mine) = self.shortcut(action) else { return Vec::new() };
        Action::ALL.into_iter().filter(|a| *a != action && self.shortcut(*a) == Some(mine)).collect()
    }
}

/// "Ctrl+Shift+P" to a shortcut; `Ok(None)` for "" (unbound).
pub fn parse(text: &str) -> Result<Option<KeyboardShortcut>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    // "Ctrl++" ends in the key "+".
    let (mods, key) = match text.strip_suffix("++") {
        Some(rest) => (rest, "+"),
        None => text.rsplit_once('+').unwrap_or(("", text)),
    };
    let mut modifiers = Modifiers::NONE;
    for m in mods.split('+').map(str::trim).filter(|m| !m.is_empty()) {
        match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "cmd" | "command" => modifiers |= Modifiers::COMMAND,
            "shift" => modifiers |= Modifiers::SHIFT,
            "alt" | "option" => modifiers |= Modifiers::ALT,
            _ => return Err(format!("unknown modifier '{m}' (use Ctrl, Shift, Alt)")),
        }
    }
    let key = key.trim();
    let logical_key = Key::from_name(key)
        .or_else(|| Key::from_name(&key.to_ascii_uppercase()))
        .ok_or_else(|| format!("unknown key '{key}'"))?;
    Ok(Some(KeyboardShortcut::new(modifiers, logical_key)))
}

/// A shortcut as text that `parse` reads back.
pub fn format(shortcut: &KeyboardShortcut) -> String {
    let m = shortcut.modifiers;
    let mut parts = Vec::new();
    if m.command || m.ctrl || m.mac_cmd {
        parts.push("Ctrl");
    }
    if m.shift {
        parts.push("Shift");
    }
    if m.alt {
        parts.push("Alt");
    }
    parts.push(shortcut.logical_key.name());
    parts.join("+")
}

/// Keys that act even while typing in a text field: plain ones (letters,
/// Escape) belong to the field then.
pub fn works_while_typing(shortcut: &KeyboardShortcut) -> bool {
    let m = shortcut.modifiers;
    m.command || m.ctrl || m.alt || m.mac_cmd || shortcut.logical_key.name().starts_with('F')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats() {
        let sc = parse("ctrl+shift+p").unwrap().unwrap();
        assert_eq!(sc, KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::P));
        assert_eq!(format(&sc), "Ctrl+Shift+P");
        assert_eq!(parse("Esc").unwrap().unwrap().logical_key, Key::Escape);
        assert_eq!(parse("Ctrl++").unwrap().unwrap().logical_key, Key::Plus);
        assert_eq!(parse("").unwrap(), None);
        assert!(parse("Hyper+X").is_err());
        assert!(parse("Ctrl+Nope").is_err());
        for a in Action::ALL {
            let text = Keys::default().get(a).clone();
            let sc = parse(&text).unwrap().unwrap();
            assert_eq!(parse(&format(&sc)).unwrap().unwrap(), sc, "{text} round-trips");
        }
    }

    #[test]
    fn defaults_have_no_clashes_and_typing_rules() {
        let keys = Keys::default();
        assert!(Action::ALL.iter().all(|a| keys.clashes(*a).is_empty()));
        assert!(!works_while_typing(&keys.shortcut(Action::Clear).unwrap()), "Esc leaves a text field");
        assert!(works_while_typing(&keys.shortcut(Action::TogglePane).unwrap()), "F12");
        assert!(works_while_typing(&keys.shortcut(Action::Pause).unwrap()));
        let mut keys = keys;
        keys.pause = "Ctrl+K".into();
        assert_eq!(keys.clashes(Action::Pause), [Action::Connect]);
    }
}
