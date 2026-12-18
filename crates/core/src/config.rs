//! `<data>\config.json` and a thread-safe store with change notifications.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};

use crate::paths;

pub const DEFAULT_HOTKEY: &str = "Ctrl+Space";
pub const DEFAULT_GAME_HOTKEY: &str = "Alt+Space";
pub const DEFAULT_SCREENSHOT_HOTKEY: &str = "Insert";
pub const DEFAULT_THEME: &str = "Tokyo Night";

/// Panel ids used in [`Config::panels`].
pub mod panel_ids {
    pub const SYSTEM_STATS: &str = "system-stats";
    pub const CLAUDE: &str = "claude-usage";
    pub const CODEX: &str = "codex-usage";
    pub const ANTIGRAVITY: &str = "antigravity-usage";
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub scripts_dir: String,
    pub theme: String,
    /// 0.0 = opaque … 0.9 = mostly transparent. Applied to the whole palette window.
    pub transparency: f64,
    /// 0.5 ..= 1.5, 1.0 = default size.
    pub palette_scale: f64,
    /// Toggle hotkey, e.g. "Ctrl+Space". Empty = none.
    pub global_hotkey: String,
    /// Toggle hotkey used instead while Game Mode is on.
    pub global_hotkey_game: String,
    pub game_mode: bool,
    /// Region screenshot hotkey. Empty = none.
    pub screenshot_hotkey: String,
    /// Alt-drag window move/resize.
    pub window_drag: bool,
    pub start_at_login: bool,
    pub auto_update: bool,
    /// Panel id → on/off. Missing = off.
    pub panels: BTreeMap<String, bool>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            scripts_dir: paths::default_scripts_dir().to_string_lossy().into_owned(),
            theme: DEFAULT_THEME.into(),
            transparency: 0.0,
            palette_scale: 1.0,
            global_hotkey: DEFAULT_HOTKEY.into(),
            global_hotkey_game: DEFAULT_GAME_HOTKEY.into(),
            game_mode: false,
            screenshot_hotkey: DEFAULT_SCREENSHOT_HOTKEY.into(),
            window_drag: false,
            start_at_login: false,
            auto_update: true,
            panels: BTreeMap::new(),
        }
    }
}

impl Config {
    pub fn panel_enabled(&self, id: &str) -> bool {
        self.panels.get(id).copied().unwrap_or(false)
    }
    /// The toggle hotkey currently in force (game hotkey while Game Mode is on).
    pub fn active_hotkey(&self) -> &str {
        if self.game_mode {
            &self.global_hotkey_game
        } else {
            &self.global_hotkey
        }
    }
    fn sanitize(mut self) -> Self {
        self.transparency = self.transparency.clamp(0.0, 0.9);
        if !(0.5..=1.5).contains(&self.palette_scale) {
            self.palette_scale = 1.0;
        }
        if self.theme.is_empty() {
            self.theme = DEFAULT_THEME.into();
        }
        if self.scripts_dir.trim().is_empty() {
            self.scripts_dir = Config::default().scripts_dir;
        }
        self
    }
}

type Listener = Box<dyn Fn(&Config, &Config) + Send + Sync>;

/// Shared, cloneable handle to the live config.
#[derive(Clone)]
pub struct ConfigStore {
    inner: Arc<RwLock<Config>>,
    listeners: Arc<Mutex<Vec<Listener>>>,
    persist: bool,
}

impl ConfigStore {
    /// Load `<data>\config.json` (defaults if missing or invalid).
    pub fn load() -> Self {
        let cfg: Config = std::fs::read(paths::data_dir().join("config.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        ConfigStore {
            inner: Arc::new(RwLock::new(cfg.sanitize())),
            listeners: Default::default(),
            persist: true,
        }
    }

    /// In-memory store that never touches disk (tests, demos).
    pub fn in_memory(cfg: Config) -> Self {
        ConfigStore {
            inner: Arc::new(RwLock::new(cfg)),
            listeners: Default::default(),
            persist: false,
        }
    }

    /// Snapshot of the current config.
    pub fn get(&self) -> Config {
        self.inner.read().unwrap().clone()
    }

    /// Mutate, persist and notify listeners (only if something changed).
    pub fn update(&self, f: impl FnOnce(&mut Config)) {
        let (old, new) = {
            let mut guard = self.inner.write().unwrap();
            let old = guard.clone();
            f(&mut guard);
            *guard = guard.clone().sanitize();
            (old, guard.clone())
        };
        if old == new {
            return;
        }
        if self.persist {
            if let Err(e) = paths::write_json("config.json", &new) {
                eprintln!("config: failed to save: {e}");
            }
        }
        for l in self.listeners.lock().unwrap().iter() {
            l(&old, &new);
        }
    }

    /// Called with (old, new) after every effective change, on the thread that made it.
    pub fn subscribe(&self, f: impl Fn(&Config, &Config) + Send + Sync + 'static) {
        self.listeners.lock().unwrap().push(Box::new(f));
    }
}
