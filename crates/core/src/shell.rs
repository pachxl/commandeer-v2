//! Small Win32 helpers shared by feature crates.

use std::path::Path;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    SetWindowPos, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_SHOWNORMAL,
};

const CF_UNICODETEXT: u32 = 13;

/// Put plain text on the clipboard.
pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        // The clipboard may be briefly held by another process; retry a few times.
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(HWND::default()).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        if !opened {
            return Err("clipboard is busy".into());
        }
        let result = (|| {
            EmptyClipboard().map_err(|e| e.to_string())?;
            let bytes = wide.len() * 2;
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(|e| e.to_string())?;
            let ptr = GlobalLock(mem) as *mut u16;
            if ptr.is_null() {
                return Err("GlobalLock failed".to_string());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(mem);
            SetClipboardData(CF_UNICODETEXT, HANDLE(mem.0)).map_err(|e| e.to_string())?;
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

/// Show one of our own windows (keeping its position, size and z-order).
///
/// Use this instead of `ShowWindow`: a process's first `ShowWindow` call may
/// be replaced by the launcher's `STARTUPINFO.wShowWindow` (hidden when
/// started hidden, minimized from a "Run: Minimized" shortcut), which would
/// swallow whichever window happens to be shown first.
pub fn show_window(hwnd: HWND, activate: bool) {
    let mut flags = SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER;
    if !activate {
        flags |= SWP_NOACTIVATE;
    }
    unsafe {
        let _ = SetWindowPos(hwnd, HWND::default(), 0, 0, 0, 0, flags);
    }
}

/// Hide one of our own windows (see [`show_window`] for why not `ShowWindow`).
pub fn hide_window(hwnd: HWND) {
    let flags = SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE;
    unsafe {
        let _ = SetWindowPos(hwnd, HWND::default(), 0, 0, 0, 0, flags);
    }
}

/// Open a file, folder or URL with its default handler (ShellExecute "open").
pub fn open(target: impl AsRef<Path>) -> Result<(), String> {
    let target = HSTRING::from(target.as_ref().as_os_str());
    let r = unsafe {
        ShellExecuteW(
            HWND::default(),
            &HSTRING::from("open"),
            &target,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if r.0 as isize > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecute failed ({})", r.0 as isize))
    }
}
