//! Settings (port of v1 `src/commands/settings.ts`, minus everything v2
//! removed: style chooser, file-search roots, web search command, per-monitor
//! Alt+Tab, macOS permissions/diagnostics, Ctrl+K overrides). Ids, labels,
//! sublabels and icons follow v1; v2 adds Test Screenshot Capture (from v1's
//! diagnostics page), Reset to Defaults, Quit and an About row. "Automatic
//! Updates" is hidden until the updater lands.
//!
//! Toggles show their state as an On/Off accessory (their sublabel describes
//! the setting instead of v1's "On — …" prefix) and return `StepResult::Reload`;
//! sub-steps return `Pop`, and the UI re-queries the revealed list.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use commandeer_core::config::{panel_ids, DEFAULT_GAME_HOTKEY, DEFAULT_HOTKEY, DEFAULT_SCREENSHOT_HOTKEY};
use commandeer_core::{
    paths, shell, Accessory, Color, Config, Confirm, Ctx, Icon, Item, Preview, Provider, Step, StepKind, StepResult,
    Theme,
};

use crate::hotkey::{self, Slot};

/// Root command id (v1's, so v1 deep links keep working).
pub const SETTINGS_ID: &str = commandeer_core::SETTINGS_COMMAND_ID;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const ON: Color = Color::rgba(158.0 / 255.0, 206.0 / 255.0, 106.0 / 255.0, 1.0);
const OFF: Color = Color::rgba(0.55, 0.55, 0.6, 1.0);

pub struct SettingsProvider;

pub fn provider() -> Arc<dyn Provider> {
    Arc::new(SettingsProvider)
}

impl Provider for SettingsProvider {
    fn id(&self) -> &str {
        "settings"
    }

    fn commands(&self, _ctx: &Ctx) -> Vec<Item> {
        // Search-only: the front page holds only the user's own commands;
        // Settings is one word away and in the tray menu.
        vec![Item::new(SETTINGS_ID, "Settings")
            .search_only()
            .sublabel("Configure Commandeer")
            .named_icon("gear")
            .keywords([
                "settings",
                "config",
                "preferences",
                "theme",
                "transparency",
                "scale",
                "hotkey",
                "scripts",
                "directory",
            ])
            .action_label("Open Settings")
            .opens(|_| settings_step())]
    }
}

fn on_off(on: bool) -> &'static str {
    if on {
        "On"
    } else {
        "Off"
    }
}

fn state(on: bool) -> Accessory {
    Accessory {
        text: Some(on_off(on).into()),
        icon: None,
        color: Some(if on { ON } else { OFF }),
    }
}

fn or_default<'a>(value: &'a str, default: &'a str) -> &'a str {
    if value.trim().is_empty() {
        default
    } else {
        value
    }
}

/// v1 stored transparency cubically eased: slider % = cbrt(t) × 100.
fn transparency_percent(t: f64) -> f64 {
    (t.max(0.0).cbrt() * 100.0).round()
}

fn toggle(id: &str, label: &str, sublabel: String, icon: &str, on: bool) -> Item {
    Item::new(id, label)
        .sublabel(sublabel)
        .named_icon(icon)
        .accessory(state(on))
        .action_label("Toggle")
}

fn panel_toggle(id: &str, label: &str, panel: &'static str, on: bool, sub: &str) -> Item {
    toggle(id, label, sub.to_string(), "chart", on).action(move |ctx| {
        ctx.config.update(|c| {
            let next = !c.panel_enabled(panel);
            c.panels.insert(panel.to_string(), next);
        });
        StepResult::Reload
    })
}

pub fn settings_step() -> Step {
    Step::list(
        "settings:root",
        "Settings",
        Arc::new(|ctx: &Ctx| Ok(settings_items(&ctx.config.get()))),
    )
    .placeholder("Select a setting...")
    .icon(Icon::named("gear"))
}

pub fn settings_items(cfg: &Config) -> Vec<Item> {
    let scripts = cfg.scripts_dir.clone();
    let scripts_label = if scripts.trim().is_empty() {
        "Not configured".to_string()
    } else {
        scripts.clone()
    };
    let toggle_key = or_default(&cfg.global_hotkey, DEFAULT_HOTKEY).to_string();
    let game_key = or_default(&cfg.global_hotkey_game, DEFAULT_GAME_HOTKEY).to_string();
    let shot_key = if cfg.screenshot_hotkey.trim().is_empty() {
        "Not set".to_string()
    } else {
        cfg.screenshot_hotkey.clone()
    };
    vec![
        Item::new("settings:choose-theme", "Choose Theme…")
            .sublabel(format!("Current: {}", cfg.theme))
            .named_icon("moon")
            .keywords(["theme", "colours", "colors", "appearance"])
            .action_label("Open")
            .opens(|_| theme_step()),
        Item::new("settings:transparency", "Window Transparency")
            .sublabel(format!(
                "Current: {:.0}% - Use slider to adjust",
                transparency_percent(cfg.transparency)
            ))
            .named_icon("eye")
            .keywords(["opacity", "transparent"])
            .action_label("Open")
            .opens(|_| transparency_step()),
        Item::new("settings:scale", "Scale")
            .sublabel(format!(
                "Current: {:.0}% - Use slider to adjust",
                (cfg.palette_scale * 100.0).round()
            ))
            .named_icon("scale")
            .keywords(["size", "zoom"])
            .action_label("Open")
            .opens(|_| scale_step()),
        toggle(
            "settings:autostart",
            "Start at Login",
            "Launch Commandeer when you sign in to Windows".to_string(),
            "power",
            cfg.start_at_login,
        )
        .keywords(["autostart", "startup", "boot", "login"])
        .action(|ctx| {
            ctx.config.update(|c| c.start_at_login = !c.start_at_login);
            StepResult::Reload
        }),
        toggle(
            "settings:toggle-game-mode",
            "Game Mode",
            format!("Uses the game hotkey ({game_key}) \u{2014} Ctrl+G in the palette"),
            "gamepad",
            cfg.game_mode,
        )
        .action(|ctx| {
            crate::host::toggle_game_mode(ctx);
            StepResult::Reload
        }),
        Item::new("settings:toggle-hotkey", "Toggle Hotkey")
            .sublabel(format!("Current: {toggle_key} \u{2014} opens the palette"))
            .named_icon("keyboard")
            .keywords(["shortcut", "hotkey", "keybinding"])
            .action_label("Change")
            .opens(|ctx| hotkey_step(HotkeyField::Toggle, &ctx.config.get())),
        Item::new("settings:game-hotkey", "Game Mode Hotkey")
            .sublabel(format!("Current: {game_key} \u{2014} used when Game Mode is on"))
            .named_icon("gamepad")
            .keywords(["shortcut", "hotkey", "keybinding"])
            .action_label("Change")
            .opens(|ctx| hotkey_step(HotkeyField::Game, &ctx.config.get())),
        Item::new("settings:screenshot-hotkey", "Screenshot Hotkey")
            .sublabel(format!("Current: {shot_key} \u{2014} starts region capture"))
            .named_icon("camera")
            .keywords(["shortcut", "hotkey", "keybinding", "capture"])
            .action_label("Change")
            .opens(|ctx| hotkey_step(HotkeyField::Screenshot, &ctx.config.get())),
        toggle(
            "settings:window-drag",
            "Alt-Drag Windows",
            "Hold Alt to move, Alt + right-drag to resize any window".to_string(),
            "window",
            cfg.window_drag,
        )
        .keywords(["move", "resize", "window management", "snap"])
        .action(|ctx| {
            let next = !ctx.config.get().window_drag;
            // Start/stop the hook first; only persist if it actually took.
            match commandeer_windowdrag::set_enabled(next) {
                Ok(()) => {
                    ctx.config.update(|c| c.window_drag = next);
                    ctx.success(if next {
                        "Alt-drag windows enabled"
                    } else {
                        "Alt-drag windows disabled"
                    });
                }
                Err(e) => ctx.error(format!("Couldn't toggle Alt-drag: {e}")),
            }
            StepResult::Reload
        }),
        panel_toggle(
            "settings:toggle-claude-usage",
            "Claude Usage Panel",
            panel_ids::CLAUDE,
            cfg.panel_enabled(panel_ids::CLAUDE),
            "5-hour and weekly quota from Claude Code's login",
        ),
        panel_toggle(
            "settings:toggle-codex-usage",
            "Codex Usage Panel",
            panel_ids::CODEX,
            cfg.panel_enabled(panel_ids::CODEX),
            "5-hour and weekly quota from the Codex CLI's login",
        ),
        panel_toggle(
            "settings:toggle-antigravity-usage",
            "Antigravity Usage Panel",
            panel_ids::ANTIGRAVITY,
            cfg.panel_enabled(panel_ids::ANTIGRAVITY),
            "Reads quota from the agy CLI",
        ),
        panel_toggle(
            "settings:toggle-system-stats",
            "System Stats Panel",
            panel_ids::SYSTEM_STATS,
            cfg.panel_enabled(panel_ids::SYSTEM_STATS),
            "CPU, RAM, GPU",
        )
        .named_icon("cpu"),
        Item::new("settings:scripts-directory", "Scripts Directory…")
            .sublabel(scripts_label.clone())
            .named_icon("folder")
            .keywords(["scripts", "folder", "path"])
            .action_label("Change")
            .opens(|ctx| scripts_dir_step(&ctx.config.get().scripts_dir)),
        Item::new("settings:open-scripts", "Open Scripts Folder")
            .sublabel(scripts_label)
            .named_icon("folder")
            .action_label("Open Folder")
            .action(|ctx| {
                let dir = commandeer_scripts::scripts_dir(&ctx.config.get().scripts_dir);
                if !dir.is_dir() {
                    ctx.error(format!("Scripts folder doesn't exist: {}", dir.display()));
                    return StepResult::Stay;
                }
                match shell::open(&dir) {
                    Ok(()) => StepResult::Close,
                    Err(e) => {
                        ctx.error(format!("Couldn't open {}: {e}", dir.display()));
                        StepResult::Stay
                    }
                }
            }),
        Item::new("settings:open-data", "Open Data Folder")
            .sublabel("Notes, themes, config")
            .named_icon("folder")
            .action_label("Open Folder")
            .action(|ctx| match shell::open(paths::data_dir()) {
                Ok(()) => StepResult::Close,
                Err(e) => {
                    ctx.error(format!("Couldn't open the data folder: {e}"));
                    StepResult::Stay
                }
            }),
        Item::new("settings:test-screenshot", "Test Screenshot Capture")
            .sublabel("Start a real region capture; press Escape to cancel")
            .named_icon("camera")
            .action_label("Run Test")
            .action(|ctx| {
                crate::host::start_screenshot(ctx);
                StepResult::Close
            }),
        Item::new("settings:import-v1", "Import Settings from Commandeer v1")
            .sublabel("Replace settings, notes, command ranking and themes with Commandeer v1's")
            .named_icon("update")
            .keywords(["import", "migrate", "migration", "v1", "legacy"])
            .action_label("Import")
            .confirm(Confirm {
                title: "Import from Commandeer v1?".into(),
                message: "Your current settings, notes, command ranking and themes are replaced with Commandeer v1's. \
                          v1 itself is not changed."
                    .into(),
                confirm_label: "Import".into(),
                destructive: true,
            })
            .action(|ctx| {
                crate::migrate::import_live_and_toast(ctx);
                StepResult::Reload
            }),
        Item::new("settings:reset", "Reset to Defaults")
            .sublabel("Theme, hotkeys, panels, scripts directory and every other setting")
            .named_icon("refresh")
            .keywords(["reset", "defaults", "restore"])
            .action_label("Reset")
            .confirm(Confirm {
                title: "Reset all settings?".into(),
                message: "Every setting returns to its default. Notes, themes and scripts are kept.".into(),
                confirm_label: "Reset".into(),
                destructive: true,
            })
            .action(|ctx| {
                ctx.config.update(|c| *c = Config::default());
                ctx.ui.apply_appearance();
                ctx.success("Settings reset to defaults");
                StepResult::Reload
            }),
        Item::new("settings:quit", "Quit Commandeer")
            .sublabel("Close Commandeer completely (tray icon, hotkeys, Alt-drag)")
            .named_icon("x")
            .keywords(["exit", "quit", "close"])
            .action_label("Quit")
            .action(|_| {
                crate::host::request_quit();
                StepResult::Close
            }),
        about_item(),
    ]
}

fn about_item() -> Item {
    let mut item = Item::new("settings:about", "About Commandeer")
        .sublabel(format!("Version {VERSION} \u{2014} native Windows build"))
        .named_icon("sparkle")
        .keywords(["version", "about"])
        .action_label("Copy Version")
        .action(|ctx| {
            let text = format!("Commandeer {VERSION}");
            match shell::set_clipboard_text(&text) {
                Ok(()) => ctx.success(format!("Copied \"{text}\"")),
                Err(e) => ctx.error(format!("Couldn't copy: {e}")),
            }
            StepResult::Stay
        });
    item.metadata = vec![
        ("Version".into(), VERSION.into()),
        (
            "Executable".into(),
            std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        ),
        ("Data".into(), paths::data_dir().display().to_string()),
        ("Log".into(), crate::log::log_path().display().to_string()),
    ];
    item
}

// ── Theme ──────────────────────────────────────────────────────────────────

pub fn theme_step() -> Step {
    Step::list(
        "settings:choose-theme",
        "Choose Theme",
        Arc::new(|ctx: &Ctx| {
            let current = Theme::by_name(&ctx.config.get().theme).name;
            Ok(Theme::all()
                .into_iter()
                .map(|t| {
                    let name = t.name.clone();
                    let preview = name.clone();
                    let mut item = Item::new(format!("theme:{name}"), name.clone())
                        .icon(Icon::Swatch(t.accent))
                        .action_label("Apply Theme")
                        .action(move |ctx| {
                            let name = name.clone();
                            ctx.config.update(|c| c.theme = name);
                            ctx.ui.preview_theme(None);
                            ctx.ui.apply_appearance();
                            StepResult::Reload
                        });
                    if t.name.eq_ignore_ascii_case(&current) {
                        item = item.sublabel("Current");
                    }
                    item.on_highlight = Some(Arc::new(move |ctx: &Ctx| ctx.ui.preview_theme(Some(&preview))));
                    item
                })
                .collect())
        }),
    )
    .placeholder("Select a theme...")
    .icon(Icon::named("moon"))
    // Leaving undoes an uncommitted preview (a no-op after a commit).
    .on_exit(|ctx| ctx.ui.preview_theme(None))
}

// ── Sliders ────────────────────────────────────────────────────────────────

fn transparency_step() -> Step {
    Step::new(
        "settings:transparency",
        "Window Transparency",
        StepKind::Slider {
            min: 0.0,
            max: 100.0,
            step: 1.0,
            format: Arc::new(|v| format!("{v:.0}%")),
            load: Arc::new(|ctx| transparency_percent(ctx.config.get().transparency)),
            // Cubic easing (v1): less sensitive at low values.
            on_change: Arc::new(|ctx, v| ctx.config.update(|c| c.transparency = (v.round() / 100.0).powi(3))),
        },
    )
    .placeholder("Adjust window transparency")
    .icon(Icon::named("eye"))
}

fn scale_step() -> Step {
    Step::new(
        "settings:scale",
        "Scale",
        StepKind::Slider {
            min: 50.0,
            max: 150.0,
            step: 1.0,
            format: Arc::new(|v| format!("{v:.0}%")),
            load: Arc::new(|ctx| (ctx.config.get().palette_scale * 100.0).round()),
            on_change: Arc::new(|ctx, v| ctx.config.update(|c| c.palette_scale = v.round() / 100.0)),
        },
    )
    .placeholder("Adjust palette scale (100% = default size)")
    .icon(Icon::named("scale"))
}

// ── Hotkeys ────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyField {
    Toggle,
    Game,
    Screenshot,
}

impl HotkeyField {
    fn label(self) -> &'static str {
        match self {
            HotkeyField::Toggle => "Toggle Hotkey",
            HotkeyField::Game => "Game Mode Hotkey",
            HotkeyField::Screenshot => "Screenshot Hotkey",
        }
    }
    fn get(self, c: &Config) -> String {
        match self {
            HotkeyField::Toggle => c.global_hotkey.clone(),
            HotkeyField::Game => c.global_hotkey_game.clone(),
            HotkeyField::Screenshot => c.screenshot_hotkey.clone(),
        }
    }
    fn set(self, c: &mut Config, v: String) {
        match self {
            HotkeyField::Toggle => c.global_hotkey = v,
            HotkeyField::Game => c.global_hotkey_game = v,
            HotkeyField::Screenshot => c.screenshot_hotkey = v,
        }
    }
    /// The registration slot this field occupies under `cfg`, if it is live.
    fn live_slot(self, cfg: &Config) -> Option<Slot> {
        match self {
            HotkeyField::Toggle if !cfg.game_mode => Some(Slot::Toggle),
            HotkeyField::Game if cfg.game_mode => Some(Slot::Toggle),
            HotkeyField::Screenshot => Some(Slot::Screenshot),
            _ => None,
        }
    }
    fn id(self) -> &'static str {
        match self {
            HotkeyField::Toggle => "settings:toggle-hotkey",
            HotkeyField::Game => "settings:game-hotkey",
            HotkeyField::Screenshot => "settings:screenshot-hotkey",
        }
    }
}

pub fn hotkey_step(field: HotkeyField, cfg: &Config) -> Step {
    let current = field.get(cfg);
    let current = match field {
        HotkeyField::Toggle => or_default(&current, DEFAULT_HOTKEY).to_string(),
        HotkeyField::Game => or_default(&current, DEFAULT_GAME_HOTKEY).to_string(),
        HotkeyField::Screenshot => current,
    };
    let placeholder = match field {
        HotkeyField::Screenshot => format!(
            "Press a key combination (e.g. {DEFAULT_SCREENSHOT_HOTKEY}, Ctrl+Shift+S) \u{2014} Backspace clears"
        ),
        _ => format!("Press a key combination (e.g. {DEFAULT_HOTKEY}, Alt+Shift+P)"),
    };
    Step::new(
        field.id(),
        field.label(),
        StepKind::HotkeyCapture {
            current,
            on_capture: Arc::new(move |ctx, combo| apply_hotkey(ctx, field, combo)),
        },
    )
    .placeholder(placeholder)
    .icon(Icon::named(if field == HotkeyField::Screenshot {
        "camera"
    } else {
        "keyboard"
    }))
}

/// Validate, persist and (if live) register a captured hotkey. A combination
/// another app holds is rolled back (the host already toasted the error).
pub fn apply_hotkey(ctx: &Ctx, field: HotkeyField, combo: &str) -> StepResult {
    let combo = combo.trim().to_string();
    let label = field.label();
    if combo.is_empty() && field != HotkeyField::Screenshot {
        ctx.error(format!("The {label} can't be empty"));
        return StepResult::Stay;
    }
    let cfg = ctx.config.get();
    if !combo.is_empty() {
        let parsed = match hotkey::parse(&combo) {
            Ok(p) => p,
            Err(e) => {
                ctx.error(format!("Couldn't set hotkey: {e}"));
                return StepResult::Stay;
            }
        };
        // The screenshot hotkey must differ from both palette hotkeys.
        let others: Vec<(HotkeyField, String)> = match field {
            HotkeyField::Screenshot => vec![
                (HotkeyField::Toggle, cfg.global_hotkey.clone()),
                (HotkeyField::Game, cfg.global_hotkey_game.clone()),
            ],
            _ => vec![(HotkeyField::Screenshot, cfg.screenshot_hotkey.clone())],
        };
        for (other, value) in others {
            if hotkey::parse(&value).is_ok_and(|o| o == parsed) {
                ctx.error(format!("{combo} is already the {}", other.label()));
                return StepResult::Stay;
            }
        }
    }
    let previous = field.get(&cfg);
    if previous == combo {
        return StepResult::Pop;
    }
    ctx.config.update(|c| field.set(c, combo.clone()));
    let new_cfg = ctx.config.get();
    if let Some(slot) = field.live_slot(&new_cfg) {
        crate::host::sync_hotkeys_blocking();
        if hotkey::slot_error(slot).is_some() && !combo.is_empty() {
            // Taken by another app: keep the working binding (and config) as it was.
            ctx.config.update(|c| field.set(c, previous));
            crate::host::sync_hotkeys_blocking();
            return StepResult::Stay;
        }
    }
    if combo.is_empty() {
        ctx.success(format!("{label} cleared"));
    } else {
        ctx.success(format!("{label} set to {combo}"));
    }
    StepResult::Pop
}

// ── Scripts directory ──────────────────────────────────────────────────────

/// v1 `normalizeAbsolutePath` (Windows): trim, strip surrounding quotes,
/// accept `/`, require an absolute path (no `~`). `None` if invalid.
pub fn normalize_dir(input: &str) -> Option<String> {
    let mut s = input.trim();
    for q in ['"', '\''] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            s = s[1..s.len() - 1].trim();
        }
    }
    if s.is_empty() || s.starts_with('~') {
        return None;
    }
    let s = s.replace('/', "\\");
    let p = Path::new(&s);
    // `C:\…` or a UNC path; `C:` alone or `C:foo` are drive-relative.
    let absolute = p.is_absolute() && (s.starts_with("\\\\") || s.as_bytes().get(2) == Some(&b'\\'));
    if !absolute {
        return None;
    }
    let trimmed = s.trim_end_matches('\\');
    // Keep the root's backslash (`C:\`).
    Some(if trimmed.len() <= 2 { s } else { trimmed.to_string() })
}

pub fn scripts_dir_step(current: &str) -> Step {
    Step::new(
        "settings:scripts-directory",
        "Scripts Directory",
        StepKind::Input {
            initial: current.to_string(),
            preview: Some(Arc::new(|text: &str| {
                Some(match normalize_dir(text) {
                    None => Preview {
                        label: "Not an absolute path".into(),
                        sublabel: Some("Use a full path like C:\\Users\\you\\commandeer\\scripts".into()),
                    },
                    Some(p) if Path::new(&p).is_dir() => Preview {
                        label: "Folder exists".into(),
                        sublabel: Some("Enter saves and reloads script commands".into()),
                    },
                    Some(_) => Preview {
                        label: "Folder doesn't exist".into(),
                        sublabel: Some("Enter offers to create it".into()),
                    },
                })
            })),
            on_commit: Arc::new(commit_scripts_dir),
        },
    )
    .placeholder("Set the directory Commandeer scans for scripts")
    .icon(Icon::named("folder"))
}

pub fn commit_scripts_dir(ctx: &Ctx, text: &str) -> StepResult {
    let Some(path) = normalize_dir(text) else {
        ctx.error("Enter a full absolute directory path (do not use ~)");
        return StepResult::Stay;
    };
    if Path::new(&path).is_dir() {
        save_scripts_dir(ctx, &path);
        return StepResult::Pop;
    }
    StepResult::Replace(create_dir_step(PathBuf::from(path)))
}

fn save_scripts_dir(ctx: &Ctx, path: &str) {
    let path = path.to_string();
    ctx.config.update(|c| c.scripts_dir = path);
    ctx.success("Scripts directory saved and commands reloaded");
}

fn create_dir_step(path: PathBuf) -> Step {
    let shown = path.display().to_string();
    Step::list(
        "settings:scripts-directory:create",
        "Create Scripts Directory",
        Arc::new(move |_ctx: &Ctx| {
            let path = path.clone();
            Ok(vec![
                Item::new("create", format!("Create {}", path.display()))
                    .sublabel("Create the folder and use it as the scripts directory")
                    .named_icon("plus")
                    .action_label("Create Folder")
                    .action(move |ctx| match std::fs::create_dir_all(&path) {
                        Ok(()) => {
                            save_scripts_dir(ctx, &path.to_string_lossy());
                            StepResult::Pop
                        }
                        Err(e) => {
                            ctx.error(format!("Couldn't create {}: {e}", path.display()));
                            StepResult::Stay
                        }
                    }),
                Item::new("cancel", "Cancel")
                    .sublabel("Keep the current scripts directory")
                    .named_icon("x")
                    .action_label("Cancel")
                    .action(|_| StepResult::Pop),
            ])
        }),
    )
    .placeholder(format!("{shown} doesn't exist"))
    .icon(Icon::named("folder"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use commandeer_core::{ConfigStore, NullUi, ICON_NAMES};

    fn ctx(cfg: Config) -> Ctx {
        Ctx::new(ConfigStore::in_memory(cfg), Arc::new(NullUi))
    }

    fn find(items: &[Item], id: &str) -> Item {
        items
            .iter()
            .find(|i| i.id == id)
            .unwrap_or_else(|| panic!("missing {id}"))
            .clone()
    }

    fn run(item: &Item, ctx: &Ctx) -> StepResult {
        (item.action.as_ref().expect("action"))(ctx)
    }

    fn load(step: &Step, ctx: &Ctx) -> Vec<Item> {
        match &step.kind {
            StepKind::List { load, .. } => load(ctx).unwrap(),
            _ => panic!("not a list"),
        }
    }

    fn pushed(r: StepResult) -> Step {
        match r {
            StepResult::Push(s) | StepResult::Replace(s) => s,
            _ => panic!("expected a step"),
        }
    }

    #[test]
    fn root_command_opens_settings() {
        let c = ctx(Config::default());
        let items = SettingsProvider.commands(&c);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, SETTINGS_ID);
        assert!(items[0].is_folder);
        let step = pushed(run(&items[0], &c));
        assert_eq!(step.id, "settings:root");
    }

    #[test]
    fn settings_rows_match_v1_and_drop_removed_features() {
        let items = settings_items(&Config::default());
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        for id in [
            "settings:choose-theme",
            "settings:transparency",
            "settings:scale",
            "settings:autostart",
            "settings:toggle-game-mode",
            "settings:toggle-hotkey",
            "settings:game-hotkey",
            "settings:screenshot-hotkey",
            "settings:window-drag",
            "settings:toggle-claude-usage",
            "settings:toggle-codex-usage",
            "settings:toggle-antigravity-usage",
            "settings:toggle-system-stats",
            "settings:scripts-directory",
            "settings:open-scripts",
            "settings:open-data",
            "settings:test-screenshot",
            "settings:import-v1",
            "settings:reset",
            "settings:quit",
            "settings:about",
        ] {
            assert!(ids.contains(&id), "missing {id}");
        }
        for removed in [
            "settings:choose-style",
            "settings:search-roots",
            "settings:toggle-web-search",
            "settings:per-monitor-alt-tab",
            "settings:permissions",
            "settings:auto-update",
        ] {
            assert!(!ids.contains(&removed), "{removed} must not be in v2");
        }
        let mut seen = std::collections::HashSet::new();
        for item in &items {
            assert!(seen.insert(&item.id), "duplicate {}", item.id);
            if let Icon::Named(n) = &item.icon {
                assert!(ICON_NAMES.contains(&n.as_str()), "{} uses unknown icon {n}", item.id);
            }
            assert!(item.action.is_some(), "{} does nothing", item.id);
        }
        // Toggles carry their state as an accessory.
        for id in [
            "settings:autostart",
            "settings:toggle-game-mode",
            "settings:window-drag",
        ] {
            assert_eq!(find(&items, id).accessories[0].text.as_deref(), Some("Off"));
        }
        assert_eq!(
            find(&items, "settings:toggle-hotkey").sublabel.as_deref(),
            Some("Current: Ctrl+Space \u{2014} opens the palette")
        );
        assert_eq!(
            find(&items, "settings:scale").sublabel.as_deref(),
            Some("Current: 100% - Use slider to adjust")
        );
    }

    #[test]
    fn panel_toggles_flip_config_and_reload() {
        let c = ctx(Config::default());
        let item = find(&settings_items(&c.config.get()), "settings:toggle-claude-usage");
        assert!(matches!(run(&item, &c), StepResult::Reload));
        assert!(c.config.get().panel_enabled(panel_ids::CLAUDE));
        let item = find(&settings_items(&c.config.get()), "settings:toggle-claude-usage");
        assert_eq!(item.accessories[0].text.as_deref(), Some("On"));
        run(&item, &c);
        assert!(!c.config.get().panel_enabled(panel_ids::CLAUDE));
        let stats = find(&settings_items(&c.config.get()), "settings:toggle-system-stats");
        run(&stats, &c);
        assert!(c.config.get().panel_enabled(panel_ids::SYSTEM_STATS));
    }

    #[test]
    fn game_mode_and_autostart_toggles_only_change_config() {
        let c = ctx(Config::default());
        run(&find(&settings_items(&c.config.get()), "settings:toggle-game-mode"), &c);
        assert!(c.config.get().game_mode);
        assert_eq!(c.config.get().active_hotkey(), DEFAULT_GAME_HOTKEY);
        // In-memory store, no listener: the Run key is not touched here.
        run(&find(&settings_items(&c.config.get()), "settings:autostart"), &c);
        assert!(c.config.get().start_at_login);
    }

    #[test]
    fn theme_step_lists_themes_and_commits() {
        let c = ctx(Config::default());
        let step = pushed(run(
            &find(&settings_items(&c.config.get()), "settings:choose-theme"),
            &c,
        ));
        assert!(step.on_exit.is_some());
        let themes = load(&step, &c);
        assert!(themes.len() >= 27);
        assert!(themes.iter().all(|t| t.on_highlight.is_some()));
        assert_eq!(
            themes
                .iter()
                .filter(|t| t.sublabel.as_deref() == Some("Current"))
                .count(),
            1
        );
        let light = themes.iter().find(|t| t.label == "Light").unwrap();
        assert!(matches!(run(light, &c), StepResult::Reload));
        assert_eq!(c.config.get().theme, "Light");
    }

    #[test]
    fn sliders_map_like_v1() {
        let c = ctx(Config::default());
        let step = transparency_step();
        let StepKind::Slider { load, on_change, .. } = &step.kind else {
            panic!()
        };
        on_change(&c, 50.0);
        assert!((c.config.get().transparency - 0.125).abs() < 1e-9);
        assert_eq!(load(&c), 50.0);
        let step = scale_step();
        let StepKind::Slider {
            min,
            max,
            load,
            on_change,
            ..
        } = &step.kind
        else {
            panic!()
        };
        assert_eq!((*min, *max), (50.0, 150.0));
        assert_eq!(load(&c), 100.0);
        on_change(&c, 125.0);
        assert!((c.config.get().palette_scale - 1.25).abs() < 1e-9);
    }

    #[test]
    fn hotkey_capture_validates_and_saves() {
        let c = ctx(Config::default());
        // Game hotkey while Game Mode is off: saved without registering.
        assert!(matches!(
            apply_hotkey(&c, HotkeyField::Game, "Ctrl+Shift+K"),
            StepResult::Pop
        ));
        assert_eq!(c.config.get().global_hotkey_game, "Ctrl+Shift+K");
        // Invalid strings and empty palette hotkeys are rejected.
        assert!(matches!(
            apply_hotkey(&c, HotkeyField::Toggle, "Foo+Bar"),
            StepResult::Stay
        ));
        assert!(matches!(apply_hotkey(&c, HotkeyField::Toggle, ""), StepResult::Stay));
        assert_eq!(c.config.get().global_hotkey, DEFAULT_HOTKEY);
        // The screenshot hotkey can't reuse a palette hotkey…
        assert!(matches!(
            apply_hotkey(&c, HotkeyField::Screenshot, "ctrl+space"),
            StepResult::Stay
        ));
        assert_eq!(c.config.get().screenshot_hotkey, DEFAULT_SCREENSHOT_HOTKEY);
        // …and the palette hotkey can't take the screenshot one.
        assert!(matches!(
            apply_hotkey(&c, HotkeyField::Toggle, "Insert"),
            StepResult::Stay
        ));
        // Backspace clears the screenshot hotkey.
        assert!(matches!(apply_hotkey(&c, HotkeyField::Screenshot, ""), StepResult::Pop));
        assert_eq!(c.config.get().screenshot_hotkey, "");
        let step = hotkey_step(HotkeyField::Toggle, &c.config.get());
        let StepKind::HotkeyCapture { current, .. } = &step.kind else {
            panic!()
        };
        assert_eq!(current, DEFAULT_HOTKEY);
    }

    #[test]
    fn scripts_directory_paths_are_normalized() {
        assert_eq!(
            normalize_dir("  \"C:\\New Scripts\"  ").as_deref(),
            Some("C:\\New Scripts")
        );
        assert_eq!(normalize_dir("C:/dev/scripts/").as_deref(), Some("C:\\dev\\scripts"));
        assert_eq!(normalize_dir("C:\\").as_deref(), Some("C:\\"));
        assert_eq!(normalize_dir(r"\\server\share\s").as_deref(), Some(r"\\server\share\s"));
        for bad in ["", "relative\\folder", "~\\scripts", "C:scripts", "\\no-drive"] {
            assert!(normalize_dir(bad).is_none(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn scripts_directory_saves_existing_and_offers_to_create_missing() {
        let base = std::env::temp_dir().join(format!("commandeer-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let c = ctx(Config::default());
        let quoted = format!("  \"{}\"  ", base.display());
        assert!(matches!(commit_scripts_dir(&c, &quoted), StepResult::Pop));
        assert_eq!(c.config.get().scripts_dir, base.display().to_string());
        assert!(matches!(commit_scripts_dir(&c, "relative\\folder"), StepResult::Stay));

        let missing = base.join("new scripts");
        let step = pushed(commit_scripts_dir(&c, &missing.display().to_string()));
        let rows = load(&step, &c);
        assert_eq!(rows.len(), 2);
        assert!(matches!(run(&rows[1], &c), StepResult::Pop));
        assert!(!missing.exists(), "cancel must not create anything");
        assert!(matches!(run(&rows[0], &c), StepResult::Pop));
        assert!(missing.is_dir());
        assert_eq!(c.config.get().scripts_dir, missing.display().to_string());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn reset_restores_defaults() {
        let mut cfg = Config {
            theme: "Light".into(),
            game_mode: true,
            ..Default::default()
        };
        cfg.panels.insert(panel_ids::CODEX.into(), true);
        let c = ctx(cfg);
        let item = find(&settings_items(&c.config.get()), "settings:reset");
        assert!(item.confirm.as_ref().is_some_and(|c| c.destructive));
        let import = find(&settings_items(&c.config.get()), "settings:import-v1");
        assert!(
            import.confirm.as_ref().is_some_and(|c| c.destructive),
            "import must confirm"
        );
        run(&item, &c);
        assert_eq!(c.config.get(), Config::default());
    }
}
