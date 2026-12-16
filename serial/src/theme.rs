//! Colour themes (the config's `themes:` list) and window opacity.

use eframe::egui::{self, Color32, Stroke, ThemePreference, Visuals};
use serde::{Deserialize, Serialize};

pub const BUILT_IN: [&str; 3] = ["System", "Dark", "Light"];
pub const MIN_OPACITY: f32 = 0.3;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColorTheme {
    pub name: String,
    pub dark: bool,
    pub background: String,
    pub field: String,
    pub button: String,
    pub hover: String,
    pub text: String,
    pub accent: String,
    pub on_accent: String,
    pub border: String,
}

fn theme(name: &str, dark: bool, c: [&str; 8]) -> ColorTheme {
    let s = |i: usize| c[i].to_string();
    ColorTheme {
        name: name.into(),
        dark,
        background: s(0),
        field: s(1),
        button: s(2),
        hover: s(3),
        text: s(4),
        accent: s(5),
        on_accent: s(6),
        border: s(7),
    }
}

pub fn defaults() -> Vec<ColorTheme> {
    //                        background  field      button     hover      text       accent     on_accent  border
    vec![
        theme("Nord Dark", true, ["#2e3440", "#242933", "#3b4252", "#434c5e", "#d8dee9", "#88c0d0", "#2e3440", "#4c566a"]),
        theme("Nord Light", false, ["#eceff4", "#ffffff", "#e5e9f0", "#d8dee9", "#2e3440", "#5e81ac", "#eceff4", "#c2c9d6"]),
        theme("Solarized Dark", true, ["#002b36", "#001e26", "#073642", "#0d4654", "#93a1a1", "#268bd2", "#fdf6e3", "#2a525e"]),
        theme("Solarized Light", false, ["#fdf6e3", "#fffbee", "#eee8d5", "#e4ddc8", "#586e75", "#268bd2", "#fdf6e3", "#d3cbb7"]),
        theme("Dracula", true, ["#282a36", "#21222c", "#44475a", "#525670", "#f8f8f2", "#bd93f9", "#282a36", "#44475a"]),
    ]
}

pub fn parse_color(s: &str) -> Result<Color32, String> {
    let hex = s.trim().trim_start_matches('#');
    let v = (hex.len() == 6).then(|| u32::from_str_radix(hex, 16).ok()).flatten();
    v.map(|v| Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)).ok_or_else(|| format!("'{s}' is not a #rrggbb colour"))
}

fn visuals(t: &ColorTheme) -> Result<Visuals, String> {
    let c = |field: &str, v: &str| parse_color(v).map_err(|e| format!("theme '{}' {field}: {e}", t.name));
    let (bg, field, button, hover) = (c("background", &t.background)?, c("field", &t.field)?, c("button", &t.button)?, c("hover", &t.hover)?);
    let (text, accent, on_accent, border) = (c("text", &t.text)?, c("accent", &t.accent)?, c("on_accent", &t.on_accent)?, c("border", &t.border)?);
    let mut v = if t.dark { Visuals::dark() } else { Visuals::light() };
    v.panel_fill = bg;
    v.window_fill = bg;
    v.extreme_bg_color = field;
    v.code_bg_color = field;
    v.faint_bg_color = bg.lerp_to_gamma(field, 0.5);
    v.window_stroke.color = border;
    v.hyperlink_color = accent;
    v.selection.bg_fill = accent;
    v.selection.stroke.color = on_accent;
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = bg;
    w.noninteractive.weak_bg_fill = bg;
    w.noninteractive.bg_stroke.color = border;
    w.noninteractive.fg_stroke.color = text;
    for (state, fill) in [(&mut w.inactive, button), (&mut w.hovered, hover), (&mut w.active, hover), (&mut w.open, hover)] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.fg_stroke.color = text;
    }
    w.inactive.bg_stroke = Stroke::new(1.0, border);
    w.hovered.bg_stroke = Stroke::new(1.0, accent);
    w.active.bg_stroke = Stroke::new(1.0, accent);
    Ok(v)
}

fn fade(v: &mut Visuals, opacity: f32) {
    if opacity >= 1.0 {
        return;
    }
    for c in [&mut v.panel_fill, &mut v.window_fill, &mut v.extreme_bg_color, &mut v.faint_bg_color, &mut v.code_bg_color] {
        *c = c.gamma_multiply(opacity);
    }
}

/// Applies a theme by name; unknown names and bad colours fall back to System.
pub fn apply(ctx: &egui::Context, name: &str, opacity: f32, themes: &[ColorTheme]) -> Result<(), String> {
    let (pref, custom, problem) = match name {
        "Dark" => (ThemePreference::Dark, None, None),
        "Light" => (ThemePreference::Light, None, None),
        "System" => (ThemePreference::System, None, None),
        _ => match themes.iter().find(|t| t.name == name).map(visuals) {
            Some(Ok(v)) => (if v.dark_mode { ThemePreference::Dark } else { ThemePreference::Light }, Some(v), None),
            Some(Err(e)) => (ThemePreference::System, None, Some(e)),
            None => (ThemePreference::System, None, Some(format!("no theme named '{name}'"))),
        },
    };
    ctx.set_theme(pref);
    for (which, base) in [(egui::Theme::Dark, Visuals::dark()), (egui::Theme::Light, Visuals::light())] {
        let mut v = custom.clone().filter(|c| c.dark_mode == (which == egui::Theme::Dark)).unwrap_or(base);
        fade(&mut v, opacity.clamp(MIN_OPACITY, 1.0));
        ctx.set_visuals_of(which, v);
    }
    problem.map_or(Ok(()), Err)
}

pub fn names(themes: &[ColorTheme]) -> Vec<String> {
    BUILT_IN.iter().map(|s| s.to_string()).chain(themes.iter().map(|t| t.name.clone())).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_themes_parse() {
        for t in super::defaults() {
            super::visuals(&t).unwrap_or_else(|e| panic!("{e}"));
        }
    }
}
