//! Pure v1 → v2 mapping: config fields, localStorage flags and frecency ids.
//! Everything here is deterministic and side-effect free (see `mod.rs` for I/O).
//!
//! v1 sources: `src-tauri/src/commands/config.rs` (`AppConfig`, `Option`
//! fields with defaults applied at use), `shortcuts.rs` (Windows defaults
//! `Ctrl+Space` / `Alt+Space` / `Insert`), `src/App.tsx` (localStorage flags),
//! `src/lib/frecency.ts` (frecency shape + legacy `{weight, last}` shape),
//! `src/commands/index.ts`, `src/providers/*.ts`, `src/commands/settings.ts` (ids).

use std::collections::{BTreeMap, BTreeSet};

use commandeer_core::config::{
    panel_ids, DEFAULT_GAME_HOTKEY, DEFAULT_HOTKEY, DEFAULT_SCREENSHOT_HOTKEY, DEFAULT_THEME,
};
use serde::Serialize;
use serde_json::Value;

/// v1 hotkey defaults on Windows (`shortcuts.rs`); identical to v2's.
pub const V1_DEFAULT_HOTKEY: &str = "Ctrl+Space";
pub const V1_DEFAULT_GAME_HOTKEY: &str = "Alt+Space";
pub const V1_DEFAULT_SCREENSHOT_HOTKEY: &str = "Insert";

/// localStorage keys (v1 `src/App.tsx`, `lib/frecency.ts`, usage panels).
pub mod keys {
    pub const GAME_MODE: &str = "commandeer:gamemode";
    pub const SYSTEM_STATS: &str = "commandeer:system-stats-visible";
    pub const CLAUDE_VISIBLE: &str = "commandeer:claude-usage-visible";
    pub const CODEX_VISIBLE: &str = "commandeer:codex-usage-visible";
    pub const ANTIGRAVITY_VISIBLE: &str = "commandeer:antigravity-usage-visible";
    pub const WEB_SEARCH: &str = "commandeer:web-search-visible";
    pub const FRECENCY: &str = "commandeer:frecency";
    pub const CLAUDE_CACHE: &str = "commandeer:claude-usage";
    pub const CODEX_CACHE: &str = "commandeer:codex-usage";
    pub const ANTIGRAVITY_CACHE: &str = "commandeer:antigravity-usage";
    pub const CONFIRM_SUPPRESSED: &str = "commandeer:confirm-suppressed";
}

// ── hotkeys ────────────────────────────────────────────────────────────────

/// Convert a v1 accelerator to v2's canonical form (what `format_hotkey`
/// produces and the hotkey parser reads back). v1 stored `Ctrl+Space`-style
/// strings already; Electron/Tauri-style aliases are accepted anyway.
pub fn convert_hotkey(v1: &str) -> Result<String, String> {
    let s = v1.trim();
    if s.is_empty() {
        return Ok(String::new());
    }
    let parts: Vec<String> = s
        .split('+')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| match p.to_ascii_lowercase().as_str() {
            "commandorcontrol" | "cmdorctrl" | "commandorctrl" | "cmdorcontrol" => "Ctrl".to_string(),
            "option" | "altgr" => "Alt".to_string(),
            "command" | "super" | "meta" | "cmd" => "Win".to_string(),
            _ => p.to_string(),
        })
        .collect();
    let combo = crate::hotkey::parse(&parts.join("+"))?;
    commandeer_ui::format_hotkey(
        combo.vk,
        commandeer_ui::HotkeyMods {
            ctrl: combo.ctrl,
            alt: combo.alt,
            shift: combo.shift,
            win: combo.win,
        },
    )
    .ok_or_else(|| format!("\"{s}\" has no key"))
}

// ── config ─────────────────────────────────────────────────────────────────

/// Where one v2 setting came from (for the report).
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct FieldSource {
    pub field: String,
    pub value: Value,
    pub source: String,
}

/// v1 inputs the config mapping needs.
#[derive(Debug, Default)]
pub struct ConfigInputs<'a> {
    /// Parsed v1 `config.json` (`None` if missing / unreadable).
    pub config: Option<&'a Value>,
    /// Decoded localStorage of v1's origin (`None` if unreadable).
    pub local_storage: Option<&'a BTreeMap<String, String>>,
    /// Whether v1's `Run` value exists.
    pub autostart: bool,
    /// v2's default scripts dir, used when v1 had none configured.
    pub default_scripts_dir: String,
}

fn get_str<'a>(cfg: Option<&'a Value>, key: &str) -> Option<&'a str> {
    cfg?.get(key)?.as_str()
}
fn get_f64(cfg: Option<&Value>, key: &str) -> Option<f64> {
    cfg?.get(key)?.as_f64()
}
fn get_bool(cfg: Option<&Value>, key: &str) -> Option<bool> {
    cfg?.get(key)?.as_bool()
}

/// Build the v2 config from v1's sources. Returns the config, per-field
/// sources and warnings.
pub fn map_config(input: &ConfigInputs) -> (commandeer_core::Config, Vec<FieldSource>, Vec<String>) {
    let cfg = input.config;
    let ls = input.local_storage;
    let mut out = commandeer_core::Config::default();
    let mut src = Vec::new();
    let mut warn = Vec::new();
    let mut note = |field: &str, value: Value, source: String| {
        src.push(FieldSource {
            field: field.into(),
            value,
            source,
        })
    };
    let from_cfg = |key: &str| format!("config.json {key}");
    let absent = |key: &str, default: &str| format!("config.json {key} absent \u{2192} v1 default {default}");

    // scripts_dir: kept exactly as v1 stored it (v2 accepts `/`).
    match get_str(cfg, "scripts_dir").map(str::trim).filter(|s| !s.is_empty()) {
        Some(dir) => {
            out.scripts_dir = dir.to_string();
            note("scripts_dir", dir.into(), from_cfg("scripts_dir"));
        }
        None => {
            out.scripts_dir = input.default_scripts_dir.clone();
            note(
                "scripts_dir",
                out.scripts_dir.clone().into(),
                "config.json scripts_dir empty \u{2192} default folder".into(),
            );
        }
    }

    // theme: legacy "dark"/"light" resolve like v1's LEGACY_NAMES.
    match get_str(cfg, "theme").filter(|s| !s.trim().is_empty()) {
        Some(theme) => {
            let resolved = match theme.to_ascii_lowercase().as_str() {
                "dark" => DEFAULT_THEME.to_string(),
                "light" => "Light".to_string(),
                _ => theme.to_string(),
            };
            out.theme = resolved.clone();
            note("theme", resolved.into(), from_cfg("theme"));
        }
        None => {
            out.theme = DEFAULT_THEME.into();
            note("theme", DEFAULT_THEME.into(), absent("theme", DEFAULT_THEME));
        }
    }

    match get_f64(cfg, "transparency") {
        Some(t) => {
            let clamped = t.clamp(0.0, 0.9);
            if (clamped - t).abs() > f64::EPSILON {
                warn.push(format!("transparency {t} is outside v2's range; using {clamped}"));
            }
            out.transparency = clamped;
            note("transparency", clamped.into(), from_cfg("transparency"));
        }
        None => {
            out.transparency = 0.0;
            note("transparency", 0.0.into(), absent("transparency", "0"));
        }
    }

    match get_f64(cfg, "palette_scale") {
        Some(s) if (0.5..=1.5).contains(&s) => {
            out.palette_scale = s;
            note("palette_scale", s.into(), from_cfg("palette_scale"));
        }
        Some(s) => {
            warn.push(format!("palette_scale {s} is outside 0.5–1.5; using 1.0"));
            out.palette_scale = 1.0;
            note(
                "palette_scale",
                1.0.into(),
                "config.json palette_scale out of range".into(),
            );
        }
        None => {
            out.palette_scale = 1.0;
            note("palette_scale", 1.0.into(), absent("palette_scale", "1.0"));
        }
    }

    let flag =
        |key: &str, default: bool, out_field: &mut bool, note: &mut dyn FnMut(&str, Value, String)| match get_bool(
            cfg, key,
        ) {
            Some(v) => {
                *out_field = v;
                note(key, v.into(), from_cfg(key));
            }
            None => {
                *out_field = default;
                note(key, default.into(), absent(key, &default.to_string()));
            }
        };
    // window_drag: None/false = off. auto_update: None/true = on.
    flag("window_drag", false, &mut out.window_drag, &mut note);
    flag("auto_update", true, &mut out.auto_update, &mut note);

    for (key, default, slot) in [
        ("global_hotkey", V1_DEFAULT_HOTKEY, &mut out.global_hotkey),
        (
            "global_hotkey_game",
            V1_DEFAULT_GAME_HOTKEY,
            &mut out.global_hotkey_game,
        ),
        (
            "screenshot_hotkey",
            V1_DEFAULT_SCREENSHOT_HOTKEY,
            &mut out.screenshot_hotkey,
        ),
    ] {
        let v2_default = match key {
            "global_hotkey" => DEFAULT_HOTKEY,
            "global_hotkey_game" => DEFAULT_GAME_HOTKEY,
            _ => DEFAULT_SCREENSHOT_HOTKEY,
        };
        let (raw, origin) = match get_str(cfg, key) {
            Some(v) => (v.to_string(), from_cfg(key)),
            None => (default.to_string(), absent(key, default)),
        };
        // v1 never let the palette hotkeys be empty; an empty screenshot hotkey means none.
        let raw = if raw.trim().is_empty() && key != "screenshot_hotkey" {
            default.to_string()
        } else {
            raw
        };
        match convert_hotkey(&raw) {
            Ok(v) => {
                *slot = v.clone();
                note(key, v.into(), origin);
            }
            Err(e) => {
                warn.push(format!(
                    "{key} \"{raw}\" isn't a valid hotkey ({e}); using {v2_default}"
                ));
                *slot = v2_default.to_string();
                note(
                    key,
                    v2_default.into(),
                    format!("{origin} (invalid \u{2192} v2 default)"),
                );
            }
        }
    }

    // localStorage flags (v1 App.tsx).
    let ls_get = |k: &str| ls.and_then(|m| m.get(k)).map(String::as_str);
    let ls_note = |k: &str| match ls {
        None => format!("localStorage unreadable \u{2192} v1 default for {k}"),
        Some(m) if m.contains_key(k) => format!("localStorage {k}"),
        Some(_) => format!("localStorage {k} absent \u{2192} v1 default"),
    };
    out.game_mode = ls_get(keys::GAME_MODE) == Some("true");
    note("game_mode", out.game_mode.into(), ls_note(keys::GAME_MODE));
    for (panel, key, default_on) in [
        (panel_ids::SYSTEM_STATS, keys::SYSTEM_STATS, true),
        (panel_ids::CLAUDE, keys::CLAUDE_VISIBLE, false),
        (panel_ids::CODEX, keys::CODEX_VISIBLE, false),
        (panel_ids::ANTIGRAVITY, keys::ANTIGRAVITY_VISIBLE, false),
    ] {
        // System stats: on unless 'false'. The usage panels: off unless 'true'.
        let on = if default_on {
            ls_get(key) != Some("false")
        } else {
            ls_get(key) == Some("true")
        };
        out.panels.insert(panel.to_string(), on);
        note(&format!("panels.{panel}"), on.into(), ls_note(key));
    }

    out.start_at_login = input.autostart;
    note(
        "start_at_login",
        input.autostart.into(),
        if input.autostart {
            "v1's Run value exists".into()
        } else {
            "no v1 Run value".into()
        },
    );
    (out, src, warn)
}

// ── frecency ───────────────────────────────────────────────────────────────

/// One frecency entry in v1's / v2's shape.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub visit_count: u32,
    pub last_visited_at: f64,
}

/// Parse v1's `commandeer:frecency` value like v1's `migrate()`: current
/// `{visitCount, lastVisitedAt}` entries, legacy `{weight, last}` entries
/// (visits = max(1, round(weight))), anything else dropped.
pub fn parse_v1_frecency(raw: &str) -> Result<BTreeMap<String, Entry>, String> {
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("frecency JSON: {e}"))?;
    let obj = v.as_object().ok_or("frecency is not an object")?;
    let mut out = BTreeMap::new();
    for (id, e) in obj {
        let num = |k: &str| e.get(k).and_then(Value::as_f64);
        if let (Some(count), Some(last)) = (num("visitCount"), num("lastVisitedAt")) {
            out.insert(
                id.clone(),
                Entry {
                    visit_count: count.max(0.0).min(u32::MAX as f64) as u32,
                    last_visited_at: last,
                },
            );
        } else if let (Some(weight), Some(last)) = (num("weight"), num("last")) {
            out.insert(
                id.clone(),
                Entry {
                    visit_count: weight.round().max(1.0).min(u32::MAX as f64) as u32,
                    last_visited_at: last,
                },
            );
        }
    }
    Ok(out)
}

/// v1 ids whose v2 id differs.
pub const RENAMED: &[(&str, &str)] = &[
    ("builtin:screenshot", "screenshot:take"),
    // Settings root before v1 renamed it (v1 commit d8265c8).
    ("settings:open", "builtin:settings"),
    // Kill Process root before v1 renamed it (v1 commit cdb15b5).
    ("process:kill", "builtin:kill-process"),
];

/// v1 ids that are identical in v2.
pub const SAME: &[&str] = &[
    "builtin:settings",
    "builtin:kill-process",
    "builtin:timezones",
    "timezones:input",
    "volume:mixer",
    "volume:set",
    "volume:mute-toggle",
    "volume:devices",
    "system:dark-mode-on",
    "system:dark-mode-off",
    "note:add",
    "note:remove",
];

/// Dynamic ids built the same way in both versions (prefix + runtime key:
/// process name, Core Audio endpoint id, theme name).
pub const SAME_PREFIX: &[&str] = &["process:", "volume:device:", "volume:slider:", "theme:"];

/// v1 ids (exact, or prefix when ending in `:`) of features v2 removed.
pub const REMOVED: &[(&str, &str)] = &[
    ("app:", "application launcher"),
    ("bookmark:", "browser bookmarks"),
    ("builtin:calculator", "calculator"),
    ("calculator:", "calculator"),
    ("clipboard:", "clipboard history"),
    ("monitor-input:", "switch monitor input"),
    ("quicklink:", "quick links"),
    ("snippet:", "snippets"),
    ("system:lock", "system power actions"),
    ("system:sleep", "system power actions"),
    ("system:hibernate", "system power actions"),
    ("system:restart", "system power actions"),
    ("system:shutdown", "system power actions"),
    ("system:logout", "system power actions"),
    ("system:empty-trash", "system power actions"),
    ("builtin:search", "web search"),
    ("search-input", "web search"),
    ("fallback:", "web-search fallback"),
    ("file:", "file search"),
    ("search-roots:", "file search"),
    ("style:", "UI styles"),
    ("window-mgmt:", "window snapping commands"),
    ("builtin:guide", "Commandeer Guide (already removed in v1)"),
    ("overrides:", "Ctrl+K action panel"),
    ("permissions:", "macOS permissions page"),
];

/// v1's built-in group folders (`folder:<group>`); v2 has no group folders.
pub const V1_GROUP_FOLDERS: &[&str] = &["Apps", "Notes", "Quick Links", "Snippets", "System", "Tools"];

/// What the id mapping needs to know about v2.
#[derive(Debug, Default)]
pub struct IdContext {
    /// v1's scripts directory as v1 stored it (script ids embed it).
    pub v1_scripts_dir: String,
    /// `script:<rel>` ids v2 produces for the scripts folder (scripts and folders).
    pub v2_script_ids: BTreeSet<String>,
    /// Whether the scripts folder could be scanned (if not, script ids are kept unverified).
    pub scripts_scanned: bool,
    /// Ids of the imported notes.
    pub note_ids: BTreeSet<String>,
    /// Every v2 Settings row id.
    pub v2_settings_ids: BTreeSet<String>,
}

fn norm_path(p: &str) -> String {
    p.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

/// Map one v1 id to its v2 id, or say why it was dropped.
pub fn map_id(id: &str, cx: &IdContext) -> Result<String, String> {
    if let Some((_, to)) = RENAMED.iter().find(|(from, _)| *from == id) {
        return Ok((*to).to_string());
    }
    if SAME.contains(&id) {
        return Ok(id.to_string());
    }
    for (pat, feature) in REMOVED {
        let hit = if pat.ends_with(':') {
            id.starts_with(pat)
        } else {
            id == *pat || id.starts_with(&format!("{pat}:"))
        };
        if hit {
            return Err(format!("removed in v2: {feature}"));
        }
    }
    if let Some(rest) = id.strip_prefix("note:") {
        let note = rest.strip_prefix("remove:").unwrap_or(rest);
        return if cx.note_ids.contains(note) {
            Ok(id.to_string())
        } else {
            Err("note no longer exists".into())
        };
    }
    if id.starts_with("settings:") {
        return if cx.v2_settings_ids.contains(id) {
            Ok(id.to_string())
        } else {
            Err("setting removed in v2".into())
        };
    }
    if let Some(name) = id.strip_prefix("folder:") {
        let v2 = format!("script:{name}");
        if !cx.scripts_scanned || cx.v2_script_ids.contains(&v2) {
            return Ok(v2);
        }
        return Err(if V1_GROUP_FOLDERS.contains(&name) {
            "v1 built-in group folder (v2 has no group folders)".into()
        } else {
            "folder is no longer in the scripts folder".into()
        });
    }
    if let Some(path) = id.strip_prefix("script:") {
        if path.ends_with(":confirm") {
            return Err("v1 confirmation step".into());
        }
        let root = norm_path(&cx.v1_scripts_dir);
        let full = path.replace('\\', "/");
        let lower = full.to_lowercase();
        let rel = match lower.strip_prefix(&root).and_then(|r| r.strip_prefix('/')) {
            Some(_) if !root.is_empty() => &full[root.len() + 1..],
            _ => return Err("script is outside the scripts folder".into()),
        };
        let v2 = format!("script:{rel}");
        if !cx.scripts_scanned || cx.v2_script_ids.contains(&v2) {
            return Ok(v2);
        }
        return Err("script is no longer in the scripts folder (or its type isn't supported in v2)".into());
    }
    if SAME_PREFIX.iter().any(|p| id.starts_with(p)) {
        return Ok(id.to_string());
    }
    Err("unknown v1 id".into())
}

/// One row of the id report.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct IdMapping {
    pub v1: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub v2: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dropped: Option<String>,
    pub visits: u32,
}

/// Remap every id; entries landing on the same v2 id are merged (visits
/// summed, newest timestamp kept).
pub fn map_frecency(v1: &BTreeMap<String, Entry>, cx: &IdContext) -> (BTreeMap<String, Entry>, Vec<IdMapping>) {
    let mut out: BTreeMap<String, Entry> = BTreeMap::new();
    let mut report = Vec::new();
    for (id, e) in v1 {
        match map_id(id, cx) {
            Ok(v2) => {
                out.entry(v2.clone())
                    .and_modify(|x| {
                        x.visit_count = x.visit_count.saturating_add(e.visit_count);
                        x.last_visited_at = x.last_visited_at.max(e.last_visited_at);
                    })
                    .or_insert(*e);
                report.push(IdMapping {
                    v1: id.clone(),
                    v2: Some(v2),
                    dropped: None,
                    visits: e.visit_count,
                });
            }
            Err(why) => report.push(IdMapping {
                v1: id.clone(),
                v2: None,
                dropped: Some(why),
                visits: e.visit_count,
            }),
        }
    }
    (out, report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hotkeys_convert_to_the_v2_format() {
        assert_eq!(convert_hotkey("Ctrl+Space").unwrap(), "Ctrl+Space");
        assert_eq!(convert_hotkey("ctrl + space").unwrap(), "Ctrl+Space");
        assert_eq!(convert_hotkey("CommandOrControl+Space").unwrap(), "Ctrl+Space");
        assert_eq!(convert_hotkey("CmdOrCtrl+Shift+k").unwrap(), "Ctrl+Shift+K");
        assert_eq!(convert_hotkey("shift+alt+F13").unwrap(), "Alt+Shift+F13");
        assert_eq!(convert_hotkey("Super+ins").unwrap(), "Win+Insert");
        assert_eq!(convert_hotkey("insert").unwrap(), "Insert");
        assert_eq!(convert_hotkey("Alt+.").unwrap(), "Alt+Period");
        assert_eq!(convert_hotkey("  ").unwrap(), "");
        assert!(convert_hotkey("Ctrl+Nope").is_err());
        // Round trip through the app's parser.
        for s in ["Ctrl+Space", "Alt+Shift+F13", "Win+Insert", "Ctrl+Comma"] {
            assert_eq!(convert_hotkey(&convert_hotkey(s).unwrap()).unwrap(), s);
        }
    }

    fn inputs<'a>(cfg: &'a Value, ls: Option<&'a BTreeMap<String, String>>) -> ConfigInputs<'a> {
        ConfigInputs {
            config: Some(cfg),
            local_storage: ls,
            autostart: true,
            default_scripts_dir: "D:\\default".into(),
        }
    }

    #[test]
    fn config_maps_the_live_v1_file_one_to_one() {
        // The user's real v1 config.json (hotkeys absent → v1 defaults).
        let cfg = json!({"scripts_dir":"C:/dev/commandeer/commands","search_paths":[],"theme":"Tokyo Night",
            "transparency":0.003375,"window_drag":true,"per_monitor_alt_tab":false,"palette_scale":1.0,
            "ui_style":"Default","auto_update":false});
        let ls: BTreeMap<String, String> = [
            (keys::GAME_MODE, "true"),
            (keys::CLAUDE_VISIBLE, "true"),
            (keys::CODEX_VISIBLE, "true"),
            (keys::ANTIGRAVITY_VISIBLE, "false"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let (c, src, warn) = map_config(&inputs(&cfg, Some(&ls)));
        assert!(warn.is_empty(), "{warn:?}");
        assert_eq!(c.scripts_dir, "C:/dev/commandeer/commands");
        assert_eq!(c.theme, "Tokyo Night");
        assert!((c.transparency - 0.003375).abs() < 1e-12);
        assert_eq!(c.palette_scale, 1.0);
        assert!(c.window_drag);
        assert!(!c.auto_update);
        assert_eq!(
            (
                c.global_hotkey.as_str(),
                c.global_hotkey_game.as_str(),
                c.screenshot_hotkey.as_str()
            ),
            ("Ctrl+Space", "Alt+Space", "Insert")
        );
        assert!(c.game_mode);
        assert!(c.start_at_login);
        assert!(c.panel_enabled(panel_ids::SYSTEM_STATS), "absent → v1 default on");
        assert!(c.panel_enabled(panel_ids::CLAUDE));
        assert!(c.panel_enabled(panel_ids::CODEX));
        assert!(!c.panel_enabled(panel_ids::ANTIGRAVITY));
        assert!(src
            .iter()
            .any(|s| s.field == "global_hotkey" && s.source.contains("absent")));
    }

    #[test]
    fn config_defaults_and_odd_values() {
        let cfg = json!({"scripts_dir":"", "theme":"dark", "transparency": 1.0, "palette_scale": 3.0,
            "global_hotkey":"CommandOrControl+Shift+Space", "global_hotkey_game":"Bogus+Key", "screenshot_hotkey":""});
        let (c, _, warn) = map_config(&ConfigInputs {
            config: Some(&cfg),
            local_storage: None,
            autostart: false,
            default_scripts_dir: "D:\\default".into(),
        });
        assert_eq!(c.scripts_dir, "D:\\default");
        assert_eq!(c.theme, DEFAULT_THEME);
        assert_eq!(c.transparency, 0.9);
        assert_eq!(c.palette_scale, 1.0);
        assert_eq!(c.global_hotkey, "Ctrl+Shift+Space");
        assert_eq!(c.global_hotkey_game, DEFAULT_GAME_HOTKEY);
        assert_eq!(c.screenshot_hotkey, "", "an empty v1 screenshot hotkey stays empty");
        assert!(!c.window_drag, "absent → off");
        assert!(c.auto_update, "absent → on");
        assert!(!c.game_mode);
        assert!(c.panel_enabled(panel_ids::SYSTEM_STATS));
        assert!(!c.panel_enabled(panel_ids::CLAUDE));
        assert!(!c.start_at_login);
        assert_eq!(warn.len(), 3, "{warn:?}");
        // "light" maps too; system stats can be off.
        let ls: BTreeMap<String, String> = [(keys::SYSTEM_STATS.to_string(), "false".to_string())].into();
        let (c, _, _) = map_config(&inputs(&json!({"theme":"LIGHT"}), Some(&ls)));
        assert_eq!(c.theme, "Light");
        assert!(!c.panel_enabled(panel_ids::SYSTEM_STATS));
    }

    #[test]
    fn frecency_shapes() {
        let raw = r#"{"a":{"visitCount":3,"lastVisitedAt":10},"b":{"weight":2.6,"last":5},
                      "c":{"weight":0.2,"last":7},"d":null,"e":{"junk":1}}"#;
        let f = parse_v1_frecency(raw).unwrap();
        assert_eq!(f.len(), 3);
        assert_eq!(
            f["a"],
            Entry {
                visit_count: 3,
                last_visited_at: 10.0
            }
        );
        assert_eq!(
            f["b"],
            Entry {
                visit_count: 3,
                last_visited_at: 5.0
            }
        );
        assert_eq!(f["c"].visit_count, 1);
        assert!(parse_v1_frecency("[]").is_err());
        assert!(parse_v1_frecency("{").is_err());
    }

    fn cx() -> IdContext {
        IdContext {
            v1_scripts_dir: "C:/dev/commandeer/commands".into(),
            v2_script_ids: [
                "script:Arena.bat",
                "script:FiveM.lnk",
                "script:Kill FiveM.bat",
                "script:Games",
            ]
            .map(String::from)
            .into(),
            scripts_scanned: true,
            note_ids: ["n1".to_string()].into(),
            v2_settings_ids: ["settings:toggle-claude-usage", "settings:toggle-game-mode"]
                .map(String::from)
                .into(),
        }
    }

    #[test]
    fn ids_map_like_the_table() {
        let cx = cx();
        let ok = |id: &str| map_id(id, &cx).unwrap();
        assert_eq!(ok("builtin:screenshot"), "screenshot:take");
        assert_eq!(ok("settings:open"), "builtin:settings");
        assert_eq!(ok("process:kill"), "builtin:kill-process");
        assert_eq!(ok("builtin:kill-process"), "builtin:kill-process");
        assert_eq!(ok("process:kill:fivem_roslauncher"), "process:kill:fivem_roslauncher");
        assert_eq!(
            ok("volume:device:{0.0.0.00000000}.{abc}"),
            "volume:device:{0.0.0.00000000}.{abc}"
        );
        assert_eq!(
            ok("script:C:/dev/commandeer/commands/Kill FiveM.bat"),
            "script:Kill FiveM.bat"
        );
        assert_eq!(
            ok("script:c:\\dev\\Commandeer\\commands\\FiveM.lnk"),
            "script:FiveM.lnk"
        );
        assert_eq!(ok("folder:Games"), "script:Games");
        assert_eq!(ok("note:n1"), "note:n1");
        assert_eq!(ok("note:remove:n1"), "note:remove:n1");
        assert_eq!(ok("settings:toggle-game-mode"), "settings:toggle-game-mode");
        assert_eq!(ok("theme:One Dark"), "theme:One Dark");
        let why = |id: &str| map_id(id, &cx).unwrap_err();
        assert!(why("app:shell:AppsFolder\\Chrome").contains("application launcher"));
        assert!(why("system:restart").contains("power"));
        assert!(why("system:restart:confirm").contains("power"));
        assert!(why("builtin:calculator").contains("calculator"));
        assert!(why("window-mgmt:left").contains("snapping"));
        assert!(why("fallback:web").contains("fallback"));
        assert!(why("folder:Tools").contains("group folder"));
        assert!(why("folder:Gone").contains("no longer"));
        assert!(why("script:C:/dev/commandeer/commands/Arena/Arena.bat").contains("no longer"));
        assert!(why("script:C:/elsewhere/x.bat").contains("outside"));
        assert!(why("script:C:/dev/commandeer/commands/Arena.bat:confirm").contains("confirmation"));
        assert!(why("note:gone").contains("note"));
        assert!(why("settings:choose-style").contains("setting removed"));
        assert!(why("whatever:else").contains("unknown"));
        // An unscannable scripts folder keeps mapped script ids unverified.
        let loose = IdContext {
            scripts_scanned: false,
            ..cx
        };
        assert_eq!(
            map_id("script:C:/dev/commandeer/commands/x/y.ps1", &loose).unwrap(),
            "script:x/y.ps1"
        );
    }

    #[test]
    fn merging_sums_visits_and_keeps_the_newest_time() {
        let v1: BTreeMap<String, Entry> = [
            ("builtin:settings", 23, 100.0),
            ("settings:open", 5, 300.0),
            ("builtin:screenshot", 11, 50.0),
            ("app:x", 9, 1.0),
        ]
        .into_iter()
        .map(|(k, n, t)| {
            (
                k.to_string(),
                Entry {
                    visit_count: n,
                    last_visited_at: t,
                },
            )
        })
        .collect();
        let (out, report) = map_frecency(&v1, &cx());
        assert_eq!(out.len(), 2);
        assert_eq!(
            out["builtin:settings"],
            Entry {
                visit_count: 28,
                last_visited_at: 300.0
            }
        );
        assert_eq!(out["screenshot:take"].visit_count, 11);
        assert_eq!(report.len(), 4);
        assert_eq!(report.iter().filter(|r| r.dropped.is_some()).count(), 1);
    }

    /// Every v2 id the tables map to exists in the v2 providers.
    #[test]
    fn table_targets_exist_in_v2() {
        use commandeer_core::{ConfigStore, Ctx, NullUi, Provider};
        use std::sync::Arc;
        let ctx = Ctx::new(
            ConfigStore::in_memory(commandeer_core::Config::default()),
            Arc::new(NullUi),
        );
        let mut providers: Vec<Arc<dyn Provider>> = commandeer_system::providers();
        providers.push(commandeer_screenshot::provider());
        providers.push(Arc::new(commandeer_usage::tools::ToolsProvider));
        providers.push(crate::settings::provider());
        let mut root: BTreeSet<String> = providers.iter().flat_map(|p| p.commands(&ctx)).map(|i| i.id).collect();
        // Notes' fixed rows (the provider itself reads the real data folder).
        root.extend(["note:add".to_string(), "note:remove".to_string()]);
        // Step ids that v1 also recorded.
        let steps = ["timezones:input", "volume:devices"];
        for (_, to) in RENAMED {
            assert!(root.contains(*to), "{to} is not a v2 root id");
        }
        for id in SAME {
            assert!(root.contains(*id) || steps.contains(id), "{id} is not a v2 id");
        }
        for id in crate::settings::settings_items(&commandeer_core::Config::default())
            .iter()
            .map(|i| i.id.as_str())
        {
            assert!(id.starts_with("settings:"));
        }
    }
}
