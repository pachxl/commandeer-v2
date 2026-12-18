//! Windows dark/light mode (HKCU Personalize + `WM_SETTINGCHANGE`).

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, LPARAM, WPARAM};
use windows::Win32::System::Registry::{RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
};

const KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
const APPS: PCWSTR = w!("AppsUseLightTheme");
const SYSTEM: PCWSTR = w!("SystemUsesLightTheme");

/// `Some(true)` = light, `Some(false)` = dark, `None` = value missing/unreadable.
fn read_light(value: PCWSTR) -> Option<bool> {
    let mut data: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            KEY,
            value,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    r.is_ok().then_some(data != 0)
}

/// The current theme of apps and of the shell (taskbar, Start).
/// Missing values mean light (the Windows default).
pub fn current() -> (bool, bool) {
    let apps_dark = read_light(APPS) == Some(false);
    let system_dark = read_light(SYSTEM) == Some(false);
    (apps_dark, system_dark)
}

/// Whether apps use the dark theme (`AppsUseLightTheme` = 0).
pub fn is_dark_mode() -> bool {
    current().0
}

/// `Some(dark)` when apps and shell agree, `None` for a mixed custom setup.
pub fn uniform_mode() -> Option<bool> {
    let (apps, system) = current();
    (apps == system).then_some(apps)
}

/// Switch apps and shell to dark (`true`) or light (`false`) and notify
/// running windows so they repaint.
pub fn set_dark_mode(dark: bool) -> Result<(), String> {
    let value: u32 = if dark { 0 } else { 1 };
    for (name, label) in [(APPS, "AppsUseLightTheme"), (SYSTEM, "SystemUsesLightTheme")] {
        let r = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                KEY,
                name,
                REG_DWORD.0,
                Some(&value as *const u32 as *const _),
                std::mem::size_of::<u32>() as u32,
            )
        };
        if r.is_err() {
            let reason = if r == ERROR_FILE_NOT_FOUND {
                "key not found".to_string()
            } else {
                windows::core::Error::from(r.to_hresult()).message().to_string()
            };
            return Err(format!("could not set {label}: {reason}"));
        }
    }
    unsafe {
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(w!("ImmersiveColorSet").0 as isize),
            SMTO_ABORTIFHUNG,
            100,
            None,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Read-only: the registry read must not panic and agree with itself.
    #[test]
    fn reads_current_mode() {
        let (apps, _) = super::current();
        assert_eq!(super::is_dark_mode(), apps);
    }
}
