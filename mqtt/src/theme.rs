//! Colour themes (from the config's `themes` list) and window opacity.

use eframe::egui::{self, Color32, Stroke, ThemePreference, Visuals};

use crate::config::{ColorTheme, Config};

/// Themes egui provides itself, listed before the config's.
pub const BUILT_IN: [&str; 3] = ["System", "Dark", "Light"];

pub const MIN_OPACITY: f32 = 0.3;

/// "#rrggbb" (or "rrggbb") to a colour.
pub fn parse_color(s: &str) -> Result<Color32, String> {
    let hex = s.trim().trim_start_matches('#');
    let value = (hex.len() == 6).then(|| u32::from_str_radix(hex, 16).ok()).flatten();
    value
        .map(|v| Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
        .ok_or_else(|| format!("'{s}' is not a #rrggbb colour"))
}

/// egui visuals for a config theme.
pub fn visuals(theme: &ColorTheme) -> Result<Visuals, String> {
    let color = |field: &str, value: &str| parse_color(value).map_err(|e| format!("theme '{}' {field}: {e}", theme.name));
    let bg = color("background", &theme.background)?;
    let field = color("field", &theme.field)?;
    let button = color("button", &theme.button)?;
    let hover = color("hover", &theme.hover)?;
    let text = color("text", &theme.text)?;
    let accent = color("accent", &theme.accent)?;
    let on_accent = color("on_accent", &theme.on_accent)?;
    let border = color("border", &theme.border)?;

    let mut v = if theme.dark { Visuals::dark() } else { Visuals::light() };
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

/// Old-school touches every theme shares: square corners, no shadows.
fn square(v: &mut Visuals) {
    v.window_corner_radius = egui::CornerRadius::ZERO;
    v.menu_corner_radius = egui::CornerRadius::ZERO;
    v.window_shadow = egui::Shadow::NONE;
    v.popup_shadow = egui::Shadow::NONE;
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = egui::CornerRadius::ZERO;
    }
}

/// Makes the backgrounds see-through by `opacity` (1 = solid).
fn fade(v: &mut Visuals, opacity: f32) {
    if opacity >= 1.0 {
        return;
    }
    for c in [&mut v.panel_fill, &mut v.window_fill, &mut v.extreme_bg_color, &mut v.faint_bg_color, &mut v.code_bg_color] {
        *c = c.gamma_multiply(opacity);
    }
}

/// Applies the configured theme and opacity. An unknown theme name or a bad
/// colour falls back to "System" and is returned as an error to log.
pub fn apply(ctx: &egui::Context, config: &Config) -> Result<(), String> {
    let name = config.ui.theme.as_str();
    let (mut preference, mut custom, mut problem) = match name {
        "Dark" => (ThemePreference::Dark, None, None),
        "Light" => (ThemePreference::Light, None, None),
        "System" => (ThemePreference::System, None, None),
        _ => match config.themes.iter().find(|t| t.name == name) {
            Some(t) => match visuals(t) {
                Ok(v) => (if v.dark_mode { ThemePreference::Dark } else { ThemePreference::Light }, Some(v), None),
                Err(e) => (ThemePreference::System, None, Some(e)),
            },
            None => (ThemePreference::System, None, Some(format!("no theme named '{name}' in the config"))),
        },
    };
    if problem.is_some() {
        (preference, custom) = (ThemePreference::System, None);
    }
    ctx.set_theme(preference);
    for (which, base) in [(egui::Theme::Dark, Visuals::dark()), (egui::Theme::Light, Visuals::light())] {
        let mut v = custom.clone().filter(|c| c.dark_mode == (which == egui::Theme::Dark)).unwrap_or(base);
        square(&mut v);
        fade(&mut v, config.ui.opacity.clamp(MIN_OPACITY, 1.0));
        ctx.set_visuals_of(which, v);
    }
    ctx.all_styles_mut(|style| {
        style.animation_time = 0.0;
        style.spacing.item_spacing = egui::vec2(6.0, 3.0);
    });
    problem.take().map_or(Ok(()), Err)
}

/// Every theme name to offer: egui's, then the config's.
pub fn names(config: &Config) -> Vec<String> {
    BUILT_IN.iter().map(|s| s.to_string()).chain(config.themes.iter().map(|t| t.name.clone())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_themes_parse() {
        for t in crate::config::default_themes() {
            visuals(&t).unwrap_or_else(|e| panic!("{e}"));
        }
        assert_eq!(parse_color("#0a246a").unwrap(), Color32::from_rgb(0x0a, 0x24, 0x6a));
        assert!(parse_color("#12345").is_err());
        assert!(parse_color("blue").is_err());
    }
}
