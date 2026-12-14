//! Color themes. config.yaml names a preset under `theme: preset:` and may
//! override any individual color; missing colors come from the preset.
//! Writing the config stores the preset plus only the colors that differ.

use eframe::egui::{self, Color32, CornerRadius, Stroke};
use serde::{Deserialize, Serialize};

/// A full set of colors as `#RRGGBB` strings, plus the preset it started from.
/// In YAML it is written as the preset plus only the colors that differ from it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "RawTheme", into = "RawTheme")]
pub struct ThemeConfig {
    pub preset: String,
    pub background: String,
    pub surface: String,
    pub surface_hover: String,
    pub border: String,
    pub text: String,
    pub text_strong: String,
    pub text_weak: String,
    pub accent: String,
    pub selection: String,
    pub cached: String,
    pub partial: String,
    pub warning: String,
    pub offline: String,
    pub error: String,
    /// Window background opacity, 0.0–1.0. Text and markers stay opaque.
    pub opacity: f32,
}

/// (id used in config.yaml, label shown in the dropdown)
pub const PRESETS: [(&str, &str); 4] = [
    ("dracula", "Dracula"),
    ("solarized", "Solarized (dark)"),
    ("nord-dark", "Nord (dark)"),
    ("nord-light", "Nord (light)"),
];

pub const DEFAULT_PRESET: &str = "nord-dark";

pub fn preset_label(id: &str) -> &str {
    PRESETS.iter().find(|(i, _)| *i == id).map(|(_, l)| *l).unwrap_or("custom")
}

/// Colors for a preset id.
pub fn preset(id: &str) -> Option<ThemeConfig> {
    // background, surface, surface_hover, border, text, text_strong, text_weak,
    // accent, selection, cached, partial, warning, offline, error
    let c: [&str; 14] = match id {
        // https://draculatheme.com/contribute
        "dracula" => [
            "#282A36", "#343746", "#44475A", "#6272A4", "#F8F8F2", "#FFFFFF", "#7E88B5", //
            "#BD93F9", "#6272A4", "#50FA7B", "#F1FA8C", "#FFB86C", "#FFB86C", "#FF5555",
        ],
        // https://ethanschoonover.com/solarized/ — base03/base02 backgrounds
        "solarized" => [
            "#002B36", "#073642", "#0B4452", "#586E75", "#93A1A1", "#EEE8D5", "#657B83", //
            "#268BD2", "#1D5C7A", "#859900", "#B58900", "#B58900", "#CB4B16", "#DC322F",
        ],
        // https://www.nordtheme.com — polar night backgrounds
        "nord-dark" => [
            "#2E3440", "#3B4252", "#434C5E", "#4C566A", "#D8DEE9", "#ECEFF4", "#7B88A1", //
            "#88C0D0", "#5E81AC", "#A3BE8C", "#EBCB8B", "#EBCB8B", "#D08770", "#BF616A",
        ],
        // Nord snow storm backgrounds; aurora colors darkened for contrast on light
        "nord-light" => [
            "#ECEFF4", "#E5E9F0", "#D8DEE9", "#C5CDDA", "#3B4252", "#2E3440", "#6B7891", //
            "#5E81AC", "#81A1C1", "#6E8F55", "#B58A2E", "#B58A2E", "#C0663F", "#BF616A",
        ],
        _ => return None,
    };
    let s = |i: usize| c[i].to_string();
    Some(ThemeConfig {
        preset: id.to_string(),
        background: s(0),
        surface: s(1),
        surface_hover: s(2),
        border: s(3),
        text: s(4),
        text_strong: s(5),
        text_weak: s(6),
        accent: s(7),
        selection: s(8),
        cached: s(9),
        partial: s(10),
        warning: s(11),
        offline: s(12),
        error: s(13),
        opacity: 1.0,
    })
}

impl Default for ThemeConfig {
    fn default() -> Self {
        preset(DEFAULT_PRESET).unwrap()
    }
}

impl ThemeConfig {
    /// Every color key with what it colors, for the settings editor.
    pub fn fields_mut(&mut self) -> [(&'static str, &'static str, &mut String); 14] {
        [
            ("background", "panels, active tab", &mut self.background),
            ("surface", "inputs, buttons, inactive tabs", &mut self.surface),
            ("surface_hover", "hovered widgets", &mut self.surface_hover),
            ("border", "separators, outlines", &mut self.border),
            ("text", "normal text", &mut self.text),
            ("text_strong", "active tab, now playing", &mut self.text_strong),
            ("text_weak", "hints, durations, idle icons", &mut self.text_weak),
            ("accent", "playing track, active toggles", &mut self.accent),
            ("selection", "selected rows", &mut self.selection),
            ("cached", "fully cached marker", &mut self.cached),
            ("partial", "partly cached marker", &mut self.partial),
            ("warning", "warnings", &mut self.warning),
            ("offline", "offline indicator", &mut self.offline),
            ("error", "errors in the log", &mut self.error),
        ]
    }

    /// True when the colors differ from the named preset (opacity doesn't count).
    pub fn modified(&self) -> bool {
        preset(&self.preset).is_none_or(|p| ThemeConfig { opacity: self.opacity, ..p } != *self)
    }
}

/// The `theme:` section as written: a preset plus optional per-color overrides.
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct RawTheme {
    #[serde(skip_serializing_if = "Option::is_none")]
    preset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    surface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    surface_hover: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    border: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text_strong: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text_weak: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    selection: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cached: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    partial: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    offline: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    opacity: Option<f32>,
}

impl From<RawTheme> for ThemeConfig {
    fn from(r: RawTheme) -> Self {
        r.resolve(&mut Vec::new())
    }
}

impl From<ThemeConfig> for RawTheme {
    fn from(t: ThemeConfig) -> Self {
        let base = preset(&t.preset).unwrap_or_default();
        let diff = |v: &String, b: &String| (v != b).then(|| v.clone());
        RawTheme {
            preset: Some(t.preset.clone()),
            background: diff(&t.background, &base.background),
            surface: diff(&t.surface, &base.surface),
            surface_hover: diff(&t.surface_hover, &base.surface_hover),
            border: diff(&t.border, &base.border),
            text: diff(&t.text, &base.text),
            text_strong: diff(&t.text_strong, &base.text_strong),
            text_weak: diff(&t.text_weak, &base.text_weak),
            accent: diff(&t.accent, &base.accent),
            selection: diff(&t.selection, &base.selection),
            cached: diff(&t.cached, &base.cached),
            partial: diff(&t.partial, &base.partial),
            warning: diff(&t.warning, &base.warning),
            offline: diff(&t.offline, &base.offline),
            error: diff(&t.error, &base.error),
            opacity: (t.opacity < 1.0).then_some(t.opacity),
        }
    }
}

impl RawTheme {
    pub fn resolve(self, msgs: &mut Vec<String>) -> ThemeConfig {
        let id = self.preset.unwrap_or_else(|| DEFAULT_PRESET.to_string());
        let mut t = preset(&id).unwrap_or_else(|| {
            msgs.push(format!("theme.preset: unknown '{id}', using {DEFAULT_PRESET}"));
            ThemeConfig::default()
        });
        t.preset = id;
        let over = [
            (self.background, &mut t.background),
            (self.surface, &mut t.surface),
            (self.surface_hover, &mut t.surface_hover),
            (self.border, &mut t.border),
            (self.text, &mut t.text),
            (self.text_strong, &mut t.text_strong),
            (self.text_weak, &mut t.text_weak),
            (self.accent, &mut t.accent),
            (self.selection, &mut t.selection),
            (self.cached, &mut t.cached),
            (self.partial, &mut t.partial),
            (self.warning, &mut t.warning),
            (self.offline, &mut t.offline),
            (self.error, &mut t.error),
        ];
        for (v, slot) in over {
            if let Some(v) = v {
                *slot = v;
            }
        }
        if let Some(o) = self.opacity {
            if !(0.0..=1.0).contains(&o) {
                msgs.push(format!("theme.opacity: {o} is outside 0.0–1.0, clamping"));
            }
            t.opacity = if o.is_nan() { 1.0 } else { o.clamp(0.0, 1.0) };
        }
        t
    }
}

pub fn parse_hex(s: &str) -> Option<Color32> {
    let h = s.trim().strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

pub fn to_hex(c: Color32) -> String {
    format!("#{:02X}{:02X}{:02X}", c.r(), c.g(), c.b())
}

/// Parsed colors used by the UI.
#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub background: Color32,
    pub surface: Color32,
    pub surface_hover: Color32,
    pub border: Color32,
    pub text: Color32,
    pub text_strong: Color32,
    pub text_weak: Color32,
    pub accent: Color32,
    pub selection: Color32,
    pub cached: Color32,
    pub partial: Color32,
    pub warning: Color32,
    pub offline: Color32,
    pub error: Color32,
}

impl Theme {
    /// Parse; invalid values fall back to the preset's value and are reported.
    pub fn from_config(c: &ThemeConfig) -> (Self, Vec<String>) {
        let d = preset(&c.preset).unwrap_or_default();
        let mut errs = Vec::new();
        let mut get = |name: &str, v: &str, def: &str| {
            parse_hex(v).unwrap_or_else(|| {
                errs.push(format!("theme.{name}: '{v}' is not #RRGGBB, using {def}"));
                parse_hex(def).unwrap()
            })
        };
        let background = get("background", &c.background, &d.background);
        let t = Theme {
            // Light themes get egui's light base (form controls, shadows).
            dark: {
                let [r, g, b, _] = background.to_array();
                (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32) < 128.0
            },
            background,
            surface: get("surface", &c.surface, &d.surface),
            surface_hover: get("surface_hover", &c.surface_hover, &d.surface_hover),
            border: get("border", &c.border, &d.border),
            text: get("text", &c.text, &d.text),
            text_strong: get("text_strong", &c.text_strong, &d.text_strong),
            text_weak: get("text_weak", &c.text_weak, &d.text_weak),
            accent: get("accent", &c.accent, &d.accent),
            selection: get("selection", &c.selection, &d.selection),
            cached: get("cached", &c.cached, &d.cached),
            partial: get("partial", &c.partial, &d.partial),
            warning: get("warning", &c.warning, &d.warning),
            offline: get("offline", &c.offline, &d.offline),
            error: get("error", &c.error, &d.error),
        };
        // Translucent fills; the window is created transparent and cleared to nothing.
        let a = c.opacity.clamp(0.0, 1.0);
        let t = Theme {
            background: t.background.gamma_multiply(a),
            surface: t.surface.gamma_multiply(a),
            surface_hover: t.surface_hover.gamma_multiply(a),
            ..t
        };
        (t, errs)
    }

    pub fn apply(&self, ctx: &egui::Context) {
        let mut v = if self.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        v.panel_fill = self.background;
        v.window_fill = self.surface;
        v.window_stroke = Stroke::new(1.0, self.border);
        v.faint_bg_color = self.surface;
        v.extreme_bg_color = self.surface;
        v.text_edit_bg_color = Some(self.surface);
        v.weak_text_color = Some(self.text_weak);
        v.hyperlink_color = self.accent;
        v.warn_fg_color = self.warning;
        v.error_fg_color = self.error;
        v.selection.bg_fill = self.selection;
        v.selection.stroke = Stroke::new(1.0, self.text_strong);
        v.slider_trailing_fill = true;

        let w = &mut v.widgets;
        w.noninteractive.bg_fill = self.background;
        w.noninteractive.weak_bg_fill = self.background;
        w.noninteractive.bg_stroke = Stroke::new(1.0, self.border);
        w.noninteractive.fg_stroke = Stroke::new(1.0, self.text);

        w.inactive.bg_fill = self.surface;
        w.inactive.weak_bg_fill = self.surface;
        w.inactive.bg_stroke = Stroke::NONE;
        w.inactive.fg_stroke = Stroke::new(1.0, self.text);

        w.hovered.bg_fill = self.surface_hover;
        w.hovered.weak_bg_fill = self.surface_hover;
        w.hovered.bg_stroke = Stroke::new(1.0, self.border);
        w.hovered.fg_stroke = Stroke::new(1.5, self.text_strong);

        w.active.bg_fill = self.border;
        w.active.weak_bg_fill = self.border;
        w.active.bg_stroke = Stroke::new(1.0, self.accent);
        w.active.fg_stroke = Stroke::new(2.0, self.text_strong);

        w.open = w.hovered;
        for wv in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
            wv.corner_radius = CornerRadius::same(3);
        }
        ctx.set_visuals(v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_with_overrides() {
        let raw: RawTheme = serde_yaml_ng::from_str("preset: dracula\naccent: '#112233'\nerror: nope\n").unwrap();
        let mut msgs = Vec::new();
        let cfg = raw.resolve(&mut msgs);
        assert!(msgs.is_empty());
        assert!(cfg.modified());
        let (t, errs) = Theme::from_config(&cfg);
        assert_eq!(t.accent, Color32::from_rgb(0x11, 0x22, 0x33));
        assert_eq!(t.background, Color32::from_rgb(0x28, 0x2A, 0x36)); // from dracula
        assert_eq!(errs.len(), 1); // bad "error" falls back to dracula's red
        assert!(t.dark);
    }

    #[test]
    fn writes_only_overrides() {
        let mut t = preset("solarized").unwrap();
        t.accent = "#000000".into();
        let yaml = serde_yaml_ng::to_string(&t).unwrap();
        assert!(yaml.contains("preset: solarized") && yaml.contains("accent"), "{yaml}");
        assert!(!yaml.contains("background"), "{yaml}");
        let back: ThemeConfig = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(back, t);
    }

    #[test]
    fn opacity_roundtrip() {
        let raw: RawTheme = serde_yaml_ng::from_str("preset: nord-dark\nopacity: 0.8\n").unwrap();
        let cfg = raw.resolve(&mut Vec::new());
        assert_eq!(cfg.opacity, 0.8);
        assert!(!cfg.modified(), "opacity alone is not a color change");
        let (t, _) = Theme::from_config(&cfg);
        assert_eq!(t.background.a(), 204);
        assert_eq!(t.text.a(), 255);
        let yaml = serde_yaml_ng::to_string(&cfg).unwrap();
        assert!(yaml.contains("opacity: 0.8"), "{yaml}");
        assert!(!serde_yaml_ng::to_string(&ThemeConfig::default()).unwrap().contains("opacity"));
        let mut msgs = Vec::new();
        let raw: RawTheme = serde_yaml_ng::from_str("opacity: 3\n").unwrap();
        assert_eq!(raw.resolve(&mut msgs).opacity, 1.0);
        assert_eq!(msgs.len(), 1);
    }

    #[test]
    fn every_preset_parses() {
        for (id, _) in PRESETS {
            let (t, errs) = Theme::from_config(&preset(id).unwrap());
            assert!(errs.is_empty(), "{id}: {errs:?}");
            assert_eq!(t.dark, id != "nord-light", "{id}");
        }
    }
}
