//! Root providers: volume, processes, appearance.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use commandeer_core::{Accessory, Confirm, Ctx, Icon, Item, Provider, Step, StepKind, StepResult};

use crate::audio::{self, AudioDevice};
use crate::process::{self, ProcessGroup};
use crate::{appearance, mixer};

/// Root item ids (v1 ids kept for frecency/deep-link continuity).
pub mod ids {
    pub const VOLUME_MIXER: &str = "volume:mixer";
    pub const VOLUME_SET: &str = "volume:set";
    pub const VOLUME_MUTE: &str = "volume:mute-toggle";
    pub const KILL_PROCESS: &str = "builtin:kill-process";
    pub const DARK_MODE: &str = "system:dark-mode-on";
    pub const LIGHT_MODE: &str = "system:dark-mode-off";
}

const SECTION_SYSTEM: &str = "System";
const SECTION_TOOLS: &str = "Tools";

// ---------------------------------------------------------------- volume

pub struct VolumeProvider;

fn percent(v: f64) -> String {
    format!("{}%", (v.clamp(0.0, 1.0) * 100.0).round() as u32)
}

fn device_slider_step(device: AudioDevice) -> Step {
    let id = Arc::new(device.id.clone());
    let load_id = id.clone();
    Step::new(
        format!("volume:slider:{}", device.id),
        device.name.clone(),
        StepKind::Slider {
            min: 0.0,
            max: 100.0,
            step: 1.0,
            format: Arc::new(|v| format!("{v:.0}%")),
            load: Arc::new(move |ctx| match audio::get_volume(Some(&load_id)) {
                Ok(v) => (v as f64 * 100.0).round(),
                Err(e) => {
                    ctx.error(e);
                    0.0
                }
            }),
            on_change: Arc::new(move |ctx, v| {
                if let Err(e) = audio::set_volume(Some(&id), (v.clamp(0.0, 100.0) / 100.0) as f32) {
                    ctx.error(e);
                }
            }),
        },
    )
    .placeholder(format!("Volume — {}", device.name))
    .icon(Icon::named("volume"))
}

fn device_item(d: AudioDevice) -> Item {
    let state = audio::get_state(Some(&d.id)).ok();
    let mut item = Item::new(format!("volume:device:{}", d.id), d.name.clone())
        .named_icon(if d.is_default { "speaker" } else { "volume" })
        .action_label("Adjust");
    if d.is_default {
        item = item.sublabel("Default output").accessory(Accessory {
            text: None,
            icon: Some(Icon::named("check")),
            color: None,
        });
    }
    if let Some((v, muted)) = state {
        let text = if muted {
            format!("{} · Muted", percent(v as f64))
        } else {
            percent(v as f64)
        };
        item = item.accessory(Accessory::text(text));
    }
    item.opens(move |_| device_slider_step(d.clone()))
}

fn devices_step() -> Step {
    Step::list(
        "volume:devices",
        "Set Volume",
        Arc::new(|_ctx| {
            let devices = audio::list_devices()?;
            if devices.is_empty() {
                return Err("No active audio output devices".into());
            }
            Ok(devices.into_iter().map(device_item).collect())
        }),
    )
    .placeholder("Select an output device...")
    .icon(Icon::named("volume"))
}

impl Provider for VolumeProvider {
    fn id(&self) -> &str {
        "volume"
    }

    fn commands(&self, _ctx: &Ctx) -> Vec<Item> {
        vec![
            Item::new(ids::VOLUME_MIXER, "Volume Mixer")
                .sublabel("Adjust every app volume from one keyboard-first page")
                .named_icon("volume")
                .section(SECTION_SYSTEM)
                .keywords(["volume", "audio", "sound", "mixer", "application", "app"])
                .action_label("Open Mixer")
                .opens(|_| mixer::step()),
            Item::new(ids::VOLUME_SET, "Set Volume")
                .sublabel("Adjust the volume of an output device")
                .named_icon("volume")
                .section(SECTION_SYSTEM)
                .keywords(["volume", "audio", "sound", "loudness", "output device"])
                .opens(|_| devices_step()),
            Item::new(ids::VOLUME_MUTE, "Toggle Mute")
                .sublabel("Mute or unmute the system output")
                .named_icon("mute")
                .section(SECTION_SYSTEM)
                .keywords(["mute", "unmute", "silence", "audio", "sound"])
                .action(|ctx| {
                    match audio::toggle_mute(None) {
                        Ok(true) => ctx.info("Sound muted"),
                        Ok(false) => ctx.info("Sound unmuted"),
                        Err(e) => ctx.error(format!("Could not toggle mute: {e}")),
                    }
                    // v1 kept the palette open (noClose).
                    StepResult::Stay
                }),
        ]
    }
}

// ---------------------------------------------------------------- processes

pub struct ProcessesProvider {
    /// Short-lived cache so debounced `kill <name>` keystrokes don't re-enumerate.
    cache: Mutex<Option<(Instant, Arc<Vec<ProcessGroup>>)>>,
}

const SEARCH_CACHE_TTL: Duration = Duration::from_millis(1500);
const SEARCH_LIMIT: usize = 8;

impl ProcessesProvider {
    pub fn new() -> Self {
        ProcessesProvider {
            cache: Mutex::new(None),
        }
    }

    fn cached_groups(&self) -> Arc<Vec<ProcessGroup>> {
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((t, g)) = c.as_ref() {
            if t.elapsed() < SEARCH_CACHE_TTL {
                return g.clone();
            }
        }
        let g = Arc::new(process::groups());
        *c = Some((Instant::now(), g.clone()));
        g
    }
}

impl Default for ProcessesProvider {
    fn default() -> Self {
        Self::new()
    }
}

/// "3 processes" or "PID 1234".
pub fn group_sublabel(g: &ProcessGroup) -> String {
    match g.pids.as_slice() {
        [pid] => format!("PID {pid}"),
        pids => format!("{} processes", pids.len()),
    }
}

fn pid_list(pids: &[u32]) -> String {
    const SHOW: usize = 12;
    let mut s = pids
        .iter()
        .take(SHOW)
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if pids.len() > SHOW {
        s.push_str(&format!(" … (+{})", pids.len() - SHOW));
    }
    s
}

fn kill_confirm(g: &ProcessGroup) -> Confirm {
    let what = match g.pids.as_slice() {
        [pid] => format!("{} (PID {pid})", g.name),
        pids => format!("all {} {} processes", pids.len(), g.name),
    };
    Confirm {
        title: format!("Kill {}?", g.name),
        message: format!("Force-terminate {what}? Unsaved work will be lost."),
        confirm_label: "Kill".into(),
        destructive: true,
    }
}

fn kill_and_toast(ctx: &Ctx, g: &ProcessGroup) -> bool {
    match process::kill_group(g) {
        Ok(1) => {
            ctx.success(format!("Killed {}", g.name));
            true
        }
        Ok(n) => {
            ctx.success(format!("Killed {n} {} processes", g.name));
            true
        }
        Err(e) => {
            ctx.error(format!("Could not kill {}: {e}", g.name));
            false
        }
    }
}

/// Base row for a process group (icon, memory accessory, details, confirm).
fn group_item(id: String, label: String, g: &ProcessGroup, fallback_icon: &str) -> Item {
    let icon = g
        .exe_path
        .as_ref()
        .map(|p| Icon::File(p.into()))
        .unwrap_or_else(|| Icon::named(fallback_icon));
    let mut item = Item::new(id, label)
        .sublabel(group_sublabel(g))
        .icon(icon)
        .accessory(Accessory::text(process::format_memory(g.memory_bytes)))
        .action_label("Kill")
        .confirm(kill_confirm(g));
    item.metadata = vec![
        ("Name".into(), g.name.clone()),
        (if g.pids.len() == 1 { "PID" } else { "PIDs" }.into(), pid_list(&g.pids)),
        ("Memory".into(), process::format_memory(g.memory_bytes)),
    ];
    if let Some(p) = &g.exe_path {
        item.metadata.push(("Path".into(), p.clone()));
    }
    item
}

/// A row of the Kill Process list: kills, toasts and reloads the list.
pub fn process_list_item(g: ProcessGroup) -> Item {
    let item = group_item(format!("process:{}", g.name.to_lowercase()), g.name.clone(), &g, "app");
    item.action(move |ctx| {
        kill_and_toast(ctx, &g);
        StepResult::Reload
    })
}

/// A `kill <name>` root result: kills, toasts and closes (v1 behaviour).
pub fn process_search_item(g: ProcessGroup) -> Item {
    let item = group_item(
        format!("process:kill:{}", g.name.to_lowercase()),
        format!("Kill {}", g.name),
        &g,
        "kill",
    )
    .section(SECTION_TOOLS)
    .keywords(["kill".to_string(), g.name.clone()])
    .search_only();
    item.action(move |ctx| {
        if kill_and_toast(ctx, &g) {
            StepResult::Close
        } else {
            StepResult::Stay
        }
    })
}

fn kill_process_step() -> Step {
    Step::list(
        "process:kill",
        "Kill Process",
        Arc::new(|_ctx| Ok(process::groups().into_iter().map(process_list_item).collect())),
    )
    .placeholder("Search processes to kill...")
    .icon(Icon::named("kill"))
}

impl Provider for ProcessesProvider {
    fn id(&self) -> &str {
        "processes"
    }

    fn commands(&self, _ctx: &Ctx) -> Vec<Item> {
        vec![Item::new(ids::KILL_PROCESS, "Kill Process")
            .sublabel("Terminate a running process")
            .named_icon("kill")
            .section(SECTION_TOOLS)
            .keywords(["kill", "process", "task", "terminate", "end"])
            .opens(|_| kill_process_step())]
    }

    fn search(&self, _ctx: &Ctx, query: &str) -> Vec<Item> {
        let Some(needle) = process::parse_kill_query(query) else {
            return Vec::new();
        };
        let groups = self.cached_groups();
        process::matching(&groups, &needle, SEARCH_LIMIT)
            .into_iter()
            .map(|g| process_search_item(g.clone()))
            .collect()
    }
}

// ---------------------------------------------------------------- appearance

pub struct AppearanceProvider;

fn mode_item(dark: bool, current: Option<bool>) -> Item {
    let (id, label, sublabel, icon, keywords) = if dark {
        (
            ids::DARK_MODE,
            "Enable Dark Mode",
            "Switch the system to dark appearance",
            "moon",
            ["dark", "mode", "appearance", "theme"],
        )
    } else {
        (
            ids::LIGHT_MODE,
            "Enable Light Mode",
            "Switch the system to light appearance",
            "sun",
            ["light", "mode", "appearance", "theme"],
        )
    };
    let mut item = Item::new(id, label)
        .sublabel(sublabel)
        .named_icon(icon)
        .section(SECTION_SYSTEM)
        .keywords(keywords);
    if current == Some(dark) {
        item = item.accessory(Accessory {
            text: Some("Current".into()),
            icon: Some(Icon::named("check")),
            color: None,
        });
    }
    item.action(move |ctx| {
        match appearance::set_dark_mode(dark) {
            Ok(()) => ctx.success(if dark {
                "Dark mode enabled"
            } else {
                "Light mode enabled"
            }),
            Err(e) => ctx.error(format!("Could not change appearance: {e}")),
        }
        StepResult::Close
    })
}

impl Provider for AppearanceProvider {
    fn id(&self) -> &str {
        "system"
    }

    /// Both items like v1; the one matching the current mode is marked "Current".
    fn commands(&self, _ctx: &Ctx) -> Vec<Item> {
        let current = appearance::uniform_mode();
        vec![mode_item(true, current), mode_item(false, current)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use commandeer_core::{ConfigStore, NullUi};

    fn ctx() -> Ctx {
        Ctx::new(ConfigStore::in_memory(Default::default()), Arc::new(NullUi))
    }

    fn group(name: &str, pids: &[u32]) -> ProcessGroup {
        ProcessGroup {
            name: name.into(),
            pids: pids.to_vec(),
            memory_bytes: 300 * 1024 * 1024,
            exe_path: None,
        }
    }

    #[test]
    fn sublabels_and_confirm() {
        assert_eq!(group_sublabel(&group("a.exe", &[7])), "PID 7");
        assert_eq!(group_sublabel(&group("a.exe", &[7, 8, 9])), "3 processes");
        let c = kill_confirm(&group("a.exe", &[7, 8]));
        assert!(c.destructive);
        assert_eq!(c.confirm_label, "Kill");
        assert!(c.message.contains("all 2 a.exe processes"));
        assert_eq!(
            pid_list(&(1..=14).collect::<Vec<_>>()),
            "1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12 … (+2)"
        );
    }

    #[test]
    fn search_items_shape() {
        let item = process_search_item(group("Chrome.exe", &[1, 2]));
        assert_eq!(item.id, "process:kill:chrome.exe");
        assert_eq!(item.label, "Kill Chrome.exe");
        assert!(item.search_only);
        assert!(item.confirm.is_some());
        assert_eq!(item.icon, Icon::named("kill"));
        assert_eq!(item.accessories[0].text.as_deref(), Some("300 MB"));

        let list = process_list_item(group("x.exe", &[3]));
        assert_eq!(list.id, "process:x.exe");
        assert!(list.action.is_some());
    }

    #[test]
    fn search_ignores_non_kill_queries() {
        let p = ProcessesProvider::new();
        assert!(p.search(&ctx(), "volume").is_empty());
        assert!(p.search(&ctx(), "kill x").is_empty());
    }

    #[test]
    fn search_finds_running_process() {
        // This test binary's own name is excluded from listing; look for a
        // process that is always present in a user session.
        let p = ProcessesProvider::new();
        let found = p.search(&ctx(), "kill explorer");
        if let Some(i) = found.first() {
            assert!(i.label.to_lowercase().contains("explorer"));
        }
        assert!(found.len() <= SEARCH_LIMIT);
    }

    #[test]
    fn root_commands() {
        let c = ctx();
        let ids: Vec<String> = [
            VolumeProvider.commands(&c),
            ProcessesProvider::new().commands(&c),
            AppearanceProvider.commands(&c),
        ]
        .concat()
        .into_iter()
        .map(|i| i.id)
        .collect();
        assert_eq!(
            ids,
            [
                ids::VOLUME_MIXER,
                ids::VOLUME_SET,
                ids::VOLUME_MUTE,
                ids::KILL_PROCESS,
                ids::DARK_MODE,
                ids::LIGHT_MODE
            ]
        );
    }

    /// Read-only: run the loaders of the pushed steps (no on_change/actions).
    #[test]
    fn step_loaders() {
        let c = ctx();
        if let StepKind::List { load, .. } = devices_step().kind {
            match load(&c) {
                Ok(items) => {
                    assert!(items.iter().all(|i| i.is_folder && i.id.starts_with("volume:device:")));
                    if let Some(first) = items.first() {
                        assert_eq!(first.sublabel.as_deref(), Some("Default output"));
                    }
                }
                Err(e) => eprintln!("no devices: {e}"),
            }
        } else {
            panic!("devices step is a list");
        }
        if let StepKind::SliderList { load, refresh, .. } = mixer::step().kind {
            assert!(refresh.is_some());
            for row in load(&c).expect("sessions") {
                assert!((0.0..=1.0).contains(&row.value));
            }
        } else {
            panic!("mixer is a slider list");
        }
        if let StepKind::List { load, .. } = kill_process_step().kind {
            let items = load(&c).expect("processes");
            assert!(!items.is_empty());
            assert!(items.iter().all(|i| i.confirm.as_ref().is_some_and(|c| c.destructive)));
        } else {
            panic!("kill step is a list");
        }
    }

    #[test]
    fn mode_items_mark_current() {
        let d = mode_item(true, Some(true));
        let l = mode_item(false, Some(true));
        assert_eq!(d.accessories.len(), 1);
        assert!(l.accessories.is_empty());
        assert!(mode_item(true, None).accessories.is_empty());
    }

    #[test]
    fn named_icons_are_known() {
        let c = ctx();
        let all = [
            VolumeProvider.commands(&c),
            ProcessesProvider::new().commands(&c),
            AppearanceProvider.commands(&c),
        ]
        .concat();
        for i in all {
            if let Icon::Named(n) = &i.icon {
                assert!(commandeer_core::ICON_NAMES.contains(&n.as_str()), "{n}");
            }
        }
        for n in ["speaker", "volume", "check", "kill", "app", "cpu"] {
            assert!(commandeer_core::ICON_NAMES.contains(&n));
        }
    }
}
