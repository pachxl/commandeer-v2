//! Dimensions and derived colours of v1's Default style (`src/index.css`,
//! `lib/styles.ts`), in CSS pixels.

use commandeer_core::{Color, Theme, Tone};

pub const WIDTH: f32 = 669.0;
/// Corner radius used to clip offscreen screenshots (DWM rounds the real window).
pub const WINDOW_RADIUS: f32 = 8.0;

// Search bar
pub const SEARCH_PAD_X: f32 = 14.0;
pub const SEARCH_PAD_Y: f32 = 8.0;
pub const SEARCH_LINE: f32 = 20.0;
pub const SEARCH_H: f32 = SEARCH_PAD_Y * 2.0 + SEARCH_LINE; // + 1px border
pub const SEARCH_FONT: f32 = 15.0;
pub const SEARCH_ICON: f32 = 16.0;
pub const SEARCH_GAP: f32 = 10.0;

// Breadcrumb

// Results list
pub const LIST_PAD_X: f32 = 6.0;
pub const LIST_PAD_Y: f32 = 4.0;
pub const LIST_MAX_H: f32 = 360.0;
pub const ROW_H: f32 = 26.0;
pub const ROW_PAD_X: f32 = 10.0;
pub const ROW_GAP: f32 = 8.0;
pub const ROW_RADIUS: f32 = 5.0;
pub const ICON: f32 = 18.0;
pub const ICON_GLYPH: f32 = 14.0;
pub const LABEL_FONT: f32 = 13.0;
pub const SUBLABEL_FONT: f32 = 11.0;
pub const ACCESSORY_FONT: f32 = 10.0;

// Grid
pub const GRID_PAD_X: f32 = 6.0;
pub const GRID_PAD_Y: f32 = 8.0;
pub const GRID_GAP: f32 = 6.0;
pub const GRID_CELL_H: f32 = 78.0;
pub const GRID_ICON: f32 = 28.0;
pub const GRID_RADIUS: f32 = 6.0;

// Detail pane
pub const DETAIL_FRACTION: f32 = 0.4;
pub const DETAIL_PAD_X: f32 = 12.0;
pub const DETAIL_PAD_Y: f32 = 10.0;

// Footer
pub const FOOTER_H: f32 = 26.0;
pub const FOOTER_FONT: f32 = 11.0;
pub const KBD_FONT: f32 = 10.0;

// State panel (loading / empty / error)
pub const STATE_H: f32 = 86.0;

// Status panels
pub const PANEL_PAD_X: f32 = 12.0;

// Form
pub const FORM_PAD_X: f32 = 12.0;
pub const FORM_PAD_Y: f32 = 8.0;
pub const FORM_GAP: f32 = 12.0;
pub const FIELD_H: f32 = 31.0;
pub const TEXTAREA_H: f32 = 112.0;
pub const FORM_MAX_H: f32 = 500.0;

// Slider list (volume mixer)
pub const MIXER_ROW_H: f32 = 52.0;
pub const MIXER_MAX_H: f32 = 350.0;

// Hotkey capture body
pub const HOTKEY_BODY_H: f32 = 118.0;

// Fixed status colours from v1.
pub const SUCCESS: Color = Color::rgba(158.0 / 255.0, 206.0 / 255.0, 106.0 / 255.0, 1.0); // #9ece6a
pub const DANGER: Color = Color::rgba(247.0 / 255.0, 118.0 / 255.0, 142.0 / 255.0, 1.0); // #f7768e
pub const HEALTHY: Color = Color::rgba(48.0 / 255.0, 209.0 / 255.0, 88.0 / 255.0, 1.0); // #30d158
pub const WARNING: Color = Color::rgba(1.0, 159.0 / 255.0, 10.0 / 255.0, 1.0); // #ff9f0a
pub const CRITICAL: Color = Color::rgba(1.0, 69.0 / 255.0, 58.0 / 255.0, 1.0); // #ff453a
pub const WHITE: Color = Color::rgba(1.0, 1.0, 1.0, 1.0);
pub const SELECTED_SUB: Color = Color::rgba(1.0, 1.0, 1.0, 0.78);

/// A faint fill that reads on both dark and light themes (v1 used white @ 6%).
pub fn subtle(t: &Theme, alpha: f32) -> Color {
    if t.is_light {
        Color::rgba(0.0, 0.0, 0.0, alpha * 0.8)
    } else {
        Color::rgba(1.0, 1.0, 1.0, alpha)
    }
}

/// Panel-row colour for a non-normal [`Tone`] (v1's usage warning / critical colours).
/// `Tone::Normal` rows use the theme accent instead.
pub fn tone_color(tone: Tone) -> Color {
    match tone {
        Tone::Danger => CRITICAL,
        Tone::Warning => WARNING,
        Tone::Normal => HEALTHY,
    }
}

/// Opaque version of a translucent colour over `base`.
pub fn over(c: Color, base: Color) -> Color {
    let a = c.a;
    Color::rgba(
        c.r * a + base.r * (1.0 - a),
        c.g * a + base.g * (1.0 - a),
        c.b * a + base.b * (1.0 - a),
        1.0,
    )
}
