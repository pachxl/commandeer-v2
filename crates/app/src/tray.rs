//! Notification-area icon on the host window (`Shell_NotifyIconW`, version 4).

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION,
    NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, GetSystemMetrics,
    LoadIconW, PostMessageW, SetForegroundWindow, SetMenuDefaultItem, TrackPopupMenuEx, HICON, IDI_APPLICATION,
    LR_DEFAULTCOLOR, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, SM_CXSMICON, SM_CYSMICON, TPM_BOTTOMALIGN,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_NULL,
};

const TRAY_ID: u32 = 1;
const ICON_BYTES: &[u8] = include_bytes!("../assets/icon.ico");

/// Menu command ids.
pub const CMD_OPEN: u32 = 1;
pub const CMD_SCREENSHOT: u32 = 2;
pub const CMD_GAME_MODE: u32 = 3;
pub const CMD_SETTINGS: u32 = 4;
pub const CMD_QUIT: u32 = 5;

pub struct Tray {
    hwnd: HWND,
    callback: u32,
    icon: HICON,
    owns_icon: bool,
    pub added: bool,
}

impl Tray {
    pub fn new(hwnd: HWND, callback: u32) -> Tray {
        let (icon, owns_icon) = match small_icon() {
            Some(i) => (i, true),
            None => (unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() }, false),
        };
        Tray {
            hwnd,
            callback,
            icon,
            owns_icon,
            added: false,
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: self.callback,
            hIcon: self.icon,
            ..Default::default()
        };
        let tip: Vec<u16> = "Commandeer".encode_utf16().collect();
        nid.szTip[..tip.len()].copy_from_slice(&tip);
        nid
    }

    /// Add the icon (also after Explorer restarts). Returns success.
    pub fn add(&mut self) -> bool {
        let mut nid = self.data();
        unsafe {
            // After an Explorer restart a stale entry may linger; ignore failure.
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                self.added = false;
                return false;
            }
            nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
        }
        self.added = true;
        true
    }

    pub fn remove(&mut self) {
        if self.added {
            let nid = self.data();
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.added = false;
        }
    }
}

/// Show the tray context menu at the cursor; returns the chosen command (0 = none).
/// Runs a modal loop that dispatches messages: callers must not hold state borrows.
pub fn menu(hwnd: HWND, game_mode: bool) -> u32 {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return 0 };
        let item = |id: u32, text: PCWSTR, checked: bool| {
            let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, flags, id as usize, text);
        };
        item(CMD_OPEN, w!("Open Commandeer"), false);
        item(CMD_SCREENSHOT, w!("Take Screenshot"), false);
        item(CMD_GAME_MODE, w!("Game Mode"), game_mode);
        item(CMD_SETTINGS, w!("Settings"), false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        item(CMD_QUIT, w!("Quit Commandeer"), false);
        let _ = SetMenuDefaultItem(menu, CMD_OPEN, 0);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required so the menu closes when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_NONOTIFY).0,
            pt.x,
            pt.y,
            hwnd,
            None,
        );
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        cmd.0 as u32
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.remove();
        if self.owns_icon {
            unsafe {
                let _ = DestroyIcon(self.icon);
            }
        }
    }
}

/// The app icon at the small-icon size, from the embedded `.ico`.
fn small_icon() -> Option<HICON> {
    let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON)) };
    let image = pick_ico_entry(ICON_BYTES, cx.max(16) as u32)?;
    unsafe { CreateIconFromResourceEx(image, true, 0x0003_0000, cx, cy, LR_DEFAULTCOLOR).ok() }
}

/// The image bytes of the smallest `.ico` entry at least `want` px wide
/// (or the largest one), PNG or DIB — both accepted by `CreateIconFromResourceEx`.
pub fn pick_ico_entry(ico: &[u8], want: u32) -> Option<&[u8]> {
    let u16_at = |o: usize| ico.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |o: usize| ico.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if u16_at(0)? != 0 || u16_at(2)? != 1 {
        return None;
    }
    let count = u16_at(4)? as usize;
    let mut best: Option<(u32, usize, usize)> = None;
    for i in 0..count {
        let e = 6 + 16 * i;
        let w = match *ico.get(e)? {
            0 => 256,
            w => u32::from(w),
        };
        let size = u32_at(e + 8)? as usize;
        let offset = u32_at(e + 12)? as usize;
        if offset.checked_add(size)? > ico.len() {
            continue;
        }
        let better = match best {
            None => true,
            Some((bw, _, _)) => {
                if bw >= want {
                    w >= want && w < bw
                } else {
                    w > bw
                }
            }
        };
        if better {
            best = Some((w, offset, size));
        }
    }
    best.map(|(_, o, s)| &ico[o..o + s])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_right_icon_size() {
        let png = |b: &[u8]| b.starts_with(b"\x89PNG");
        let e16 = pick_ico_entry(ICON_BYTES, 16).unwrap();
        let e20 = pick_ico_entry(ICON_BYTES, 20).unwrap();
        let big = pick_ico_entry(ICON_BYTES, 1000).unwrap();
        assert!(png(e16) && png(e20) && png(big));
        assert!(e16.len() < e20.len(), "16px should be smaller than the 24px pick");
        assert!(big.len() > e20.len());
        assert!(pick_ico_entry(b"nope", 16).is_none());
    }

    #[test]
    fn creates_an_icon_handle() {
        let icon = small_icon().expect("icon");
        unsafe {
            let _ = DestroyIcon(icon);
        }
    }
}
