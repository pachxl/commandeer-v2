//! End-to-end migration tests against temp copies: a fake v1 data dir, a
//! LevelDB built in the real on-disk format, a fake registry, and (for the
//! takeover) a dummy `commandeer.exe` process spawned here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use commandeer_core::config::panel_ids;
use commandeer_core::{Config, ConfigStore, Ctx, NullUi};
use serde_json::{json, Value};

use super::leveldb::testutil::*;
use super::localstorage::{encode_string, row_key};
use super::*;

const ORIGIN: &str = "http://tauri.localhost";

struct FakeSystem {
    run_value: Option<String>,
    protocol: Option<String>,
    autostart_calls: Mutex<usize>,
    close_calls: Mutex<Vec<Vec<PathBuf>>>,
}

impl System for FakeSystem {
    fn run_value(&self) -> Option<String> {
        self.run_value.clone()
    }
    fn protocol_command(&self) -> Option<String> {
        self.protocol.clone()
    }
    fn find_v1(&self, targets: &[PathBuf], own_exe: Option<&Path>) -> Vec<(u32, PathBuf)> {
        takeover::find(targets, own_exe)
    }
    fn close_v1(&self, targets: &[PathBuf], own_exe: Option<&Path>) -> Vec<Closed> {
        self.close_calls.lock().unwrap().push(targets.to_vec());
        // Real process handling, but only ever against our temp targets.
        for t in targets {
            assert!(
                t.starts_with(std::env::temp_dir()),
                "tests must only target temp paths: {}",
                t.display()
            );
        }
        takeover::close(targets, own_exe, Duration::from_millis(300))
    }
    fn enable_autostart(&self) -> Result<(), String> {
        *self.autostart_calls.lock().unwrap() += 1;
        Ok(())
    }
}

struct Fixture {
    root: PathBuf,
    env: MigrationEnv,
    system: Arc<FakeSystem>,
    v1_exe: PathBuf,
    scripts: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// A v1 install modelled on the user's real one.
fn fixture(tag: &str, takeover_allowed: bool) -> Fixture {
    let root = std::env::temp_dir().join(format!("commandeer-migrate-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let v1_data = root.join(r"Roaming\dev.commandeer");
    let leveldb = root.join(r"Local\dev.commandeer\EBWebView\Default\Local Storage\leveldb");
    let scripts = root.join("commands");
    let v1_exe = root.join(r"v1bin\commandeer.exe");

    // Scripts folder (v1 stored it with forward slashes).
    write(&scripts.join("Kill FiveM.bat"), "@echo off\n");
    write(&scripts.join("FiveM.lnk"), b"not a real shortcut");
    write(&scripts.join(r"Games\Arena.bat"), "@echo off\n");
    write(&scripts.join("Arena.code-workspace"), "{}");
    let scripts_v1 = scripts.to_string_lossy().replace('\\', "/");

    write(
        &v1_data.join("config.json"),
        serde_json::to_vec_pretty(&json!({
            "scripts_dir": scripts_v1, "search_paths": [], "theme": "My Theme",
            "transparency": 0.003375, "window_drag": true, "per_monitor_alt_tab": false,
            "palette_scale": 1.0, "ui_style": "Default", "auto_update": false
        }))
        .unwrap(),
    );
    write(
        &v1_data.join("notes.json"),
        r#"[{"id":"n1","title":"Secret","content":"hunter2"},{"id":"n2","title":"B","content":"c"}]"#,
    );
    write(
        &v1_data.join(r"themes\mine.json"),
        r##"{"name":"My Theme","variables":{"--bg":"#101010","--accent":"#ff0000"}}"##,
    );
    write(&v1_data.join(r"themes\broken.json"), "{nope");
    write(&v1_data.join("overrides.json"), r#"{"a":{"pinned":true}}"#);
    write(&v1_data.join("quicklinks.json"), "[1,2,3,4]");
    write(&v1_data.join("clipboard.db"), "sqlite");

    // localStorage: a table with older values, a log with newer ones.
    let frecency = json!({
        format!("script:{scripts_v1}/Kill FiveM.bat"): {"visitCount": 547, "lastVisitedAt": 1797538238297.0},
        format!("script:{scripts_v1}/FiveM.lnk"): {"visitCount": 841, "lastVisitedAt": 1797621033712.0},
        format!("script:{scripts_v1}/Gone.bat"): {"visitCount": 3, "lastVisitedAt": 1.0},
        format!("script:{scripts_v1}/Arena.code-workspace"): {"visitCount": 38, "lastVisitedAt": 2.0},
        "folder:Games": {"visitCount": 18, "lastVisitedAt": 1794294941786.0},
        "folder:Tools": {"visitCount": 26, "lastVisitedAt": 1794294539022.0},
        "builtin:screenshot": {"visitCount": 11, "lastVisitedAt": 1783066339699.0},
        "builtin:settings": {"visitCount": 23, "lastVisitedAt": 1783041769907.0},
        "settings:open": {"weight": 4.6, "last": 1783029926010.0},
        "process:kill": {"visitCount": 2, "lastVisitedAt": 1783029499555.0},
        "builtin:kill-process": {"visitCount": 194, "lastVisitedAt": 1797170995034.0},
        "note:n1": {"visitCount": 2, "lastVisitedAt": 1786019595558.0},
        "note:deleted": {"visitCount": 2, "lastVisitedAt": 1.0},
        "volume:mixer": {"visitCount": 33, "lastVisitedAt": 1797539522961.0},
        "settings:toggle-claude-usage": {"visitCount": 2, "lastVisitedAt": 1.0},
        "app:shell:AppsFolder\\Chrome": {"visitCount": 5, "lastVisitedAt": 1.0},
        "bookmark:https://x.example/cb?code=SECRET": {"visitCount": 1, "lastVisitedAt": 1.0}
    });
    let claude = json!({"limits": [
        {"kind":"weekly_all","percent":40.0,"severity":"normal","resets_at":"2026-12-20T00:00:00Z","scope":null},
        {"kind":"session","percent":91.0,"severity":"error","resets_at":"2026-12-18T23:00:00Z","scope":null},
        {"kind":"weekly_scoped","percent":5.0,"severity":"normal","resets_at":"","scope":{"model":{"display_name":"Opus"}}}
    ], "fetchedAt": 1797600000000i64});
    let codex = json!({"data": {"plan_type":"plus","rate_limit":{"allowed":true,"limit_reached":false,
        "primary_window":{"used_percent":12.0,"limit_window_seconds":18000,"reset_at":1797610000}},
        "additional_rate_limits":[], "credits":null}, "fetchedAt": 1797600000001i64});
    let kv = |k: &str, v: &str| (row_key(ORIGIN, k), encode_string(v));
    let table_rows = [
        kv("commandeer:gamemode", "false"),
        kv("commandeer:codex-usage-visible", "true"),
        kv("commandeer:web-search-visible", "true"),
        kv("commandeer:scripts", "[]"),
    ];
    let mut entries: Vec<(Vec<u8>, Vec<u8>)> = table_rows
        .iter()
        .enumerate()
        .map(|(i, (k, v))| (k.clone(), v.clone(), i as u64))
        .map(|(k, v, i)| (internal_key(&k, 10 + i, true), v))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    write(&leveldb.join("000005.ldb"), table(&entries, 2));
    let fr = frecency.to_string();
    let cl = claude.to_string();
    let cx = codex.to_string();
    let (k1, v1) = kv("commandeer:gamemode", "true");
    let (k2, v2) = kv("commandeer:claude-usage-visible", "true");
    let (k3, v3) = kv(keys::FRECENCY, &fr);
    let (k4, v4) = kv(keys::CLAUDE_CACHE, &cl);
    let (k5, v5) = kv(keys::CODEX_CACHE, &cx);
    let (k6, v6) = kv(keys::ANTIGRAVITY_CACHE, "{\"groups\":[],\"fetchedAt\":1}");
    let k7 = row_key(ORIGIN, "commandeer:scripts");
    write(
        &leveldb.join("000007.log"),
        log_file(&[
            batch(100, &[(&k1, Some(&v1)), (&k2, Some(&v2))]),
            batch(
                102,
                &[
                    (&k3, Some(&v3)),
                    (&k4, Some(&v4)),
                    (&k5, Some(&v5)),
                    (&k6, Some(&v6)),
                    (&k7, None),
                ],
            ),
        ]),
    );
    write(
        &leveldb.join("MANIFEST-000001"),
        log_file(&[manifest_edit(7, &[5], &[])]),
    );
    write(&leveldb.join("CURRENT"), "MANIFEST-000001\n");
    write(&leveldb.join("LOCK"), "");

    // Leftover v2 data from test runs: must be overwritten.
    let v2_data = root.join(r"Roaming\Commandeer");
    write(
        &v2_data.join("frecency.json"),
        r#"{"junk":{"visitCount":1,"lastVisitedAt":1}}"#,
    );
    write(
        &v2_data.join("notes.json"),
        r#"[{"id":"x","title":"agent","content":"test"}]"#,
    );

    let system = Arc::new(FakeSystem {
        run_value: Some(v1_exe.display().to_string()),
        protocol: Some(format!("\"{}\" \"%1\"", v1_exe.display())),
        autostart_calls: Mutex::new(0),
        close_calls: Mutex::new(Vec::new()),
    });
    let env = MigrationEnv {
        v1_data_dirs: vec![v1_data, root.join(r"Roaming\dev.commandeer.app")],
        v1_leveldb_dir: leveldb,
        v1_exe_paths: vec![root.join(r"Local\Commandeer\commandeer.exe")],
        v2_data_dir: v2_data,
        v2_cache_dir: root.join(r"Local\CommandeerCache"),
        work_dir: root.join("tmp"),
        own_exe: std::env::current_exe().ok(),
        takeover_allowed,
        system: system.clone(),
    };
    std::fs::create_dir_all(&env.work_dir).unwrap();
    Fixture {
        root,
        env,
        system,
        v1_exe,
        scripts,
    }
}

/// Every file under `dir` with its bytes (to prove v1's data is untouched).
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.insert(p.clone(), std::fs::read(&p).unwrap());
            }
        }
    }
    out
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
}

fn spawn_dummy(exe: &Path) -> std::process::Child {
    let ping =
        PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())).join(r"System32\PING.EXE");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::copy(ping, exe).unwrap();
    std::process::Command::new(exe)
        .args(["-n", "60", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
fn automatic_migration_with_takeover() {
    let f = fixture("auto", true);
    let mut dummy = spawn_dummy(&f.v1_exe);
    let v1_before = snapshot(&f.root.join(r"Roaming\dev.commandeer"));
    let ls_before = snapshot(&f.env.v1_leveldb_dir);
    assert!(needs_automatic(&f.env));

    let outcome = run_automatic(&f.env);
    assert!(outcome.v1_found);
    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    assert_eq!(
        outcome.toast(),
        Some(("Imported your Commandeer v1 settings".to_string(), false))
    );

    // Takeover: the dummy v1 was closed, start at login moved.
    assert!(dummy.try_wait().unwrap().is_some(), "dummy v1 must have been closed");
    assert_eq!(*f.system.autostart_calls.lock().unwrap(), 1);
    let targets = f.system.close_calls.lock().unwrap()[0].clone();
    assert_eq!(
        targets.len(),
        2,
        "fixed location + Run/protocol target (deduplicated): {targets:?}"
    );

    // v1 data untouched (byte for byte, LOCK included).
    assert_eq!(snapshot(&f.root.join(r"Roaming\dev.commandeer")), v1_before);
    assert_eq!(snapshot(&f.env.v1_leveldb_dir), ls_before);
    // The temp LevelDB copy is gone.
    assert_eq!(std::fs::read_dir(&f.env.work_dir).unwrap().count(), 0);

    // config.json
    let cfg: Config = serde_json::from_value(read_json(&f.env.v2_data_dir.join("config.json"))).unwrap();
    assert_eq!(cfg.scripts_dir, f.scripts.to_string_lossy().replace('\\', "/"));
    assert_eq!(cfg.theme, "My Theme");
    assert!((cfg.transparency - 0.003375).abs() < 1e-12);
    assert_eq!(cfg.palette_scale, 1.0);
    assert!(cfg.window_drag);
    assert!(!cfg.auto_update);
    assert_eq!(cfg.global_hotkey, "Ctrl+Space");
    assert_eq!(cfg.global_hotkey_game, "Alt+Space");
    assert_eq!(cfg.screenshot_hotkey, "Insert");
    assert!(cfg.game_mode, "the log's newer 'true' beats the table's 'false'");
    assert!(cfg.start_at_login);
    assert!(cfg.panel_enabled(panel_ids::SYSTEM_STATS));
    assert!(cfg.panel_enabled(panel_ids::CLAUDE));
    assert!(cfg.panel_enabled(panel_ids::CODEX));
    assert!(!cfg.panel_enabled(panel_ids::ANTIGRAVITY));

    // frecency.json: remapped, merged, dropped.
    let fr = read_json(&f.env.v2_data_dir.join("frecency.json"));
    let fr = fr.as_object().unwrap();
    let visits = |id: &str| fr.get(id).map(|e| e["visitCount"].as_u64().unwrap());
    assert_eq!(visits("script:Kill FiveM.bat"), Some(547));
    assert_eq!(visits("script:FiveM.lnk"), Some(841));
    assert_eq!(visits("script:Games"), Some(18));
    assert_eq!(visits("screenshot:take"), Some(11));
    assert_eq!(
        visits("builtin:settings"),
        Some(23 + 5),
        "settings:open merged (legacy weight 4.6 → 5)"
    );
    assert_eq!(visits("builtin:kill-process"), Some(194 + 2));
    assert_eq!(visits("note:n1"), Some(2));
    assert_eq!(visits("volume:mixer"), Some(33));
    assert_eq!(visits("settings:toggle-claude-usage"), Some(2));
    assert_eq!(fr["builtin:settings"]["lastVisitedAt"].as_f64(), Some(1783041769907.0));
    for gone in [
        "junk",
        "note:deleted",
        "folder:Tools",
        "script:Gone.bat",
        "script:Arena.code-workspace",
    ] {
        assert!(!fr.contains_key(gone), "{gone} should be dropped");
    }
    assert!(!fr.keys().any(|k| k.starts_with("app:") || k.starts_with("bookmark:")));
    assert_eq!(fr.len(), 9, "{:?}", fr.keys().collect::<Vec<_>>());

    // Notes replaced 1:1, themes copied (invalid one skipped).
    let notes = read_json(&f.env.v2_data_dir.join("notes.json"));
    assert_eq!(notes, read_json(&f.root.join(r"Roaming\dev.commandeer\notes.json")));
    assert!(f.env.v2_data_dir.join(r"themes\mine.json").is_file());
    assert!(!f.env.v2_data_dir.join(r"themes\broken.json").exists());

    // Usage caches: Claude/Codex converted, empty Antigravity skipped.
    let claude = read_json(&f.env.v2_cache_dir.join("claude-usage.json"));
    assert_eq!(claude["fetched_at"], 1797600000000i64);
    let kinds: Vec<&str> = claude["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["session", "weekly_all"]);
    let codex = read_json(&f.env.v2_cache_dir.join("codex-usage.json"));
    assert_eq!(codex["data"]["plan_type"], "plus");
    assert!(!f.env.v2_cache_dir.join("antigravity-usage.json").exists());

    // Marker: written, complete, never repeated, no note contents, no bookmark secrets.
    let marker_raw = std::fs::read_to_string(f.env.v2_data_dir.join(MARKER_FILE)).unwrap();
    assert!(!marker_raw.contains("hunter2"));
    assert!(!marker_raw.contains("SECRET"));
    let marker: Marker = serde_json::from_str(&marker_raw).unwrap();
    assert_eq!(marker.mode, "automatic");
    assert!(marker.takeover.performed && !marker.takeover.pending);
    assert!(marker.report["not_migrated"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["item"].as_str().unwrap().starts_with("overrides.json")));
    assert!(!needs_automatic(&f.env));
    let _ = dummy.kill();
}

#[test]
fn debug_builds_import_but_leave_the_takeover_pending() {
    let f = fixture("debug", false);
    let mut dummy = spawn_dummy(&f.v1_exe);
    let outcome = run_automatic(&f.env);
    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    assert!(dummy.try_wait().unwrap().is_none(), "debug builds never close v1");
    assert!(f.system.close_calls.lock().unwrap().is_empty());
    assert_eq!(*f.system.autostart_calls.lock().unwrap(), 0, "Run value untouched");
    let cfg: Config = serde_json::from_value(read_json(&f.env.v2_data_dir.join("config.json"))).unwrap();
    assert!(cfg.start_at_login, "imported so a release run applies it");
    let marker = read_marker(&f.env).unwrap().unwrap();
    assert!(marker.takeover.pending && !marker.takeover.performed);
    // Debug builds don't repeat it; the first release run does the takeover.
    assert!(!needs_automatic(&f.env));
    let release = MigrationEnv {
        takeover_allowed: true,
        ..f.env.clone()
    };
    assert!(needs_automatic(&release));
    let outcome = run_automatic(&release);
    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    assert!(dummy.try_wait().unwrap().is_some());
    assert_eq!(*f.system.autostart_calls.lock().unwrap(), 1);
    assert!(!needs_automatic(&release));
    let _ = dummy.kill();
}

#[test]
fn dry_run_changes_nothing_and_reports_everything() {
    let f = fixture("dry", true);
    let mut dummy = spawn_dummy(&f.v1_exe);
    let before = snapshot(&f.root);
    let out = dry_run_json(&f.env);
    assert_eq!(snapshot(&f.root), before);
    assert!(dummy.try_wait().unwrap().is_none(), "dry run never kills");
    assert_eq!(*f.system.autostart_calls.lock().unwrap(), 0);
    assert!(f.system.close_calls.lock().unwrap().is_empty());
    assert!(!out.contains("hunter2"), "note contents never printed");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["automatic_migration_on_next_start"], true);
    assert_eq!(v["config"]["theme"], "My Theme");
    assert_eq!(v["notes"]["count"], 2);
    assert_eq!(v["frecency"]["v2_entries"], 9);
    assert_eq!(v["takeover"]["running_v1"].as_array().unwrap().len(), 1);
    assert_eq!(v["sources"]["local_storage_origin"], ORIGIN);
    assert!(v["scripts"]["v2_ids"]
        .as_array()
        .unwrap()
        .contains(&json!("script:Games/Arena.bat")));
    let _ = dummy.kill();
}

#[test]
fn live_reimport_goes_through_the_config_store() {
    let f = fixture("live", false);
    let ctx = Ctx::new(
        ConfigStore::in_memory(Config {
            theme: "Light".into(),
            ..Config::default()
        }),
        Arc::new(NullUi),
    );
    let outcome = run_manual_live(&f.env, &ctx);
    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
    let cfg = ctx.config.get();
    assert_eq!(cfg.theme, "My Theme");
    assert!(cfg.game_mode && cfg.window_drag);
    assert!(!cfg.start_at_login, "debug build keeps start at login as it was");
    // Usage caches are left to the running panels; no takeover.
    assert!(!f.env.v2_cache_dir.join("claude-usage.json").exists());
    assert!(f.system.close_calls.lock().unwrap().is_empty());
    assert_eq!(read_marker(&f.env).unwrap().unwrap().mode, "manual");
}

#[test]
fn legacy_data_dir_only_when_current_is_missing() {
    let f = fixture("legacy", true);
    let legacy = f.env.v1_data_dirs[1].clone();
    write(
        &legacy.join("config.json"),
        r#"{"scripts_dir":"C:/x","theme":"One Dark"}"#,
    );
    assert_eq!(plan(&f.env).config.unwrap().theme, "My Theme");
    std::fs::remove_dir_all(&f.env.v1_data_dirs[0]).unwrap();
    let p = plan(&f.env);
    assert_eq!(p.config.unwrap().theme, "One Dark");
    assert_eq!(
        p.sources.v1_data_dir.as_deref(),
        Some(legacy.to_string_lossy().as_ref())
    );
}

#[test]
fn nothing_to_import_without_v1() {
    let f = fixture("none", true);
    std::fs::remove_dir_all(f.root.join("Roaming").join("dev.commandeer")).unwrap();
    std::fs::remove_dir_all(f.root.join("Local").join("dev.commandeer")).unwrap();
    let env = MigrationEnv {
        system: Arc::new(FakeSystem {
            run_value: None,
            protocol: None,
            autostart_calls: Mutex::new(0),
            close_calls: Mutex::new(Vec::new()),
        }),
        ..f.env.clone()
    };
    let outcome = run_automatic(&env);
    assert!(!outcome.v1_found);
    assert_eq!(outcome.toast(), None);
    // v2's data is left alone, and the migration isn't attempted again.
    assert_eq!(read_json(&env.v2_data_dir.join("notes.json"))[0]["id"], "x");
    assert!(!env.v2_data_dir.join("config.json").exists());
    assert!(!needs_automatic(&env));
}
