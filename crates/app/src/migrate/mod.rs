//! Commandeer v1 → v2 migration.
//!
//! On the first launch (no `<data>\migration.json` marker), before the config
//! is loaded and before hotkeys/services start, [`run_automatic`]:
//!
//! 1. **closes v1** (release builds only — the "full takeover"): processes named
//!    `commandeer.exe` at v1's known locations (its `Run` value target, its
//!    `commandeer://` handler target, `C:\dev\commandeer\bin`,
//!    `%LOCALAPPDATA%\Commandeer`), so its last localStorage writes are flushed;
//! 2. **reads v1**: `%APPDATA%\dev.commandeer` (or the legacy
//!    `dev.commandeer.app` if the former is missing) — `config.json`,
//!    `notes.json`, `themes\` — and WebView2's localStorage (a LevelDB copied
//!    to a temp dir first; v1's directory is never written and its LOCK never
//!    taken), plus v1's start-at-login `Run` value;
//! 3. **writes v2**: `config.json` (every setting), `notes.json`,
//!    `frecency.json` (ids remapped, see [`mapping`]), `themes\*.json` and the
//!    usage-panel caches;
//! 4. **points start at login at v2** if v1 had it (release builds only);
//! 5. writes the marker with what was imported, skipped and why.
//!
//! Debug builds never close v1 or touch the `Run` value: they import
//! (including `start_at_login`) and leave the takeover pending, and the first
//! release run then performs the full migration (takeover + fresh import).
//!
//! `--import-v1` and the Settings row re-run the import without the takeover;
//! `--import-v1 --dry-run [file]` prints the plan as JSON and changes nothing.
//! All paths and system side effects come from [`MigrationEnv`] so tests run
//! against temp copies.

pub mod leveldb;
pub mod localstorage;
pub mod mapping;
pub mod snappy;
pub mod takeover;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use commandeer_core::{Config, Ctx};
use commandeer_usage::notes::{Note, NoteStore};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::log::log;
use mapping::{keys, Entry, FieldSource, IdMapping};
use takeover::Closed;

pub const MARKER_FILE: &str = "migration.json";
const MARKER_VERSION: u32 = 1;
/// How long v1 gets to exit after `WM_CLOSE` before it is terminated.
const GRACE: Duration = Duration::from_secs(2);

// ── environment ────────────────────────────────────────────────────────────

/// System side effects of the migration (registry, processes). The real
/// implementation is [`RealSystem`]; tests substitute their own.
pub trait System: Send + Sync {
    /// v1's start-at-login command (`HKCU\…\Run`, value `commandeer`).
    fn run_value(&self) -> Option<String>;
    /// The `commandeer://` handler's command line.
    fn protocol_command(&self) -> Option<String>;
    /// Running v1 processes at `targets` (read-only, for the report).
    fn find_v1(&self, targets: &[PathBuf], own_exe: Option<&Path>) -> Vec<(u32, PathBuf)>;
    /// Close v1 processes at `targets` (graceful, then terminate).
    fn close_v1(&self, targets: &[PathBuf], own_exe: Option<&Path>) -> Vec<Closed>;
    /// Point start at login at this exe.
    fn enable_autostart(&self) -> Result<(), String>;
}

/// The live registry and process table.
pub struct RealSystem;

impl System for RealSystem {
    fn run_value(&self) -> Option<String> {
        crate::registry::read_string(crate::registry::RUN_KEY, "commandeer")
    }
    fn protocol_command(&self) -> Option<String> {
        crate::registry::read_string(&format!(r"{}\shell\open\command", crate::registry::PROTOCOL_KEY), "")
    }
    fn find_v1(&self, targets: &[PathBuf], own_exe: Option<&Path>) -> Vec<(u32, PathBuf)> {
        takeover::find(targets, own_exe)
    }
    fn close_v1(&self, targets: &[PathBuf], own_exe: Option<&Path>) -> Vec<Closed> {
        takeover::close(targets, own_exe, GRACE)
    }
    fn enable_autostart(&self) -> Result<(), String> {
        crate::registry::set_autostart(true)
    }
}

/// Every input and output location, plus the side-effect provider.
#[derive(Clone)]
pub struct MigrationEnv {
    /// v1 data dirs in preference order (`dev.commandeer`, legacy `dev.commandeer.app`).
    pub v1_data_dirs: Vec<PathBuf>,
    /// WebView2 localStorage LevelDB of v1.
    pub v1_leveldb_dir: PathBuf,
    /// Fixed v1 install locations (besides the Run / protocol targets).
    pub v1_exe_paths: Vec<PathBuf>,
    pub v2_data_dir: PathBuf,
    pub v2_cache_dir: PathBuf,
    /// Where the LevelDB copy is made (removed afterwards).
    pub work_dir: PathBuf,
    pub own_exe: Option<PathBuf>,
    /// Close v1 / rewrite the Run value (false in debug builds).
    pub takeover_allowed: bool,
    pub system: Arc<dyn System>,
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from)
}

impl MigrationEnv {
    /// The real locations on this machine.
    pub fn real() -> Self {
        let appdata = env_path("APPDATA").unwrap_or_else(std::env::temp_dir);
        let local = env_path("LOCALAPPDATA").unwrap_or_else(std::env::temp_dir);
        MigrationEnv {
            v1_data_dirs: vec![appdata.join("dev.commandeer"), appdata.join("dev.commandeer.app")],
            v1_leveldb_dir: local.join(r"dev.commandeer\EBWebView\Default\Local Storage\leveldb"),
            v1_exe_paths: vec![
                PathBuf::from(r"C:\dev\commandeer\bin\commandeer.exe"),
                local.join(r"Commandeer\commandeer.exe"),
            ],
            v2_data_dir: commandeer_core::paths::data_dir(),
            v2_cache_dir: commandeer_core::paths::cache_dir(),
            work_dir: std::env::temp_dir(),
            own_exe: std::env::current_exe().ok(),
            takeover_allowed: !cfg!(debug_assertions),
            system: Arc::new(RealSystem),
        }
    }

    fn marker_path(&self) -> PathBuf {
        self.v2_data_dir.join(MARKER_FILE)
    }

    /// v1 exe locations: the fixed ones plus the Run / protocol targets,
    /// only files named `commandeer.exe`, never this exe.
    pub fn v1_targets(&self, run_value: Option<&str>, protocol: Option<&str>) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        let from_cmds = [run_value, protocol]
            .into_iter()
            .flatten()
            .filter_map(takeover::exe_from_command);
        for p in self.v1_exe_paths.iter().cloned().chain(from_cmds) {
            let named = p
                .file_name()
                .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("commandeer.exe"));
            let own = self.own_exe.as_deref().is_some_and(|o| takeover::same_path(o, &p));
            if named && !own && !out.iter().any(|q| takeover::same_path(q, &p)) {
                out.push(p);
            }
        }
        out
    }
}

// ── marker ─────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TakeoverResult {
    /// v1 was closed and start at login handled.
    pub performed: bool,
    /// A later release run still has to do it (debug-build migration).
    pub pending: bool,
    pub note: String,
    #[serde(default)]
    pub closed: Vec<Value>,
    #[serde(default)]
    pub autostart: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Marker {
    pub version: u32,
    pub completed_at: String,
    /// "automatic", "manual" (Settings / `--import-v1`).
    pub mode: String,
    pub v1_found: bool,
    pub takeover: TakeoverResult,
    #[serde(default)]
    pub errors: Vec<String>,
    /// The plan that was applied (same shape as the dry-run output).
    #[serde(default)]
    pub report: Value,
}

pub fn read_marker(env: &MigrationEnv) -> Option<Result<Marker, String>> {
    let bytes = std::fs::read(env.marker_path()).ok()?;
    Some(serde_json::from_slice(&bytes).map_err(|e| e.to_string()))
}

/// Whether startup should run the automatic migration: no marker yet, or a
/// debug-build migration left the takeover to a release build.
pub fn needs_automatic(env: &MigrationEnv) -> bool {
    match read_marker(env) {
        None => true,
        Some(Ok(m)) => m.takeover.pending && env.takeover_allowed,
        // Unreadable marker: never re-run a destructive import automatically.
        Some(Err(_)) => false,
    }
}

// ── plan ───────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, Serialize)]
pub struct Sources {
    pub v1_data_dir: Option<String>,
    pub config_json: Option<String>,
    pub notes_json: Option<String>,
    pub themes_dir: Option<String>,
    pub local_storage: Option<String>,
    pub local_storage_origin: Option<String>,
    pub local_storage_files: Vec<String>,
    pub run_value: Option<String>,
    pub protocol_command: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ScriptsReport {
    pub dir: String,
    pub exists: bool,
    /// v2 command ids found in the folder (scripts and sub-folders).
    pub v2_ids: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct FrecencyReport {
    pub v1_entries: usize,
    pub v2_entries: usize,
    /// v2 id → entry, as written.
    pub result: BTreeMap<String, Entry>,
    pub mapping: Vec<IdMapping>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct NotesReport {
    pub source: Option<String>,
    /// `None` = v1 notes unreadable (v2's are left alone).
    pub count: Option<usize>,
    pub ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CacheReport {
    pub panel: String,
    pub file: String,
    pub status: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Skipped {
    pub item: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct TakeoverPlan {
    pub allowed: bool,
    pub v1_targets: Vec<String>,
    pub running_v1: Vec<String>,
    pub autostart: String,
}

/// Everything the import would write (dry-run output, marker `report`).
#[derive(Clone, Debug, Default, Serialize)]
pub struct Plan {
    pub v1_found: bool,
    pub sources: Sources,
    pub config: Option<Config>,
    pub config_sources: Vec<FieldSource>,
    pub scripts: ScriptsReport,
    pub frecency: FrecencyReport,
    pub notes: NotesReport,
    pub themes: Vec<String>,
    pub usage_caches: Vec<CacheReport>,
    pub start_at_login: bool,
    pub takeover: TakeoverPlan,
    pub not_migrated: Vec<Skipped>,
    pub warnings: Vec<String>,
    // Payloads (not part of the printed report: notes may hold secrets).
    #[serde(skip)]
    notes_data: Option<Vec<Note>>,
    #[serde(skip)]
    theme_files: Vec<(String, Vec<u8>)>,
    #[serde(skip)]
    caches: Vec<(String, Value, i64)>,
}

/// Copy v1's LevelDB (everything but LOCK) into a fresh temp dir and read it.
fn read_local_storage(env: &MigrationEnv, plan: &mut Plan) -> Option<BTreeMap<String, String>> {
    let src = &env.v1_leveldb_dir;
    if !src.is_dir() {
        plan.warnings
            .push(format!("v1 localStorage not found at {}", src.display()));
        return None;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let copy = env
        .work_dir
        .join(format!("commandeer-v1-localstorage-{}-{nanos}", std::process::id()));
    let result = (|| {
        std::fs::create_dir_all(&copy).map_err(|e| format!("temp copy: {e}"))?;
        for entry in std::fs::read_dir(src)
            .map_err(|e| format!("{}: {e}", src.display()))?
            .flatten()
        {
            let name = entry.file_name();
            let lossy = name.to_string_lossy();
            if lossy.eq_ignore_ascii_case("LOCK") || !entry.path().is_file() {
                continue;
            }
            if let Err(e) = std::fs::copy(entry.path(), copy.join(&name)) {
                plan.warnings
                    .push(format!("could not copy localStorage file {lossy}: {e}"));
            }
        }
        leveldb::read_dir(&copy)
    })();
    let _ = std::fs::remove_dir_all(&copy);
    let contents = match result {
        Ok(c) => c,
        Err(e) => {
            plan.warnings.push(format!("v1 localStorage unreadable: {e}"));
            return None;
        }
    };
    plan.sources.local_storage = Some(src.display().to_string());
    plan.sources.local_storage_files = contents.files_read.clone();
    plan.warnings
        .extend(contents.warnings.iter().map(|w| format!("localStorage: {w}")));
    let present = localstorage::origins(&contents.entries);
    let origin = localstorage::V1_ORIGINS
        .iter()
        .find(|o| present.contains(**o))
        .map(|o| o.to_string());
    let Some(origin) = origin else {
        plan.warnings.push(format!(
            "v1 localStorage has no tauri.localhost origin (found {present:?})"
        ));
        return None;
    };
    let (items, bad) = localstorage::origin_items(&contents.entries, &origin);
    if bad > 0 {
        plan.warnings
            .push(format!("{bad} localStorage row(s) could not be decoded"));
    }
    plan.sources.local_storage_origin = Some(origin);
    Some(items)
}

/// Remove URL query strings from ids shown in reports (bookmark ids can carry tokens).
fn redact(id: &str) -> String {
    match id.find('?') {
        Some(i) if id.contains("://") => format!("{}?\u{2026}", &id[..i]),
        _ => id.to_string(),
    }
}

fn script_ids(entries: &[commandeer_scripts::Entry], out: &mut BTreeSet<String>) {
    for e in entries {
        match e {
            commandeer_scripts::Entry::Script(s) => {
                out.insert(commandeer_scripts::item_id(&s.rel));
            }
            commandeer_scripts::Entry::Folder(f) => {
                out.insert(commandeer_scripts::item_id(&f.rel));
                script_ids(&f.children, out);
            }
        }
    }
}

#[derive(Deserialize)]
struct ThemeFile {
    name: String,
    #[allow(dead_code)]
    variables: BTreeMap<String, String>,
}

/// Read every v1 source and compute what v2 should look like. Read-only
/// (apart from the temp LevelDB copy, which is removed again).
pub fn plan(env: &MigrationEnv) -> Plan {
    let mut plan = Plan::default();
    let run_value = env.system.run_value();
    let protocol = env.system.protocol_command();
    plan.sources.run_value = run_value.clone();
    plan.sources.protocol_command = protocol.clone();

    // Takeover preview.
    let targets = env.v1_targets(run_value.as_deref(), protocol.as_deref());
    plan.takeover = TakeoverPlan {
        allowed: env.takeover_allowed,
        v1_targets: targets.iter().map(|p| p.display().to_string()).collect(),
        running_v1: env
            .system
            .find_v1(&targets, env.own_exe.as_deref())
            .into_iter()
            .map(|(pid, p)| format!("{} (pid {pid})", p.display()))
            .collect(),
        autostart: match (&run_value, env.takeover_allowed) {
            (None, _) => "v1 had no start-at-login entry: left alone".into(),
            (Some(_), true) => "point the Run value at this exe".into(),
            (Some(_), false) => "debug build: Run value left alone (start_at_login imported)".into(),
        },
    };

    // v1 data dir: dev.commandeer, else the legacy copy.
    let data_dir = env.v1_data_dirs.iter().find(|d| d.is_dir()).cloned();
    let local_storage = read_local_storage(env, &mut plan);
    plan.v1_found = data_dir.is_some() || local_storage.is_some();
    if !plan.v1_found {
        return plan;
    }
    plan.sources.v1_data_dir = data_dir.as_ref().map(|d| d.display().to_string());

    // config.json
    let config_value: Option<Value> = data_dir.as_ref().and_then(|d| {
        let path = d.join("config.json");
        let bytes = std::fs::read(&path).ok()?;
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(v) if v.is_object() => {
                plan.sources.config_json = Some(path.display().to_string());
                Some(v)
            }
            Ok(_) | Err(_) => {
                plan.warnings
                    .push(format!("{} is not valid JSON: v1 defaults used", path.display()));
                None
            }
        }
    });
    let default_scripts = commandeer_core::paths::default_scripts_dir()
        .to_string_lossy()
        .into_owned();
    let (config, sources, warnings) = mapping::map_config(&mapping::ConfigInputs {
        config: config_value.as_ref(),
        local_storage: local_storage.as_ref(),
        autostart: run_value.is_some(),
        default_scripts_dir: default_scripts,
    });
    plan.config_sources = sources;
    plan.warnings.extend(warnings);
    plan.start_at_login = config.start_at_login;

    // Scripts: make sure v2 sees the folder, collect the ids it produces.
    let scripts_dir = commandeer_scripts::scripts_dir(&config.scripts_dir);
    let exists = scripts_dir.is_dir();
    let mut ids = BTreeSet::new();
    if exists {
        script_ids(&commandeer_scripts::scan(&scripts_dir), &mut ids);
    } else {
        plan.warnings
            .push(format!("scripts folder {} doesn't exist", scripts_dir.display()));
    }
    plan.scripts = ScriptsReport {
        dir: config.scripts_dir.clone(),
        exists,
        v2_ids: ids.iter().cloned().collect(),
    };

    // notes.json
    if let Some(d) = &data_dir {
        let path = d.join("notes.json");
        plan.notes.source = Some(path.display().to_string());
        match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Vec<Note>>(&bytes) {
                Ok(notes) => {
                    plan.sources.notes_json = Some(path.display().to_string());
                    plan.notes.count = Some(notes.len());
                    plan.notes.ids = notes.iter().map(|n| n.id.clone()).collect();
                    plan.notes_data = Some(notes);
                }
                Err(e) => plan
                    .warnings
                    .push(format!("v1 notes.json is invalid ({e}); v2 notes left alone")),
            },
            Err(_) => {
                // No file = v1 had no notes.
                plan.notes.count = Some(0);
                plan.notes_data = Some(Vec::new());
            }
        }
    }

    // themes\*.json (only files v2 can load).
    if let Some(d) = &data_dir {
        let dir = d.join("themes");
        if let Ok(rd) = std::fs::read_dir(&dir) {
            plan.sources.themes_dir = Some(dir.display().to_string());
            let mut files: Vec<_> = rd.flatten().map(|e| e.path()).collect();
            files.sort();
            for path in files {
                if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) {
                    continue;
                }
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                match std::fs::read(&path) {
                    Ok(bytes) if serde_json::from_slice::<ThemeFile>(&bytes).is_ok() => {
                        plan.themes.push(name.clone());
                        plan.theme_files.push((name, bytes));
                    }
                    _ => plan
                        .warnings
                        .push(format!("theme {name} isn't a valid theme file: skipped")),
                }
            }
        }
    }
    // The configured theme must exist in v2 (built-in or imported).
    let theme_names: Vec<String> = plan
        .theme_files
        .iter()
        .filter_map(|(_, b)| serde_json::from_slice::<ThemeFile>(b).ok().map(|t| t.name))
        .collect();
    let known = commandeer_core::Theme::builtins()
        .iter()
        .any(|t| t.name.eq_ignore_ascii_case(&config.theme))
        || theme_names.iter().any(|n| n.eq_ignore_ascii_case(&config.theme));
    if !known {
        plan.warnings.push(format!(
            "theme \"{}\" doesn't exist in v2; it falls back to {} (as it did in v1)",
            config.theme,
            commandeer_core::config::DEFAULT_THEME
        ));
    }

    // frecency
    let ls = local_storage.as_ref();
    if let Some(raw) = ls.and_then(|m| m.get(keys::FRECENCY)) {
        match mapping::parse_v1_frecency(raw) {
            Ok(v1) => {
                let cx = mapping::IdContext {
                    v1_scripts_dir: config_value
                        .as_ref()
                        .and_then(|c| c.get("scripts_dir"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(&config.scripts_dir)
                        .to_string(),
                    v2_script_ids: ids,
                    scripts_scanned: exists,
                    note_ids: plan.notes.ids.iter().cloned().collect(),
                    v2_settings_ids: crate::settings::settings_items(&Config::default())
                        .into_iter()
                        .map(|i| i.id)
                        .collect(),
                };
                let (result, mut report) = mapping::map_frecency(&v1, &cx);
                for r in &mut report {
                    r.v1 = redact(&r.v1);
                }
                plan.frecency = FrecencyReport {
                    v1_entries: v1.len(),
                    v2_entries: result.len(),
                    result,
                    mapping: report,
                };
            }
            Err(e) => plan.warnings.push(format!("v1 frecency unreadable: {e}")),
        }
    }

    // Usage-panel caches (shown instantly, refetched on first open).
    let caches: [(&str, &str, &str); 3] = [
        ("claude-usage", keys::CLAUDE_CACHE, commandeer_usage::claude::CACHE_FILE),
        ("codex-usage", keys::CODEX_CACHE, commandeer_usage::codex::CACHE_FILE),
        (
            "antigravity-usage",
            keys::ANTIGRAVITY_CACHE,
            commandeer_usage::antigravity::CACHE_FILE,
        ),
    ];
    for (panel, key, file) in caches {
        let status = match ls.and_then(|m| m.get(key)) {
            None => "no v1 cache".to_string(),
            Some(raw) => match convert_cache(key, raw) {
                Ok((data, fetched_at)) => {
                    plan.caches.push((file.to_string(), data, fetched_at));
                    "converted".to_string()
                }
                Err(e) => format!("skipped ({e}); the panel refetches"),
            },
        };
        plan.usage_caches.push(CacheReport {
            panel: panel.into(),
            file: file.into(),
            status,
        });
    }

    plan.not_migrated = not_migrated(data_dir.as_deref(), config_value.as_ref(), ls);
    plan.config = Some(config);
    plan
}

/// v1 cache value → (v2 data, fetchedAt ms), validated through v2's types.
fn convert_cache(key: &str, raw: &str) -> Result<(Value, i64), String> {
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("invalid JSON: {e}"))?;
    let fetched_at = v.get("fetchedAt").and_then(Value::as_f64).ok_or("no fetchedAt")? as i64;
    let data = match key {
        keys::CLAUDE_CACHE => {
            let limits: Vec<commandeer_usage::claude::ClaudeLimit> =
                serde_json::from_value(v.get("limits").cloned().ok_or("no limits")?).map_err(|e| e.to_string())?;
            let limits = commandeer_usage::claude::display_limits(limits);
            if limits.is_empty() {
                return Err("no session/weekly limits".into());
            }
            serde_json::to_value(limits)
        }
        keys::CODEX_CACHE => {
            let usage: commandeer_usage::codex::CodexUsage =
                serde_json::from_value(v.get("data").cloned().ok_or("no data")?).map_err(|e| e.to_string())?;
            serde_json::to_value(usage)
        }
        _ => {
            let groups: Vec<commandeer_usage::antigravity::AntigravityGroup> =
                serde_json::from_value(v.get("groups").cloned().ok_or("no groups")?).map_err(|e| e.to_string())?;
            if groups.is_empty() {
                return Err("no groups".into());
            }
            serde_json::to_value(groups)
        }
    }
    .map_err(|e| e.to_string())?;
    Ok((data, fetched_at))
}

fn json_len(path: &Path) -> Option<usize> {
    let v: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    match v {
        Value::Array(a) => Some(a.len()),
        Value::Object(o) => Some(o.len()),
        _ => None,
    }
}

/// v1 data with no v2 equivalent (removed features), for the report.
fn not_migrated(data_dir: Option<&Path>, cfg: Option<&Value>, ls: Option<&BTreeMap<String, String>>) -> Vec<Skipped> {
    let mut out = Vec::new();
    let mut push = |item: String, reason: &str| {
        out.push(Skipped {
            item,
            reason: reason.into(),
        })
    };
    if let Some(d) = data_dir {
        for (file, reason) in [
            (
                "overrides.json",
                "pins, aliases and per-command hotkeys: the Ctrl+K action panel was removed",
            ),
            ("quicklinks.json", "Quick Links were removed"),
            ("clipboard.db", "clipboard history was removed"),
            ("file_index.db", "file search (@find) was removed"),
            ("rates.json", "the calculator / currency conversion was removed"),
            ("snippets.json", "snippets were removed"),
        ] {
            let path = d.join(file);
            if path.exists() {
                let item = match json_len(&path) {
                    Some(n) if file.ends_with(".json") => format!("{file} ({n} entries)"),
                    _ => file.to_string(),
                };
                push(item, reason);
            }
        }
    }
    if let Some(c) = cfg {
        for (key, reason) in [
            ("search_paths", "file-search roots: file search was removed"),
            (
                "ui_style",
                "the style chooser was removed: v2 always uses the default style (same look as v1's \"Default\")",
            ),
            ("per_monitor_alt_tab", "per-monitor Alt+Tab was removed"),
        ] {
            if let Some(v) = c.get(key) {
                push(format!("config.json {key} = {v}"), reason);
            }
        }
    }
    if let Some(m) = ls {
        if let Some(v) = m.get(keys::WEB_SEARCH) {
            push(
                format!("localStorage {} = {v}", keys::WEB_SEARCH),
                "web search was removed",
            );
        }
        if m.contains_key(keys::CONFIRM_SUPPRESSED) {
            push(
                format!("localStorage {}", keys::CONFIRM_SUPPRESSED),
                "\"don't ask again\" confirmations don't exist in v2",
            );
        }
        let caches: Vec<&str> = m
            .keys()
            .map(String::as_str)
            .filter(|k| {
                matches!(*k, "commandeer:scripts" | "commandeer:apps" | "commandeer:last")
                    || k.contains("poll-state")
                    || k.ends_with("-usage-error")
            })
            .collect();
        if !caches.is_empty() {
            push(
                format!("localStorage {}", caches.join(", ")),
                "v1 runtime caches / poll state: v2 rebuilds its own",
            );
        }
    }
    out
}

// ── applying ───────────────────────────────────────────────────────────────

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp-migrate");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    write_atomic(path, &bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// How the config is applied.
enum ConfigSink<'a> {
    /// Before startup: write `config.json` (and the usage caches).
    File,
    /// A running instance: through the live store (listeners re-register
    /// hotkeys etc.). `keep_autostart` leaves `start_at_login` as it is.
    Live { ctx: &'a Ctx, keep_autostart: bool },
}

/// Write everything in `plan`. Returns per-step errors (empty = all good).
fn apply(env: &MigrationEnv, plan: &Plan, sink: ConfigSink) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(config) = &plan.config else {
        return errors;
    };
    match sink {
        ConfigSink::File => {
            if let Err(e) = write_json(&env.v2_data_dir.join("config.json"), config) {
                errors.push(format!("config: {e}"));
            }
        }
        ConfigSink::Live { ctx, keep_autostart } => {
            let mut new = config.clone();
            if keep_autostart {
                new.start_at_login = ctx.config.get().start_at_login;
            }
            ctx.config.update(|c| *c = new);
        }
    }
    if let Some(notes) = &plan.notes_data {
        if let Err(e) = NoteStore::new(env.v2_data_dir.join("notes.json")).replace_all(notes) {
            errors.push(format!("notes: {e}"));
        }
    }
    if let Err(e) = write_json(&env.v2_data_dir.join("frecency.json"), &plan.frecency.result) {
        errors.push(format!("frecency: {e}"));
    }
    for (name, bytes) in &plan.theme_files {
        if let Err(e) = write_atomic(&env.v2_data_dir.join("themes").join(name), bytes) {
            errors.push(format!("theme {name}: {e}"));
        }
    }
    if matches!(sink, ConfigSink::File) {
        for (file, data, fetched_at) in &plan.caches {
            if let Err(e) = commandeer_usage::seed_cache(&env.v2_cache_dir.join(file), data, *fetched_at) {
                errors.push(format!("usage cache {file}: {e}"));
            }
        }
    }
    errors
}

fn write_marker(env: &MigrationEnv, mode: &str, plan: &Plan, takeover: TakeoverResult, errors: &[String]) {
    let marker = Marker {
        version: MARKER_VERSION,
        completed_at: crate::log::timestamp(),
        mode: mode.into(),
        v1_found: plan.v1_found,
        takeover,
        errors: errors.to_vec(),
        report: serde_json::to_value(plan).unwrap_or(Value::Null),
    };
    if let Err(e) = write_json(&env.marker_path(), &marker) {
        log!("migration: could not write the marker: {e}");
    }
}

/// Outcome for the caller (toast / log).
#[derive(Debug)]
pub struct Outcome {
    pub v1_found: bool,
    pub errors: Vec<String>,
}

impl Outcome {
    /// The one toast shown after an import (`None` when there was nothing to import).
    pub fn toast(&self) -> Option<(String, bool)> {
        if !self.v1_found {
            return None;
        }
        Some(if self.errors.is_empty() {
            ("Imported your Commandeer v1 settings".into(), false)
        } else {
            (
                format!(
                    "Imported your Commandeer v1 settings, but {} step(s) failed \u{2014} see the log",
                    self.errors.len()
                ),
                true,
            )
        })
    }
}

fn log_plan(plan: &Plan, errors: &[String]) {
    log!(
        "migration: v1 data {:?}, localStorage {:?} ({:?})",
        plan.sources.v1_data_dir,
        plan.sources.local_storage,
        plan.sources.local_storage_files
    );
    for s in &plan.config_sources {
        log!("migration: {} = {} ({})", s.field, s.value, s.source);
    }
    log!(
        "migration: frecency {} v1 entries -> {} v2 entries; notes {:?}; themes {:?}; scripts dir {} ({} ids)",
        plan.frecency.v1_entries,
        plan.frecency.v2_entries,
        plan.notes.count,
        plan.themes,
        plan.scripts.dir,
        plan.scripts.v2_ids.len()
    );
    for c in &plan.usage_caches {
        log!("migration: {} cache: {}", c.panel, c.status);
    }
    for s in &plan.not_migrated {
        log!("migration: not migrated: {} \u{2014} {}", s.item, s.reason);
    }
    for w in &plan.warnings {
        log!("migration: warning: {w}");
    }
    for e in errors {
        log!("migration: error: {e}");
    }
}

/// First-launch migration (with the takeover in release builds). Never
/// panics or fails startup: problems end up in the outcome and the log.
pub fn run_automatic(env: &MigrationEnv) -> Outcome {
    log!("migration: automatic v1 import starting");
    let run_value = env.system.run_value();
    let protocol = env.system.protocol_command();
    let targets = env.v1_targets(run_value.as_deref(), protocol.as_deref());
    let mut takeover = TakeoverResult::default();
    let mut errors = Vec::new();

    // 1. Close v1 first so its last localStorage writes are on disk.
    if env.takeover_allowed {
        let closed = env.system.close_v1(&targets, env.own_exe.as_deref());
        for c in &closed {
            log!("migration: v1 process {} ({}): {}", c.pid, c.path, c.outcome);
            if !matches!(c.outcome.as_str(), "closed" | "terminated") && !c.outcome.starts_with("exited") {
                errors.push(format!("couldn't close v1 ({}): {}", c.path, c.outcome));
            }
        }
        takeover.closed = closed.iter().filter_map(|c| serde_json::to_value(c).ok()).collect();
    } else {
        log!("migration: debug build \u{2014} takeover skipped (v1 keeps running, Run value untouched)");
    }

    // 2–3. Read and import.
    let plan = plan(env);
    if plan.v1_found {
        errors.extend(apply(env, &plan, ConfigSink::File));
    } else {
        log!("migration: no Commandeer v1 data found");
    }

    // 4. Start at login.
    if env.takeover_allowed {
        takeover.performed = true;
        takeover.note = "v1 closed; start at login moved to v2 if v1 had it".into();
        if plan.v1_found && plan.start_at_login {
            match env.system.enable_autostart() {
                Ok(()) => {
                    log!("migration: start at login now points at v2");
                    takeover.autostart = Some("Run value points at v2".into());
                }
                Err(e) => {
                    takeover.autostart = Some(format!("failed: {e}"));
                    errors.push(format!("start at login: {e}"));
                }
            }
        }
    } else {
        // Debug: start_at_login was imported; a release run does the rest.
        takeover.pending = plan.v1_found;
        takeover.note = "debug build: v1 not closed, Run value untouched; a release run completes the takeover".into();
    }

    log_plan(&plan, &errors);
    write_marker(env, "automatic", &plan, takeover, &errors);
    Outcome {
        v1_found: plan.v1_found,
        errors,
    }
}

fn manual_takeover_state(env: &MigrationEnv) -> TakeoverResult {
    let previous = read_marker(env).and_then(Result::ok).map(|m| m.takeover);
    let mut t = previous.unwrap_or_default();
    t.note = format!("manual import (no takeover); previous: {}", t.note);
    t
}

/// `--import-v1` on a cold start: import before the config loads, no takeover.
pub fn run_manual_offline(env: &MigrationEnv) -> Outcome {
    log!("migration: --import-v1 (no takeover)");
    let plan = plan(env);
    let errors = if plan.v1_found {
        apply(env, &plan, ConfigSink::File)
    } else {
        vec!["no Commandeer v1 data found".into()]
    };
    log_plan(&plan, &errors);
    write_marker(env, "manual", &plan, manual_takeover_state(env), &errors);
    Outcome {
        v1_found: plan.v1_found,
        errors,
    }
}

/// Settings row / `--import-v1` sent to a running instance: re-import into
/// the live app (no takeover), then refresh the palette. Worker thread only.
pub fn run_manual_live(env: &MigrationEnv, ctx: &Ctx) -> Outcome {
    log!("migration: re-importing v1 settings into the running instance (no takeover)");
    let plan = plan(env);
    let errors = if plan.v1_found {
        apply(
            env,
            &plan,
            ConfigSink::Live {
                ctx,
                // Debug builds must never write the Run value (the config
                // listener would): keep the current setting there.
                keep_autostart: !env.takeover_allowed,
            },
        )
    } else {
        vec!["no Commandeer v1 data found".into()]
    };
    log_plan(&plan, &errors);
    write_marker(env, "manual", &plan, manual_takeover_state(env), &errors);
    crate::host::reload_frecency();
    ctx.ui.apply_appearance();
    ctx.ui.reload();
    Outcome {
        v1_found: plan.v1_found,
        errors,
    }
}

/// Live re-import with the real environment, then one toast. Worker threads only.
pub fn import_live_and_toast(ctx: &Ctx) {
    let outcome = run_manual_live(&MigrationEnv::real(), ctx);
    match outcome.toast() {
        Some((msg, false)) => ctx.success(msg),
        Some((msg, true)) => ctx.error(msg),
        None => ctx.error("No Commandeer v1 data found to import"),
    }
}

/// `--import-v1 --dry-run [file]`: the plan as JSON, nothing written.
pub fn dry_run_json(env: &MigrationEnv) -> String {
    let plan = plan(env);
    let mut v = serde_json::to_value(&plan).unwrap_or(Value::Null);
    if let Value::Object(o) = &mut v {
        o.insert("dry_run".into(), Value::Bool(true));
        o.insert("marker_present".into(), Value::Bool(read_marker(env).is_some()));
        o.insert(
            "automatic_migration_on_next_start".into(),
            Value::Bool(needs_automatic(env)),
        );
    }
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

#[cfg(test)]
mod tests;
