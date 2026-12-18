//! Hotkey capture formatting: virtual-key + modifiers → `Ctrl+Shift+Space`.
//!
//! Key names match what v1's `parse_shortcut` accepts (Space, Insert, F13,
//! Comma, …) so captured strings round-trip through the app's parser.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

impl Mods {
    pub fn any(self) -> bool {
        self.ctrl || self.alt || self.shift || self.win
    }

    /// Modifier prefix as typed so far, e.g. `Ctrl+Shift+` (for the live hint).
    pub fn prefix(self) -> String {
        let mut s = String::new();
        for (on, name) in [
            (self.ctrl, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
            (self.win, "Win"),
        ] {
            if on {
                s.push_str(name);
                s.push('+');
            }
        }
        s
    }
}

/// True for the modifier keys themselves (they never commit a capture).
pub fn is_modifier(vk: u16) -> bool {
    matches!(
        vk,
        0x10 | 0x11 | 0x12 // SHIFT, CONTROL, MENU
            | 0xA0
            ..=0xA5 // L/R SHIFT, CONTROL, MENU
            | 0x5B | 0x5C // LWIN, RWIN
    )
}

/// Name of a non-modifier key, or `None` for keys a hotkey can't use.
pub fn key_name(vk: u16) -> Option<String> {
    let s = match vk {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x13 => "Pause",
        0x1B => "Escape",
        0x20 => "Space",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2C => "PrintScreen",
        0x2D => "Insert",
        0x2E => "Delete",
        0x30..=0x39 | 0x41..=0x5A => return Some(char::from(vk as u8).to_string()),
        0x60..=0x69 => return Some(format!("Num{}", vk - 0x60)),
        0x6A => "NumMultiply",
        0x6B => "NumAdd",
        0x6D => "NumSubtract",
        0x6E => "NumDecimal",
        0x6F => "NumDivide",
        0x70..=0x87 => return Some(format!("F{}", vk - 0x6F)),
        0xBA => "Semicolon",
        0xBB => "Equal",
        0xBC => "Comma",
        0xBD => "Minus",
        0xBE => "Period",
        0xBF => "Slash",
        0xC0 => "Grave",
        0xDB => "BracketLeft",
        0xDC => "Backslash",
        0xDD => "BracketRight",
        0xDE => "Quote",
        _ => return None,
    };
    Some(s.to_string())
}

/// Format a full combination, e.g. `(VK_SPACE, ctrl+shift)` → `Ctrl+Shift+Space`.
/// `None` for modifier-only presses and unnamed keys.
pub fn format_hotkey(vk: u16, mods: Mods) -> Option<String> {
    if is_modifier(vk) {
        return None;
    }
    let key = key_name(vk)?;
    Some(format!("{}{}", mods.prefix(), key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(ctrl: bool, alt: bool, shift: bool) -> Mods {
        Mods {
            ctrl,
            alt,
            shift,
            win: false,
        }
    }

    #[test]
    fn formats_common_combos() {
        assert_eq!(format_hotkey(0x20, m(true, false, true)).unwrap(), "Ctrl+Shift+Space");
        assert_eq!(format_hotkey(0x20, m(false, true, false)).unwrap(), "Alt+Space");
        assert_eq!(format_hotkey(0x2D, Mods::default()).unwrap(), "Insert");
        assert_eq!(format_hotkey(0x7C, Mods::default()).unwrap(), "F13");
        assert_eq!(format_hotkey(0x41, m(true, true, false)).unwrap(), "Ctrl+Alt+A");
        assert_eq!(format_hotkey(0x35, m(true, false, false)).unwrap(), "Ctrl+5");
        assert_eq!(format_hotkey(0xBC, m(true, false, false)).unwrap(), "Ctrl+Comma");
        let win = Mods {
            win: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(format_hotkey(0x53, win).unwrap(), "Shift+Win+S");
    }

    #[test]
    fn modifiers_alone_do_not_commit() {
        for vk in [0x10, 0x11, 0x12, 0xA0, 0xA3, 0xA5, 0x5B] {
            assert!(format_hotkey(vk, m(true, false, false)).is_none(), "{vk:#x}");
        }
        assert!(format_hotkey(0xFF, Mods::default()).is_none());
    }

    #[test]
    fn modifier_prefix() {
        assert_eq!(m(true, false, true).prefix(), "Ctrl+Shift+");
        assert_eq!(Mods::default().prefix(), "");
        assert!(!Mods::default().any());
    }
}
