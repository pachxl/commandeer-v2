//! Colour themes: 27 built-ins ported from v1 plus user themes from
//! `<data>\themes\*.json` (v1 format: `{ "name": "...", "variables": { "--bg": "...", ... } }`).

use serde::{Deserialize, Serialize};

use crate::builtin_themes::BUILTIN;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Color { r, g, b, a }
    }
    pub fn with_alpha(self, a: f32) -> Self {
        Color { a, ..self }
    }
    /// `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb(r, g, b)`, `rgba(r, g, b, a)`.
    pub fn parse(s: &str) -> Option<Color> {
        let s = s.trim();
        if let Some(hex) = s.strip_prefix('#') {
            let h = |i: usize, n: usize| u8::from_str_radix(&hex[i..i + n], 16).ok();
            let (r, g, b, a) = match hex.len() {
                3 => (h(0, 1)? * 17, h(1, 1)? * 17, h(2, 1)? * 17, 255),
                6 => (h(0, 2)?, h(2, 2)?, h(4, 2)?, 255),
                8 => (h(0, 2)?, h(2, 2)?, h(4, 2)?, h(6, 2)?),
                _ => return None,
            };
            return Some(Color::rgba(
                r as f32 / 255.0,
                g as f32 / 255.0,
                b as f32 / 255.0,
                a as f32 / 255.0,
            ));
        }
        let inner = s
            .strip_prefix("rgba(")
            .or_else(|| s.strip_prefix("rgb("))?
            .strip_suffix(')')?;
        let parts: Vec<f32> = inner
            .split(',')
            .map(|p| p.trim().parse::<f32>())
            .collect::<Result<_, _>>()
            .ok()?;
        let a = match parts.len() {
            3 => 1.0,
            4 => parts[3],
            _ => return None,
        };
        Some(Color::rgba(parts[0] / 255.0, parts[1] / 255.0, parts[2] / 255.0, a))
    }
    pub fn to_hex(self) -> String {
        let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        format!("#{:02x}{:02x}{:02x}", c(self.r), c(self.g), c(self.b))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub name: String,
    /// Window background.
    pub bg: Color,
    /// Search bar / tab strip background.
    pub bg_tab: Color,
    pub bg_hover: Color,
    pub bg_select: Color,
    pub bg_select_hover: Color,
    /// Popovers, toasts, panels.
    pub bg_elevated: Color,
    pub border: Color,
    pub border_strong: Color,
    pub text: Color,
    pub text_dim: Color,
    pub accent: Color,
    /// True for light themes (used for DWM dark-mode titlebar hints, icon contrast).
    pub is_light: bool,
}

const VAR_NAMES: [&str; 11] = [
    "--bg",
    "--bg-tab",
    "--bg-hover",
    "--bg-select",
    "--bg-select-hover",
    "--bg-elevated",
    "--border",
    "--border-strong",
    "--text",
    "--text-dim",
    "--accent",
];

impl Theme {
    fn from_values(name: &str, v: [Color; 11]) -> Theme {
        let bg = v[0];
        let lum = 0.2126 * bg.r + 0.7152 * bg.g + 0.0722 * bg.b;
        Theme {
            name: name.to_string(),
            bg,
            bg_tab: v[1],
            bg_hover: v[2],
            bg_select: v[3],
            bg_select_hover: v[4],
            bg_elevated: v[5],
            border: v[6],
            border_strong: v[7],
            text: v[8],
            text_dim: v[9],
            accent: v[10],
            is_light: lum > 0.5,
        }
    }

    /// Built-in themes in display order.
    pub fn builtins() -> Vec<Theme> {
        BUILTIN
            .iter()
            .map(|(name, vals)| {
                let colors = vals.map(|s| Color::parse(s).unwrap_or_else(|| panic!("bad colour {s} in {name}")));
                Theme::from_values(name, colors)
            })
            .collect()
    }

    /// Built-ins followed by valid user themes (a user theme with a built-in name replaces it).
    pub fn all() -> Vec<Theme> {
        let mut themes = Theme::builtins();
        for user in load_user_themes() {
            match themes.iter_mut().find(|t| t.name.eq_ignore_ascii_case(&user.name)) {
                Some(slot) => *slot = user,
                None => themes.push(user),
            }
        }
        themes
    }

    /// Resolve by name (case-insensitive; legacy "dark"/"light" accepted). Falls back to the default theme.
    pub fn by_name(name: &str) -> Theme {
        let name = match name.to_ascii_lowercase().as_str() {
            "dark" => crate::config::DEFAULT_THEME.to_string(),
            "light" => "Light".to_string(),
            _ => name.to_string(),
        };
        let all = Theme::all();
        all.iter()
            .find(|t| t.name.eq_ignore_ascii_case(&name))
            .or_else(|| all.iter().find(|t| t.name == crate::config::DEFAULT_THEME))
            .cloned()
            .unwrap_or_else(|| all[0].clone())
    }
}

#[derive(Deserialize)]
struct UserThemeFile {
    name: String,
    variables: std::collections::HashMap<String, String>,
}

fn load_user_themes() -> Vec<Theme> {
    let Ok(rd) = std::fs::read_dir(crate::paths::themes_dir()) else {
        return Vec::new();
    };
    let fallback = Theme::builtins().remove(0);
    let fallback_vals = [
        fallback.bg,
        fallback.bg_tab,
        fallback.bg_hover,
        fallback.bg_select,
        fallback.bg_select_hover,
        fallback.bg_elevated,
        fallback.border,
        fallback.border_strong,
        fallback.text,
        fallback.text_dim,
        fallback.accent,
    ];
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(file) = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<UserThemeFile>(&b).ok())
        else {
            continue;
        };
        let mut vals = fallback_vals;
        for (i, var) in VAR_NAMES.iter().enumerate() {
            if let Some(c) = file.variables.get(*var).and_then(|s| Color::parse(s)) {
                vals[i] = c;
            }
        }
        out.push(Theme::from_values(&file.name, vals));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_parse() {
        let all = Theme::builtins();
        assert_eq!(all.len(), 27);
        assert!(all.iter().any(|t| t.name == "Light" && t.is_light));
        assert!(!Theme::by_name("tokyo night").is_light);
    }

    #[test]
    fn colour_parse() {
        assert_eq!(Color::parse("#ff0000").unwrap().to_hex(), "#ff0000");
        assert!((Color::parse("rgba(255, 0, 0, 0.5)").unwrap().a - 0.5).abs() < 1e-6);
        assert!(Color::parse("nope").is_none());
    }
}
