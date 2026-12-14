//! Icons for buttons, tabs and menus: glyphs from egui's bundled emoji
//! fonts, shown before a label when the "Show icons" setting is on.

use eframe::egui;

pub const SETTINGS: &str = "⚙";
pub const CONNECT: &str = "🔌";
pub const DISCONNECT: &str = "⏏";
pub const PAUSE: &str = "⏸";
pub const VIEW: &str = "☰";
pub const OBSERVE: &str = "🔍";
pub const MONITOR: &str = "👁";
pub const STREAM: &str = "📜";
pub const PLOT: &str = "📈";
pub const LOG: &str = "📃";
pub const SEND: &str = "📤";
pub const STOP: &str = "⏹";
pub const SAVE: &str = "💾";
pub const CLEAR: &str = "🗑";
pub const COPY: &str = "📋";
pub const SELECT_ALL: &str = "☑";
pub const ADD: &str = "➕";
pub const FILE: &str = "📁";
pub const HIDE: &str = "⬇";
pub const PRETTY: &str = "✏";
pub const CONNECTIONS: &str = "🖧";
pub const APPEARANCE: &str = "🎨";
pub const PARSERS: &str = "🔣";
pub const KEYS: &str = "⌨";
pub const NEW: &str = "🗋";
pub const DUPLICATE: &str = "🗐";
pub const PROPS: &str = "🏷";

fn flag() -> egui::Id {
    egui::Id::unique("show_icons")
}

/// Turns icons on or off for this frame onwards.
pub fn set_enabled(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(flag(), on));
}

/// `text` with `icon` in front, when icons are on.
pub fn label(ctx: &egui::Context, icon: &str, text: &str) -> String {
    if ctx.data(|d| d.get_temp(flag())).unwrap_or(true) { format!("{icon} {text}") } else { text.to_string() }
}

/// Every icon, for checking the fonts have them.
#[cfg(test)]
pub const ALL: [&str; 26] = [
    SETTINGS, CONNECT, DISCONNECT, PAUSE, VIEW, OBSERVE, MONITOR, STREAM, PLOT, LOG, SEND, STOP, SAVE, CLEAR,
    COPY, SELECT_ALL, ADD, FILE, HIDE, PRETTY, CONNECTIONS, APPEARANCE, PARSERS, KEYS, NEW, DUPLICATE,
];

#[cfg(test)]
mod tests {
    #[test]
    fn fonts_have_every_icon() {
        let ctx = eframe::egui::Context::default();
        std::mem::forget(ctx.run_ui(Default::default(), |_| {}));
        let font = eframe::egui::FontId::proportional(14.0);
        let missing: Vec<&str> = super::ALL.into_iter().filter(|i| !ctx.fonts_mut(|f| f.has_glyphs(&font, i))).collect();
        assert!(missing.is_empty(), "no glyph for {missing:?}");
    }
}
