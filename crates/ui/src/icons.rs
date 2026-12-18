//! Built-in icon names → glyphs of the "Segoe Fluent Icons" font (fallback
//! "Segoe MDL2 Assets", which shares these code points).

/// Generic glyph for unknown names (a small "app" tile).
pub const GENERIC: char = '\u{ECAA}';
/// Magnifier shown in the search box.
pub const SEARCH: char = '\u{E721}';
pub const CHEVRON_RIGHT: char = '\u{E76C}';
pub const CHEVRON_DOWN: char = '\u{E70D}';
pub const CHECK: char = '\u{E73E}';
pub const VOLUME: char = '\u{E767}';
pub const MUTE: char = '\u{E74F}';
pub const ERROR: char = '\u{EA39}';
pub const INFO: char = '\u{E946}';
pub const SUCCESS: char = '\u{E930}';

/// Glyph for a built-in icon name (see `commandeer_core::ICON_NAMES`).
pub fn glyph(name: &str) -> char {
    let cp = match name {
        "app" => 0xECAA,           // AppIconDefault
        "arrow-left" => 0xE72B,    // Back
        "bolt" => 0xE945,          // LightningBolt
        "brush" => 0xE771,         // Personalize
        "camera" => 0xE722,        // Camera
        "chart" => 0xE9D2,         // AreaChart
        "check" => 0xE73E,         // CheckMark
        "chevron-right" => 0xE76C, // ChevronRight
        "clock" => 0xE823,         // Recent
        "code" => 0xE943,          // Code
        "copy" => 0xE8C8,          // Copy
        "cpu" => 0xE950,           // Processing (chip)
        "eye" => 0xE890,           // View
        "file" => 0xE8A5,          // Document
        "folder" => 0xE8B7,        // Folder
        "gamepad" => 0xE7FC,       // Game
        "gear" | "settings" => 0xE713,
        "globe" => 0xE774,
        "keyboard" => 0xE765, // KeyboardClassic
        "kill" => 0xE8F8,     // Blocked
        "link" => 0xE71B,
        "list" => 0xE8FD, // BulletedList
        "lock" => 0xE72E,
        "memory" => 0xEEA0, // (RAM stick)
        "moon" => 0xE708,   // QuietHours
        "mute" => 0xE74F,
        "note" => 0xE70B,    // QuickNote
        "palette" => 0xE790, // Color
        "plus" => 0xE710,    // Add
        "power" => 0xE7E8,   // PowerButton
        "refresh" => 0xE72C,
        "scale" => 0xE740,      // FullScreen
        "screenshot" => 0xF7ED, // Screen snip
        "script" => 0xE756,     // CommandPrompt
        "sparkle" => 0xE734,    // FavoriteStar
        "speaker" => 0xE7F5,    // Speakers
        "sun" => 0xE706,        // Brightness
        "terminal" => 0xE756,   // CommandPrompt
        "trash" => 0xE74D,      // Delete
        "update" => 0xE777,     // UpdateRestore
        "volume" => 0xE767,
        "warning" => 0xE7BA,
        "window" => 0xE737, // window frame
        "x" => 0xE711,      // Cancel
        "search" => 0xE721,
        _ => return GENERIC,
    };
    char::from_u32(cp).unwrap_or(GENERIC)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_core_name_is_mapped() {
        for name in commandeer_core::ICON_NAMES {
            // "app" legitimately maps to the generic glyph; everything else must be specific.
            if *name != "app" {
                assert_ne!(glyph(name), GENERIC, "{name} unmapped");
            }
        }
        assert_eq!(glyph("definitely-unknown"), GENERIC);
    }
}
