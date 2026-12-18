//! Single instance: a named mutex decides who is first; later launches send
//! their arguments to the first instance's host window (`WM_COPYDATA`) and exit.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_COPYDATA,
};

/// Class name of the first instance's hidden host window.
pub const HOST_CLASS: PCWSTR = w!("Commandeer.v2.Host");
const MUTEX_NAME: PCWSTR = w!("Local\\Commandeer.v2.SingleInstance");
/// `COPYDATASTRUCT::dwData` tag for forwarded arguments ('CMDR').
pub const COPYDATA_ARGS: usize = 0x434D_4452;

/// Held for the lifetime of the first instance.
pub struct InstanceGuard(HANDLE);

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// `Some` if this is the first instance.
pub fn acquire() -> Option<InstanceGuard> {
    unsafe {
        let handle = CreateMutexW(None, false, MUTEX_NAME).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return None;
        }
        Some(InstanceGuard(handle))
    }
}

/// Encode arguments for `WM_COPYDATA` (a JSON array of strings).
pub fn encode_args(args: &[String]) -> Vec<u8> {
    serde_json::to_vec(args).unwrap_or_default()
}

pub fn decode_args(bytes: &[u8]) -> Option<Vec<String>> {
    serde_json::from_slice(bytes).ok()
}

/// Send `args` to the running instance. Waits up to ~5 s for its host window
/// (it may still be starting).
pub fn forward(args: &[String]) -> Result<(), String> {
    let hwnd = find_host().ok_or("the running instance has no host window")?;
    unsafe {
        // Let the first instance take the foreground (we own it as the launched process).
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        let payload = encode_args(args);
        let cds = COPYDATASTRUCT {
            dwData: COPYDATA_ARGS,
            cbData: payload.len() as u32,
            lpData: payload.as_ptr() as *mut _,
        };
        let mut result = 0usize;
        let sent = SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const _ as isize),
            SMTO_ABORTIFHUNG,
            5000,
            Some(&mut result),
        );
        if sent.0 == 0 {
            return Err("the running instance did not respond".into());
        }
    }
    Ok(())
}

fn find_host() -> Option<HWND> {
    for _ in 0..50 {
        if let Ok(h) = unsafe { FindWindowW(HOST_CLASS, PCWSTR::null()) } {
            if !h.0.is_null() {
                return Some(h);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_round_trip() {
        let args = vec!["commandeer://command/a%3Ab".to_string(), "--x \"quoted\" ✓".to_string()];
        assert_eq!(decode_args(&encode_args(&args)).unwrap(), args);
        assert_eq!(decode_args(&encode_args(&[])).unwrap(), Vec::<String>::new());
        assert!(decode_args(b"not json").is_none());
    }
}
