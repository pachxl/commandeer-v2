//! Well-known directories. All are created on first use.

use std::path::PathBuf;

const APP_DIR: &str = "Commandeer";

fn env_dir(var: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

fn ensure(p: PathBuf) -> PathBuf {
    let _ = std::fs::create_dir_all(&p);
    p
}

/// Roaming data: `%APPDATA%\Commandeer` — config.json, notes.json, themes\, frecency.json.
pub fn data_dir() -> PathBuf {
    ensure(env_dir("APPDATA").join(APP_DIR))
}

/// Local cache: `%LOCALAPPDATA%\CommandeerCache` — usage caches, logs, updates. (Not
/// `%LOCALAPPDATA%\Commandeer`: that is v1's install folder and its uninstaller owns it.)
pub fn cache_dir() -> PathBuf {
    ensure(env_dir("LOCALAPPDATA").join("CommandeerCache"))
}

/// User themes: `<data>\themes\*.json`.
pub fn themes_dir() -> PathBuf {
    ensure(data_dir().join("themes"))
}

/// Default scripts directory: `%USERPROFILE%\commandeer\scripts` (same as v1).
pub fn default_scripts_dir() -> PathBuf {
    env_dir("USERPROFILE").join("commandeer").join("scripts")
}

/// `%USERPROFILE%\Pictures\Screenshots`.
pub fn screenshots_dir() -> PathBuf {
    ensure(env_dir("USERPROFILE").join("Pictures").join("Screenshots"))
}

/// Read a JSON file from the data dir, returning `T::default()` if missing or invalid.
pub fn read_json<T: serde::de::DeserializeOwned + Default>(name: &str) -> T {
    std::fs::read(data_dir().join(name))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Atomically write a JSON file to the data dir (write temp + rename).
pub fn write_json<T: serde::Serialize>(name: &str, value: &T) -> std::io::Result<()> {
    let path = data_dir().join(name);
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, &path)
}
