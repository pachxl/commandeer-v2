//! Per-user registry integration: the `commandeer://` URL protocol and the
//! start-at-login `Run` value. Everything lives under HKCU; nothing needs
//! elevation.

use std::path::Path;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
};

pub const PROTOCOL_KEY: &str = r"Software\Classes\commandeer";
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Same value as v1's `commandeer` (value names are case-insensitive), so v2
/// replaces rather than duplicates v1's entry.
const RUN_VALUE: &str = "Commandeer";

fn err(what: &str, code: WIN32_ERROR) -> String {
    format!("{what}: {}", windows::core::Error::from(code.to_hresult()).message())
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn open(path: &str, write: bool) -> Result<Option<Key>, String> {
    let mut hkey = HKEY::default();
    let access = if write {
        KEY_SET_VALUE | KEY_QUERY_VALUE
    } else {
        KEY_QUERY_VALUE
    };
    let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(path), 0, access, &mut hkey) };
    if r == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if r != ERROR_SUCCESS {
        return Err(err(path, r));
    }
    Ok(Some(Key(hkey)))
}

fn create(path: &str) -> Result<Key, String> {
    let mut hkey = HKEY::default();
    let r = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(path),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE | KEY_QUERY_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    if r != ERROR_SUCCESS {
        return Err(err(path, r));
    }
    Ok(Key(hkey))
}

/// A REG_SZ value (`""` = the key's default value), `None` if missing.
pub fn read_string(path: &str, name: &str) -> Option<String> {
    let key = open(path, false).ok()??;
    let name = HSTRING::from(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut len = 0u32;
    unsafe {
        if RegQueryValueExW(key.0, &name, None, Some(&mut ty), None, Some(&mut len)) != ERROR_SUCCESS {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2) + 1];
        let mut len = (buf.len() * 2) as u32;
        if RegQueryValueExW(
            key.0,
            &name,
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut len),
        ) != ERROR_SUCCESS
        {
            return None;
        }
        buf.truncate(len as usize / 2);
        while buf.last() == Some(&0) {
            buf.pop();
        }
        Some(String::from_utf16_lossy(&buf))
    }
}

fn write_string(path: &str, name: &str, value: &str) -> Result<(), String> {
    let key = create(path)?;
    let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    let r = unsafe { RegSetValueExW(key.0, &HSTRING::from(name), 0, REG_SZ, Some(bytes)) };
    if r != ERROR_SUCCESS {
        return Err(err(path, r));
    }
    Ok(())
}

fn exe_path() -> Result<String, String> {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|e| format!("current exe: {e}"))
}

/// Command line the protocol handler runs for `exe`.
pub fn protocol_command(exe: &str) -> String {
    format!("\"{exe}\" \"%1\"")
}

/// Point `commandeer://` at this exe. Only writes when the registered command
/// differs. Returns whether anything was written.
pub fn register_url_protocol() -> Result<bool, String> {
    let exe = exe_path()?;
    let command = protocol_command(&exe);
    let command_key = format!(r"{PROTOCOL_KEY}\shell\open\command");
    let current = read_string(&command_key, "");
    let has_marker = read_string(PROTOCOL_KEY, "URL Protocol").is_some();
    if current.as_deref() == Some(command.as_str()) && has_marker {
        return Ok(false);
    }
    write_string(PROTOCOL_KEY, "", "URL:Commandeer Protocol")?;
    write_string(PROTOCOL_KEY, "URL Protocol", "")?;
    write_string(&format!(r"{PROTOCOL_KEY}\DefaultIcon"), "", &format!("\"{exe}\",0"))?;
    write_string(&command_key, "", &command)?;
    Ok(true)
}

/// The `Run` command line for start at login.
pub fn autostart_command(exe: &str) -> String {
    format!("\"{exe}\" --autostart")
}

/// Whether the `Run` value points at this exe.
pub fn autostart_enabled() -> bool {
    let Ok(exe) = exe_path() else { return false };
    read_string(RUN_KEY, RUN_VALUE).is_some_and(|v| refers_to(&v, Path::new(&exe)))
}

fn refers_to(command: &str, exe: &Path) -> bool {
    let cmd = command.trim();
    let path = match cmd.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or(""),
        None => cmd.split(" --").next().unwrap_or(cmd).trim(),
    };
    Path::new(path).as_os_str().eq_ignore_ascii_case(exe.as_os_str())
}

/// Add or remove the start-at-login `Run` value.
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    if enabled {
        write_string(RUN_KEY, RUN_VALUE, &autostart_command(&exe_path()?))
    } else {
        let Some(key) = open(RUN_KEY, true)? else { return Ok(()) };
        let r = unsafe { RegDeleteValueW(key.0, &HSTRING::from(RUN_VALUE)) };
        if r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(err(RUN_KEY, r))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_lines() {
        assert_eq!(
            protocol_command(r"C:\a b\commandeer.exe"),
            r#""C:\a b\commandeer.exe" "%1""#
        );
        assert_eq!(autostart_command(r"C:\x.exe"), r#""C:\x.exe" --autostart"#);
    }

    #[test]
    fn run_value_matching() {
        let exe = Path::new(r"C:\Apps\Commandeer\commandeer.exe");
        assert!(refers_to(r#""C:\Apps\Commandeer\commandeer.exe" --autostart"#, exe));
        assert!(refers_to(r"c:\apps\commandeer\COMMANDEER.exe ", exe));
        assert!(!refers_to(r"C:\dev\commandeer\bin\commandeer.exe ", exe));
    }

    #[test]
    fn reads_a_well_known_value() {
        // Read-only: HKCU\Environment exists for every user.
        assert!(read_string("Environment", "definitely-not-a-value-name").is_none());
        assert!(read_string(r"Software\definitely\missing\key", "").is_none());
    }
}
