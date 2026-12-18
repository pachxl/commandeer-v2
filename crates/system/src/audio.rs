//! Core Audio (WASAPI endpoint + session) access.
//!
//! Every public function initialises COM on the calling thread for the
//! duration of the call ([`with_com`]) and re-resolves devices/sessions instead
//! of caching interfaces: devices come and go (headphones, Bluetooth), the
//! callbacks run on arbitrary worker threads, and activation is sub-millisecond.

use std::collections::HashMap;

use windows::core::{Interface, HSTRING, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eMultimedia, eRender, AudioSessionStateActive, AudioSessionStateExpired, IAudioSessionControl2,
    IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};

use crate::process;

/// An active audio output (render) device.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioDevice {
    /// Core Audio endpoint id; pass back to [`get_volume`] / [`set_volume`].
    pub id: String,
    /// Friendly name, e.g. "Speakers (Realtek High Definition Audio)".
    pub name: String,
    pub is_default: bool,
}

/// One application audio session on the default output device.
///
/// `id` is the Core Audio session *instance* identifier, not a pid: apps can
/// recreate sessions without restarting, and a row must keep controlling the
/// exact session it lists.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioSession {
    pub id: String,
    pub name: String,
    /// 0.0..=1.0
    pub volume: f32,
    pub muted: bool,
    /// Currently playing (vs. inactive but not yet expired).
    pub active: bool,
    pub system_sounds: bool,
    pub pid: u32,
    pub exe_path: Option<String>,
}

fn err(e: windows::core::Error) -> String {
    e.message().to_string().trim().to_string() + &format!(" ({:#010x})", e.code().0)
}

/// Run `f` with COM initialised on this thread, balancing the init.
///
/// `f` must not leak COM interfaces out (return plain data), since COM may be
/// torn down when this returns. If the thread already has an STA apartment
/// (`RPC_E_CHANGED_MODE`) Core Audio still works there, so `f` runs anyway.
pub fn with_com<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let result = f();
    if hr.is_ok() {
        unsafe { CoUninitialize() };
    }
    result
}

/// Core Audio allocates strings with CoTaskMemAlloc: copy out and free.
fn take_com_string(value: PWSTR) -> String {
    if value.is_null() {
        return String::new();
    }
    unsafe {
        let text = value.to_string().unwrap_or_default();
        CoTaskMemFree(Some(value.as_ptr() as *const _));
        text
    }
}

fn enumerator() -> Result<IMMDeviceEnumerator, String> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(err) }
}

fn device(en: &IMMDeviceEnumerator, id: Option<&str>) -> Result<IMMDevice, String> {
    unsafe {
        match id {
            Some(id) => en
                .GetDevice(&HSTRING::from(id))
                .map_err(|_| "That audio device is no longer available".to_string()),
            None => en
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .map_err(|_| "No default audio output device".to_string()),
        }
    }
}

fn device_id(device: &IMMDevice) -> Result<String, String> {
    unsafe { device.GetId().map(take_com_string).map_err(err) }
}

fn endpoint(id: Option<&str>) -> Result<IAudioEndpointVolume, String> {
    let en = enumerator()?;
    unsafe { device(&en, id)?.Activate(CLSCTX_ALL, None).map_err(err) }
}

fn session_manager() -> Result<IAudioSessionManager2, String> {
    let en = enumerator()?;
    unsafe { device(&en, None)?.Activate(CLSCTX_ALL, None).map_err(err) }
}

/// Active output devices, default first, then by name.
pub fn list_devices() -> Result<Vec<AudioDevice>, String> {
    with_com(|| unsafe {
        let en = enumerator()?;
        let default_id = en
            .GetDefaultAudioEndpoint(eRender, eMultimedia)
            .ok()
            .and_then(|d| device_id(&d).ok());
        let collection = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).map_err(err)?;
        let count = collection.GetCount().map_err(err)?;
        let mut devices = Vec::with_capacity(count as usize);
        for i in 0..count {
            // A device can vanish mid-enumeration.
            let Ok(dev) = collection.Item(i) else { continue };
            let Ok(id) = device_id(&dev) else { continue };
            let name = dev
                .OpenPropertyStore(STGM_READ)
                .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName))
                .map(|v| v.to_string())
                .ok()
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| id.clone());
            devices.push(AudioDevice {
                is_default: default_id.as_deref() == Some(id.as_str()),
                id,
                name,
            });
        }
        sort_devices(&mut devices);
        Ok(devices)
    })
}

/// Default first, then alphabetical.
pub fn sort_devices(devices: &mut [AudioDevice]) {
    devices.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

/// Master volume (0.0..=1.0) of a device (`None` = default output).
pub fn get_volume(device: Option<&str>) -> Result<f32, String> {
    with_com(|| unsafe { endpoint(device)?.GetMasterVolumeLevelScalar().map_err(err) })
}

/// Set a device's master volume (clamped to 0.0..=1.0).
pub fn set_volume(device: Option<&str>, level: f32) -> Result<(), String> {
    with_com(|| unsafe {
        endpoint(device)?
            .SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null())
            .map_err(err)
    })
}

/// Mute state of a device (`None` = default output).
pub fn get_mute(device: Option<&str>) -> Result<bool, String> {
    with_com(|| unsafe { Ok(endpoint(device)?.GetMute().map_err(err)?.as_bool()) })
}

/// Volume and mute state in one activation.
pub fn get_state(device: Option<&str>) -> Result<(f32, bool), String> {
    with_com(|| unsafe {
        let ep = endpoint(device)?;
        Ok((
            ep.GetMasterVolumeLevelScalar().map_err(err)?,
            ep.GetMute().map_err(err)?.as_bool(),
        ))
    })
}

/// Toggle a device's mute; returns the new state (`true` = muted).
pub fn toggle_mute(device: Option<&str>) -> Result<bool, String> {
    with_com(|| unsafe {
        let ep = endpoint(device)?;
        let muted = ep.GetMute().map_err(err)?.as_bool();
        ep.SetMute(!muted, std::ptr::null()).map_err(err)?;
        Ok(!muted)
    })
}

fn sessions_controls() -> Result<Vec<IAudioSessionControl2>, String> {
    unsafe {
        let en = session_manager()?.GetSessionEnumerator().map_err(err)?;
        let count = en.GetCount().map_err(err)?;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            if let Ok(c) = en.GetSession(i).and_then(|c| c.cast::<IAudioSessionControl2>()) {
                out.push(c);
            }
        }
        Ok(out)
    }
}

fn find_session(id: &str) -> Result<ISimpleAudioVolume, String> {
    for control in sessions_controls()? {
        let sid = unsafe { control.GetSessionInstanceIdentifier().map(take_com_string) };
        if sid.as_deref() == Ok(id) {
            return control.cast::<ISimpleAudioVolume>().map_err(err);
        }
    }
    Err("That application's audio session is no longer active".to_string())
}

/// Non-expired application sessions on the default output, sorted like the
/// v1 mixer (playing first, then by name).
pub fn list_sessions() -> Result<Vec<AudioSession>, String> {
    let procs: HashMap<u32, process::ProcessInfo> = process::snapshot().into_iter().map(|p| (p.pid, p)).collect();
    let mut result = with_com(|| {
        let mut result = Vec::new();
        for control in sessions_controls()? {
            unsafe {
                let Ok(state) = control.GetState() else { continue };
                if state == AudioSessionStateExpired {
                    continue;
                }
                let Ok(volume) = control.cast::<ISimpleAudioVolume>() else {
                    continue;
                };
                let Ok(id) = control.GetSessionInstanceIdentifier().map(take_com_string) else {
                    continue;
                };
                let pid = control.GetProcessId().unwrap_or(0);
                // IsSystemSoundsSession returns S_OK (0) for the system sounds session.
                let system_sounds = control.IsSystemSoundsSession().0 == 0;
                let display_name = control.GetDisplayName().map(take_com_string).unwrap_or_default();
                let proc = procs.get(&pid);
                result.push(AudioSession {
                    name: session_name(system_sounds, proc.map(|p| p.name.as_str()), &display_name, pid),
                    id,
                    volume: volume.GetMasterVolume().unwrap_or(0.0).clamp(0.0, 1.0),
                    muted: volume.GetMute().map(|m| m.as_bool()).unwrap_or(false),
                    active: state == AudioSessionStateActive,
                    system_sounds,
                    pid,
                    exe_path: proc.and_then(|p| p.exe_path.clone()),
                });
            }
        }
        Ok(result)
    })?;
    sort_sessions(&mut result);
    Ok(result)
}

/// Display name like v1: "System Sounds", else the process name without
/// `.exe`, else the session's display name, else "Audio session <pid>".
pub fn session_name(system_sounds: bool, process_name: Option<&str>, display_name: &str, pid: u32) -> String {
    if system_sounds {
        return "System Sounds".to_string();
    }
    let trimmed = process_name.map(strip_exe).filter(|n| !n.is_empty());
    if let Some(n) = trimmed {
        return n.to_string();
    }
    // Display names may be resource references ("@%SystemRoot%\..."); skip those.
    if !display_name.is_empty() && !display_name.starts_with('@') {
        return display_name.to_string();
    }
    format!("Audio session {pid}")
}

fn strip_exe(name: &str) -> &str {
    if name.len() > 4 && name[name.len() - 4..].eq_ignore_ascii_case(".exe") {
        &name[..name.len() - 4]
    } else {
        name
    }
}

/// Playing sessions first, then case-insensitive name, then id (stable order).
pub fn sort_sessions(sessions: &mut [AudioSession]) {
    sessions.sort_by(|a, b| {
        b.active
            .cmp(&a.active)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// Set one session's volume (clamped to 0.0..=1.0).
pub fn set_session_volume(id: &str, level: f32) -> Result<(), String> {
    with_com(|| unsafe {
        find_session(id)?
            .SetMasterVolume(level.clamp(0.0, 1.0), std::ptr::null())
            .map_err(err)
    })
}

/// Toggle one session's mute; returns the new state.
pub fn toggle_session_mute(id: &str) -> Result<bool, String> {
    with_com(|| unsafe {
        let v = find_session(id)?;
        let muted = v.GetMute().map_err(err)?.as_bool();
        v.SetMute(!muted, std::ptr::null()).map_err(err)?;
        Ok(!muted)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, name: &str, active: bool) -> AudioSession {
        AudioSession {
            id: id.into(),
            name: name.into(),
            volume: 1.0,
            muted: false,
            active,
            system_sounds: false,
            pid: 1,
            exe_path: None,
        }
    }

    #[test]
    fn session_names() {
        assert_eq!(session_name(true, Some("x.exe"), "", 0), "System Sounds");
        assert_eq!(session_name(false, Some("Spotify.exe"), "", 5), "Spotify");
        assert_eq!(session_name(false, Some("Spotify.EXE"), "", 5), "Spotify");
        assert_eq!(session_name(false, None, "Game", 5), "Game");
        assert_eq!(
            session_name(false, None, "@%SystemRoot%\\x.dll,-1", 5),
            "Audio session 5"
        );
        assert_eq!(session_name(false, Some(""), "", 7), "Audio session 7");
        assert_eq!(session_name(false, Some(".exe"), "", 7), ".exe");
    }

    #[test]
    fn sessions_sorted_active_then_name() {
        let mut s = vec![
            session("3", "zeta", false),
            session("2", "Beta", true),
            session("1", "alpha", false),
            session("0", "beta", true),
        ];
        sort_sessions(&mut s);
        let ids: Vec<_> = s.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["0", "2", "1", "3"]);
    }

    #[test]
    fn devices_sorted_default_first() {
        let d = |n: &str, def| AudioDevice {
            id: n.into(),
            name: n.into(),
            is_default: def,
        };
        let mut v = vec![d("b", false), d("Z", true), d("a", false)];
        sort_devices(&mut v);
        let names: Vec<_> = v.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["Z", "a", "b"]);
    }

    /// Read-only: enumerate devices and sessions, read volumes. Never writes.
    #[test]
    fn smoke_read_devices_and_sessions() {
        let devices = list_devices().expect("list_devices");
        if devices.is_empty() {
            eprintln!("no active output devices; skipping");
            return;
        }
        assert!(devices.iter().filter(|d| d.is_default).count() <= 1);
        for d in &devices {
            let (v, _) = get_state(Some(&d.id)).expect("get_state");
            assert!((0.0..=1.0).contains(&v));
        }
        for s in list_sessions().expect("list_sessions") {
            assert!((0.0..=1.0).contains(&s.volume));
            assert!(!s.id.is_empty());
        }
    }
}
