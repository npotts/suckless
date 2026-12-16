//! Configurable shortcuts, written like "Ctrl+Shift+W", "F12" or "Escape"
//! ("Ctrl" is Cmd on a Mac). Empty means no key.
//!
//! None of these fire while the Terminal has focus, where every key goes to
//! the device, except Leave the Terminal (Ctrl+Shift+Escape).

use std::collections::BTreeMap;

use eframe::egui::{Key, KeyboardShortcut, Modifiers};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Clear,
    TogglePane,
    Pause,
    OpenClose,
    NewTab,
    CloseTab,
    NextTab,
    PrevTab,
    Capture,
    Dtr,
    Rts,
    Break,
    Settings,
    PortSettings,
    ViewObserve,
    ViewMonitor,
    ViewTerminal,
    ViewPlot,
    ViewHex,
    Quit,
    LeaveTerminal,
}

impl Action {
    pub const ALL: [Action; 21] = [
        Action::Clear,
        Action::TogglePane,
        Action::Pause,
        Action::OpenClose,
        Action::NewTab,
        Action::CloseTab,
        Action::NextTab,
        Action::PrevTab,
        Action::Capture,
        Action::Dtr,
        Action::Rts,
        Action::Break,
        Action::Settings,
        Action::PortSettings,
        Action::ViewObserve,
        Action::ViewMonitor,
        Action::ViewTerminal,
        Action::ViewPlot,
        Action::ViewHex,
        Action::Quit,
        Action::LeaveTerminal,
    ];

    /// The name in the config file.
    pub fn id(self) -> &'static str {
        match self {
            Action::Clear => "clear",
            Action::TogglePane => "toggle_pane",
            Action::Pause => "pause",
            Action::OpenClose => "open_close",
            Action::NewTab => "new_tab",
            Action::CloseTab => "close_tab",
            Action::NextTab => "next_tab",
            Action::PrevTab => "prev_tab",
            Action::Capture => "capture",
            Action::Dtr => "dtr",
            Action::Rts => "rts",
            Action::Break => "break",
            Action::Settings => "settings",
            Action::PortSettings => "port_settings",
            Action::ViewObserve => "view_observe",
            Action::ViewMonitor => "view_monitor",
            Action::ViewTerminal => "view_terminal",
            Action::ViewPlot => "view_plot",
            Action::ViewHex => "view_hex",
            Action::Quit => "quit",
            Action::LeaveTerminal => "leave_terminal",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Action::Clear => "Clear the current view",
            Action::TogglePane => "Show / hide the Log / Send pane",
            Action::Pause => "Pause / resume",
            Action::OpenClose => "Open / close the port",
            Action::NewTab => "New port tab",
            Action::CloseTab => "Close tab",
            Action::NextTab => "Next tab",
            Action::PrevTab => "Previous tab",
            Action::Capture => "Start / stop capture to file",
            Action::Dtr => "Toggle DTR",
            Action::Rts => "Toggle RTS",
            Action::Break => "Send break",
            Action::Settings => "Settings",
            Action::PortSettings => "More port settings",
            Action::ViewObserve => "Observe view",
            Action::ViewMonitor => "Monitor view",
            Action::ViewTerminal => "Terminal view",
            Action::ViewPlot => "Plot view",
            Action::ViewHex => "Hex view",
            Action::Quit => "Quit",
            Action::LeaveTerminal => "Leave the Terminal (works inside it)",
        }
    }

    pub fn default_key(self) -> &'static str {
        match self {
            Action::Clear => "Escape",
            Action::TogglePane => "F12",
            Action::Pause => "F1",
            Action::OpenClose => "Ctrl+K",
            Action::NewTab => "Ctrl+T",
            Action::CloseTab => "Ctrl+Shift+W",
            Action::NextTab => "Ctrl+PageDown",
            Action::PrevTab => "Ctrl+PageUp",
            Action::Capture => "Ctrl+Shift+S",
            Action::Dtr => "Ctrl+Shift+D",
            Action::Rts => "Ctrl+Shift+R",
            Action::Break => "Ctrl+Shift+B",
            Action::Settings => "Ctrl+Comma",
            Action::PortSettings => "",
            Action::ViewObserve => "Ctrl+1",
            Action::ViewMonitor => "Ctrl+2",
            Action::ViewTerminal => "Ctrl+3",
            Action::ViewPlot => "Ctrl+4",
            Action::ViewHex => "Ctrl+5",
            Action::Quit => "Ctrl+Q",
            Action::LeaveTerminal => "Ctrl+Shift+Escape",
        }
    }
}

/// Every action's default, for a fresh config.
pub fn defaults() -> BTreeMap<String, String> {
    Action::ALL.iter().map(|a| (a.id().to_string(), a.default_key().to_string())).collect()
}

/// The shortcut text for `action` (the default when the config lacks it).
pub fn get(keys: &BTreeMap<String, String>, action: Action) -> &str {
    keys.get(action.id()).map_or(action.default_key(), String::as_str)
}

pub fn parse(text: &str) -> Result<Option<KeyboardShortcut>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let mut mods = Modifiers::NONE;
    let parts: Vec<&str> = text.split('+').map(str::trim).collect();
    let (key, mod_parts) = parts.split_last().ok_or("empty shortcut")?;
    for m in mod_parts {
        match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "cmd" | "command" => mods = mods | Modifiers::COMMAND,
            "shift" => mods = mods | Modifiers::SHIFT,
            "alt" | "option" => mods = mods | Modifiers::ALT,
            other => return Err(format!("unknown modifier '{other}'")),
        }
    }
    let key = Key::from_name(key).ok_or_else(|| format!("unknown key '{key}'"))?;
    Ok(Some(KeyboardShortcut::new(mods, key)))
}

pub fn format(mods: Modifiers, key: Key) -> String {
    held(mods) + key.name()
}

/// Ctrl, Shift, Alt or Super on its own: egui reports these as key presses
/// too, but they only make a shortcut together with another key.
pub fn is_modifier(key: Key) -> bool {
    matches!(
        key,
        Key::ShiftLeft
            | Key::ShiftRight
            | Key::ControlLeft
            | Key::ControlRight
            | Key::AltLeft
            | Key::AltRight
            | Key::SuperLeft
            | Key::SuperRight
    )
}

/// Modifiers held so far, as a prefix like "Ctrl+Shift+" (for a recording hint).
pub fn held(mods: Modifiers) -> String {
    let mut out = String::new();
    if mods.command || mods.ctrl {
        out += "Ctrl+";
    }
    if mods.shift {
        out += "Shift+";
    }
    if mods.alt {
        out += "Alt+";
    }
    out
}

/// Number of modifiers, so Ctrl+Shift+W is checked before Ctrl+W.
pub fn weight(s: &KeyboardShortcut) -> u32 {
    s.modifiers.command as u32 + s.modifiers.shift as u32 + s.modifiers.alt as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats() {
        for a in Action::ALL {
            parse(a.default_key()).unwrap_or_else(|e| panic!("{}: {e}", a.id()));
        }
        let s = parse("Ctrl+Shift+W").unwrap().unwrap();
        assert_eq!(format(s.modifiers, s.logical_key), "Ctrl+Shift+W");
        assert_eq!(parse("").unwrap(), None);
        assert!(parse("Hyper+X").is_err());
        assert!(parse("Ctrl+Nope").is_err());
    }
}
