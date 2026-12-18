//! Global hotkeys: parsing the strings `commandeer_ui::format_hotkey`
//! produces (`Ctrl+Space`, `Alt+Shift+F13`, `Insert`, …; v1's aliases are
//! accepted too) and registering them with `RegisterHotKey` on the host window.
//!
//! Two slots: the palette toggle (`config.active_hotkey()` — the game hotkey
//! while Game Mode is on) and the screenshot hotkey. A slot's replacement is
//! registered before its old binding is released, so a failure (combination
//! taken by another app) keeps the previous binding working; each slot fails
//! independently of the other.

use std::sync::Mutex;

use commandeer_core::Config;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Combo {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    /// Virtual-key code.
    pub vk: u16,
}

impl Combo {
    fn modifiers(self) -> HOT_KEY_MODIFIERS {
        let mut m = MOD_NOREPEAT;
        if self.ctrl {
            m |= MOD_CONTROL;
        }
        if self.alt {
            m |= MOD_ALT;
        }
        if self.shift {
            m |= MOD_SHIFT;
        }
        if self.win {
            m |= MOD_WIN;
        }
        m
    }
}

/// Parse `Mod+Mod+Key` (case-insensitive, spaces allowed around `+`).
pub fn parse(s: &str) -> Result<Combo, String> {
    let parts: Vec<&str> = s.split('+').map(str::trim).filter(|p| !p.is_empty()).collect();
    let Some((key, mods)) = parts.split_last() else {
        return Err("empty hotkey".into());
    };
    let mut combo = Combo {
        vk: key_code(key).ok_or_else(|| format!("unknown key \"{key}\""))?,
        ..Default::default()
    };
    for m in mods {
        match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => combo.ctrl = true,
            "alt" => combo.alt = true,
            "shift" => combo.shift = true,
            "win" | "meta" | "cmd" | "super" => combo.win = true,
            _ => return Err(format!("unknown modifier \"{m}\"")),
        }
    }
    Ok(combo)
}

/// Virtual-key code for a key name (the names `format_hotkey` emits plus v1's aliases).
fn key_code(name: &str) -> Option<u16> {
    let lower = name.to_ascii_lowercase();
    let vk = match lower.as_str() {
        "backspace" => 0x08,
        "tab" => 0x09,
        "enter" | "return" => 0x0D,
        "pause" => 0x13,
        "escape" | "esc" => 0x1B,
        "space" => 0x20,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        "end" => 0x23,
        "home" => 0x24,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "printscreen" | "prtsc" | "print" => 0x2C,
        "insert" | "ins" => 0x2D,
        "delete" | "del" => 0x2E,
        "nummultiply" => 0x6A,
        "numadd" => 0x6B,
        "numsubtract" => 0x6D,
        "numdecimal" => 0x6E,
        "numdivide" => 0x6F,
        "semicolon" | ";" => 0xBA,
        "equal" | "=" => 0xBB,
        "comma" | "," => 0xBC,
        "minus" | "-" => 0xBD,
        "period" | "." => 0xBE,
        "slash" | "/" => 0xBF,
        "grave" | "`" => 0xC0,
        "bracketleft" | "[" => 0xDB,
        "backslash" | "\\" => 0xDC,
        "bracketright" | "]" => 0xDD,
        "quote" | "'" => 0xDE,
        _ => {
            let b = lower.as_bytes();
            if b.len() == 1 && (b[0].is_ascii_digit() || b[0].is_ascii_lowercase()) {
                return Some(u16::from(b[0].to_ascii_uppercase()));
            }
            if let Some(n) = lower.strip_prefix("num").and_then(|d| d.parse::<u16>().ok()) {
                return (n <= 9).then_some(0x60 + n);
            }
            if let Some(n) = lower.strip_prefix('f').and_then(|d| d.parse::<u16>().ok()) {
                return (1..=24).contains(&n).then_some(0x6F + n);
            }
            return None;
        }
    };
    Some(vk)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Toggle = 0,
    Screenshot = 1,
}

impl Slot {
    pub const ALL: [Slot; 2] = [Slot::Toggle, Slot::Screenshot];

    fn label(self, cfg: &Config) -> &'static str {
        match self {
            Slot::Toggle if cfg.game_mode => "Game Mode hotkey",
            Slot::Toggle => "Toggle hotkey",
            Slot::Screenshot => "Screenshot hotkey",
        }
    }

    fn desired(self, cfg: &Config) -> String {
        match self {
            Slot::Toggle => cfg.active_hotkey().trim().to_string(),
            Slot::Screenshot => cfg.screenshot_hotkey.trim().to_string(),
        }
    }
}

/// Errors of the last sync per slot, readable from any thread (settings steps).
static STATUS: Mutex<[Option<String>; 2]> = Mutex::new([None, None]);

/// The error the slot's last registration attempt produced, if any.
pub fn slot_error(slot: Slot) -> Option<String> {
    STATUS.lock().unwrap_or_else(|e| e.into_inner())[slot as usize].clone()
}

#[derive(Default)]
struct SlotState {
    /// Registered id + combo.
    active: Option<(i32, Combo, String)>,
    error: Option<String>,
}

/// Owns the registrations. Lives on the thread that owns the host window.
pub struct Hotkeys {
    hwnd: HWND,
    slots: [SlotState; 2],
    next_id: i32,
}

impl Hotkeys {
    pub fn new(hwnd: HWND) -> Self {
        Hotkeys {
            hwnd,
            slots: Default::default(),
            next_id: 1,
        }
    }

    /// Which slot a `WM_HOTKEY` id belongs to.
    pub fn slot_for(&self, id: i32) -> Option<Slot> {
        Slot::ALL
            .into_iter()
            .find(|s| self.slots[*s as usize].active.as_ref().is_some_and(|a| a.0 == id))
    }

    pub fn any_failed(&self) -> bool {
        self.slots.iter().any(|s| s.error.is_some())
    }

    /// Bring the registrations in line with `cfg`. Returns the errors that are
    /// new since the last sync (to toast; repeated failures stay quiet).
    pub fn sync(&mut self, cfg: &Config) -> Vec<String> {
        let desired: Vec<(String, Result<Option<Combo>, String>)> = Slot::ALL
            .iter()
            .map(|s| {
                let text = s.desired(cfg);
                let parsed = if text.is_empty() {
                    Ok(None)
                } else {
                    parse(&text).map(Some)
                };
                (text, parsed)
            })
            .collect();
        // Release a binding the *other* slot now wants (hotkeys being swapped).
        for slot in Slot::ALL {
            let other = 1 - slot as usize;
            let wanted_by_other = desired[other].1.as_ref().ok().copied().flatten();
            let mine = &self.slots[slot as usize].active;
            if let (Some((id, combo, _)), Some(want)) = (mine, wanted_by_other) {
                if *combo == want && desired[slot as usize].1.as_ref().ok().copied().flatten() != Some(want) {
                    unsafe {
                        let _ = UnregisterHotKey(self.hwnd, *id);
                    }
                    self.slots[slot as usize].active = None;
                }
            }
        }
        let mut fresh = Vec::new();
        for slot in Slot::ALL {
            let i = slot as usize;
            let (text, parsed) = &desired[i];
            let label = slot.label(cfg);
            let result = match parsed {
                Err(e) => Err(format!("{label} \"{text}\" is not valid: {e}")),
                Ok(None) => {
                    self.release(slot);
                    Ok(())
                }
                Ok(Some(combo)) => {
                    let clash =
                        slot == Slot::Screenshot && desired[0].1.as_ref().ok().copied().flatten() == Some(*combo);
                    if clash {
                        self.release(slot);
                        Err(format!("{label} {text} is the same as the palette hotkey"))
                    } else {
                        self.register(slot, *combo, text, label)
                    }
                }
            };
            let st = &mut self.slots[i];
            match result {
                Ok(()) => st.error = None,
                Err(e) => {
                    if st.error.as_deref() != Some(e.as_str()) {
                        fresh.push(e.clone());
                    }
                    st.error = Some(e);
                }
            }
        }
        let mut status = STATUS.lock().unwrap_or_else(|e| e.into_inner());
        for slot in Slot::ALL {
            status[slot as usize] = self.slots[slot as usize].error.clone();
        }
        fresh
    }

    fn register(&mut self, slot: Slot, combo: Combo, text: &str, label: &str) -> Result<(), String> {
        if self.slots[slot as usize].active.as_ref().is_some_and(|a| a.1 == combo) {
            return Ok(());
        }
        let id = self.alloc_id();
        let ok = unsafe { RegisterHotKey(self.hwnd, id, combo.modifiers(), u32::from(combo.vk)) };
        if let Err(e) = ok {
            let keep = self.slots[slot as usize]
                .active
                .as_ref()
                .map(|a| format!(" \u{2014} still using {}", a.2))
                .unwrap_or_default();
            crate::log::log!("hotkey: RegisterHotKey({text}) failed: {}", e.message().trim_end());
            // Short: it is shown in the one-line HUD.
            return Err(format!("{label} {text} is in use by another app{keep}"));
        }
        self.release(slot);
        self.slots[slot as usize].active = Some((id, combo, text.to_string()));
        crate::log::log!("hotkey: registered {label} {text}");
        Ok(())
    }

    fn release(&mut self, slot: Slot) {
        if let Some((id, _, _)) = self.slots[slot as usize].active.take() {
            unsafe {
                let _ = UnregisterHotKey(self.hwnd, id);
            }
        }
    }

    fn alloc_id(&mut self) -> i32 {
        let id = self.next_id;
        self.next_id = if self.next_id >= 0xBFFF { 1 } else { self.next_id + 1 };
        id
    }

    pub fn unregister_all(&mut self) {
        for slot in Slot::ALL {
            self.release(slot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use commandeer_ui::{format_hotkey, HotkeyMods};

    fn c(ctrl: bool, alt: bool, shift: bool, win: bool, vk: u16) -> Combo {
        Combo {
            ctrl,
            alt,
            shift,
            win,
            vk,
        }
    }

    #[test]
    fn parses_common_hotkeys() {
        assert_eq!(parse("Ctrl+Space").unwrap(), c(true, false, false, false, 0x20));
        assert_eq!(parse("Alt+Space").unwrap(), c(false, true, false, false, 0x20));
        assert_eq!(parse("Insert").unwrap(), c(false, false, false, false, 0x2D));
        assert_eq!(parse("Ctrl+Shift+T").unwrap(), c(true, false, true, false, 0x54));
        assert_eq!(parse("ctrl + shift + f13").unwrap(), c(true, false, true, false, 0x7C));
        assert_eq!(parse("ALT+SHIFT+F1").unwrap(), c(false, true, true, false, 0x70));
        assert_eq!(parse("Shift+Win+S").unwrap(), c(false, false, true, true, 0x53));
        assert_eq!(parse("Cmd+Comma").unwrap(), c(false, false, false, true, 0xBC));
        assert_eq!(parse("Control+-").unwrap(), c(true, false, false, false, 0xBD));
        assert_eq!(parse("Ctrl+Num5").unwrap(), c(true, false, false, false, 0x65));
        assert_eq!(parse("PrtSc").unwrap(), c(false, false, false, false, 0x2C));
    }

    #[test]
    fn rejects_invalid_hotkeys() {
        assert!(parse("").is_err());
        assert!(parse("  +  ").is_err());
        assert!(parse("Foo+Bar").is_err());
        assert!(parse("Ctrl+Foo").is_err());
        assert!(parse("Hyper+A").is_err());
        assert!(parse("F25").is_err());
        assert!(parse("Num10").is_err());
    }

    #[test]
    fn round_trips_every_formatted_hotkey() {
        let mut checked = 0;
        for vk in 0u16..=0xFF {
            for bits in 0u8..16 {
                let mods = HotkeyMods {
                    ctrl: bits & 1 != 0,
                    alt: bits & 2 != 0,
                    shift: bits & 4 != 0,
                    win: bits & 8 != 0,
                };
                let Some(text) = format_hotkey(vk, mods) else { continue };
                let parsed = parse(&text).unwrap_or_else(|e| panic!("{text}: {e}"));
                assert_eq!(
                    parsed,
                    c(mods.ctrl, mods.alt, mods.shift, mods.win, vk),
                    "{text} did not round-trip"
                );
                checked += 1;
            }
        }
        assert!(checked > 1000, "only {checked} combos formatted");
    }
}
