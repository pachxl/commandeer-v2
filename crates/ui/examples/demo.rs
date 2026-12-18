//! Interactive / screenshot demo of the palette with fake providers and panels.
//!
//! Interactive:  `cargo run -p commandeer-ui --example demo`
//!   (the palette opens immediately; Escape hides it, the process then exits.)
//!
//! Screenshot:   `cargo run -p commandeer-ui --example demo -- --screenshot out.png
//!                [--theme <name>] [--scale <f>] [--transparency <f>] [--script <steps>]`
//!   The window is never put on screen. `--script` is a comma-separated list of
//!   steps posted straight to the palette window (no SendInput):
//!   `type:<text>`, `wait:<ms>`, `toast:<text>` or a key name
//!   (`up down left right enter esc tab back del home end pgup pgdn space f1..f24`).
//!
//! On-screen check: `--live-ms <ms> [--script …]` shows the real window, prints
//! `rect l t r b` (physical px) for an external screen grab, then exits.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use commandeer_core::{
    Accessory, Color, Config, ConfigStore, Confirm, Ctx, FieldKind, FormField, Icon, Item, LiveOutput, Panel,
    PanelData, PanelRow, Preview, Provider, SliderRow, Step, StepKind, StepResult, ToastKind, ICON_NAMES,
};
use commandeer_ui::{Palette, PaletteOptions};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CHAR, WM_KEYDOWN, WM_KEYUP};

// ── Fake providers ──────────────────────────────────────────────────────────

struct Demo {
    volume: Arc<Mutex<f64>>,
    mixer: Arc<Mutex<Vec<SliderRow>>>,
    hotkey: Arc<Mutex<String>>,
}

fn volume_step(volume: Arc<Mutex<f64>>) -> Step {
    let load_v = volume.clone();
    Step::new(
        "volume",
        "Volume",
        StepKind::Slider {
            min: 0.0,
            max: 100.0,
            step: 1.0,
            format: Arc::new(|v| format!("{v:.0}%")),
            load: Arc::new(move |_| *load_v.lock().unwrap()),
            on_change: Arc::new(move |_, v| *volume.lock().unwrap() = v),
        },
    )
    .icon(Icon::named("volume"))
}

fn mixer_step(rows: Arc<Mutex<Vec<SliderRow>>>) -> Step {
    let (r1, r2, r3) = (rows.clone(), rows.clone(), rows);
    Step::new(
        "mixer",
        "Volume Mixer",
        StepKind::SliderList {
            load: Arc::new(move |_| Ok(r1.lock().unwrap().clone())),
            refresh: Some(Duration::from_secs(2)),
            on_value: Arc::new(move |_, id, v| {
                if let Some(r) = r2.lock().unwrap().iter_mut().find(|r| r.id == id) {
                    r.value = v;
                }
            }),
            on_toggle_mute: Arc::new(move |_, id| {
                if let Some(r) = r3.lock().unwrap().iter_mut().find(|r| r.id == id) {
                    r.muted = !r.muted;
                }
            }),
        },
    )
    .icon(Icon::named("volume"))
}

fn form_step() -> Step {
    let field = |id: &str, label: &str, kind: FieldKind, placeholder: &str, default: &str, required: bool| FormField {
        id: id.into(),
        label: label.into(),
        kind,
        placeholder: placeholder.into(),
        description: None,
        default: default.into(),
        required,
    };
    let mut fields = vec![
        field("title", "Title", FieldKind::Text, "Note title", "Groceries", true),
        field(
            "body",
            "Body",
            FieldKind::TextArea,
            "Write something…",
            "Milk\nEggs\nCoffee beans",
            false,
        ),
        field(
            "folder",
            "Folder",
            FieldKind::Dropdown(vec![
                ("Personal".into(), "personal".into()),
                ("Work".into(), "work".into()),
                ("Ideas".into(), "ideas".into()),
            ]),
            "",
            "work",
            false,
        ),
        field("token", "API token", FieldKind::Password, "Optional", "hunter2", false),
        field("pin", "Pin to top", FieldKind::Checkbox, "", "true", false),
    ];
    fields[3].description = Some("Stored locally, never synced.".into());
    Step::new(
        "new-note",
        "New Note",
        StepKind::Form {
            fields,
            submit_label: "Save Note".into(),
            on_submit: Arc::new(|ctx, values| {
                ctx.toast(
                    format!("Saved \"{}\"", values.get("title").cloned().unwrap_or_default()),
                    ToastKind::Success,
                );
                StepResult::Pop
            }),
        },
    )
    .icon(Icon::named("note"))
}

fn hotkey_step(current: Arc<Mutex<String>>) -> Step {
    let now = current.lock().unwrap().clone();
    Step::new(
        "hotkey",
        "Palette Hotkey",
        StepKind::HotkeyCapture {
            current: now,
            on_capture: Arc::new(move |ctx, combo| {
                *current.lock().unwrap() = combo.to_string();
                ctx.toast(
                    if combo.is_empty() {
                        "Hotkey cleared".to_string()
                    } else {
                        format!("Hotkey set to {combo}")
                    },
                    ToastKind::Success,
                );
                StepResult::Pop
            }),
        },
    )
    .icon(Icon::named("keyboard"))
}

fn input_step() -> Step {
    Step::new(
        "base64",
        "Base64 Encode",
        StepKind::Input {
            initial: String::new(),
            preview: Some(Arc::new(|text: &str| {
                if text.is_empty() {
                    return None;
                }
                Some(Preview {
                    label: encode_b64(text.as_bytes()),
                    sublabel: Some(format!("{} bytes", text.len())),
                })
            })),
            on_commit: Arc::new(|ctx, text| {
                ctx.toast(format!("Copied {}", encode_b64(text.as_bytes())), ToastKind::Success);
                StepResult::Close
            }),
        },
    )
    .placeholder("Text to encode…")
    .icon(Icon::named("code"))
}

fn encode_b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn processes_step() -> Step {
    Step::list(
        "processes",
        "Processes",
        Arc::new(|_| {
            let procs = [
                ("chrome.exe", 1830.0, 12.4, 41200),
                ("Code.exe", 940.0, 3.1, 22804),
                ("explorer.exe", 212.0, 0.4, 7012),
                ("Discord.exe", 388.0, 1.2, 15220),
                ("steam.exe", 164.0, 0.0, 9920),
                ("Spotify.exe", 301.0, 0.8, 18044),
                ("WindowsTerminal.exe", 96.0, 0.2, 3108),
                ("svchost.exe", 44.0, 0.0, 1204),
            ];
            Ok(procs
                .iter()
                .map(|(name, mb, cpu, pid)| {
                    let mut it = Item::new(format!("proc:{pid}"), *name)
                        .sublabel(format!("PID {pid}"))
                        .icon(Icon::named("app"))
                        .accessory(Accessory {
                            text: Some(format!("{mb:.0} MB")),
                            icon: Some(Icon::named("memory")),
                            color: None,
                        })
                        .action_label("Kill")
                        .confirm(Confirm {
                            title: format!("Kill {name}?"),
                            message: "Unsaved work in this process will be lost.".into(),
                            confirm_label: "Kill".into(),
                            destructive: true,
                        })
                        .action(|ctx| {
                            ctx.toast("Process killed", ToastKind::Success);
                            StepResult::Reload
                        });
                    if *cpu > 1.0 {
                        it = it.accessory(Accessory {
                            text: Some(format!("{cpu:.1}%")),
                            icon: Some(Icon::named("cpu")),
                            color: Some(Color::rgba(1.0, 0.62, 0.04, 1.0)),
                        });
                    }
                    it.metadata = vec![
                        ("PID".into(), pid.to_string()),
                        ("Memory".into(), format!("{mb:.0} MB")),
                        ("CPU".into(), format!("{cpu:.1}%")),
                    ];
                    it.detail = Some(format!(
                        "## {name}\nRunning since **09:41**. Started by `explorer.exe`.\n\n- Threads: 42\n- Handles: 1 204\n\n> Killing a process can lose unsaved work."
                    ));
                    it
                })
                .collect())
        }),
    )
    .icon(Icon::named("cpu"))
}

fn icons_step() -> Step {
    Step::new(
        "icons",
        "Icon Gallery",
        StepKind::List {
            load: Arc::new(|_| {
                Ok(ICON_NAMES
                    .iter()
                    .map(|n| Item::new(format!("icon:{n}"), *n).icon(Icon::named(n)))
                    .chain([
                        Item::new("icon:file-notepad", "notepad.exe")
                            .icon(Icon::File(PathBuf::from(r"C:\Windows\System32\notepad.exe"))),
                        Item::new("icon:swatch", "swatch").icon(Icon::Swatch(Color::rgba(0.48, 0.64, 0.97, 1.0))),
                    ])
                    .collect())
            }),
            grid_columns: Some(6),
            refresh: None,
        },
    )
    .icon(Icon::named("sparkle"))
}

fn themes_step() -> Step {
    Step::list(
        "themes",
        "Themes",
        Arc::new(|_| {
            Ok(commandeer_core::Theme::builtins()
                .into_iter()
                .map(|t| {
                    let name = t.name.clone();
                    let preview = name.clone();
                    let mut it = Item::new(format!("theme:{name}"), name.clone())
                        .sublabel(if t.is_light { "Light" } else { "Dark" })
                        .icon(Icon::Swatch(t.accent))
                        .action_label("Apply")
                        .action(move |ctx| {
                            let n = name.clone();
                            ctx.config.update(|c| c.theme = n);
                            StepResult::Pop
                        });
                    it.on_highlight = Some(Arc::new(move |ctx: &Ctx| ctx.ui.preview_theme(Some(&preview))));
                    it
                })
                .collect())
        }),
    )
    .icon(Icon::named("brush"))
    .on_exit(|ctx| ctx.ui.preview_theme(None))
}

impl Provider for Demo {
    fn id(&self) -> &str {
        "demo"
    }

    fn commands(&self, _ctx: &Ctx) -> Vec<Item> {
        std::thread::sleep(Duration::from_millis(40));
        let volume = self.volume.clone();
        let mixer = self.mixer.clone();
        let hotkey = self.hotkey.clone();
        let tick = Arc::new(AtomicU32::new(0));
        let mut uptime = Item::new("script:uptime", "Uptime")
            .sublabel("…")
            .icon(Icon::File(PathBuf::from(r"C:\Windows\System32\cmd.exe")))
            .section("Scripts")
            .action(|ctx| {
                ctx.toast("Uptime: 3 days, 4 hours", ToastKind::Info);
                StepResult::Stay
            });
        uptime.live = Some(LiveOutput {
            key: "uptime".into(),
            interval: Duration::from_secs(1),
            fetch: Arc::new(move |_| {
                let n = tick.fetch_add(1, Ordering::Relaxed);
                Ok(format!("up 3d 4h {}m", 12 + n))
            }),
        });
        let mut notes = Item::new("notes", "Quick Notes")
            .sublabel("3 notes")
            .icon(Icon::named("note"))
            .folder()
            .opens(|_| {
                Step::list(
                    "notes",
                    "Quick Notes",
                    Arc::new(|_| {
                        Ok(vec![
                            Item::new("n1", "Groceries")
                                .sublabel("Milk, eggs, coffee")
                                .icon(Icon::named("note")),
                            Item::new("n2", "Meeting prep")
                                .sublabel("Q3 roadmap")
                                .icon(Icon::named("note")),
                            Item::new("n3", "Ideas")
                                .sublabel("Palette themes")
                                .icon(Icon::named("note")),
                        ])
                    }),
                )
                .icon(Icon::named("note"))
            });
        notes.metadata = vec![("Notes".into(), "3".into())];
        vec![
            uptime,
            Item::new("script:backup", "Backup Dotfiles")
                .sublabel("backup.ps1")
                .icon(Icon::File(PathBuf::from(
                    r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                )))
                .section("Scripts")
                .action(|ctx| {
                    std::thread::sleep(Duration::from_millis(600));
                    ctx.toast("Backup complete", ToastKind::Success);
                    StepResult::Stay
                }),
            Item::new("volume", "Volume")
                .sublabel("System")
                .icon(Icon::named("volume"))
                .keywords(["sound", "audio"])
                .folder()
                .accessory(Accessory::text("42%"))
                .opens(move |_| volume_step(volume.clone())),
            Item::new("mixer", "Volume Mixer")
                .sublabel("System")
                .icon(Icon::named("volume"))
                .folder()
                .opens(move |_| mixer_step(mixer.clone())),
            Item::new("processes", "Processes")
                .sublabel("System")
                .icon(Icon::named("cpu"))
                .keywords(["kill", "task manager"])
                .folder()
                .opens(|_| processes_step()),
            notes,
            Item::new("new-note", "New Note")
                .sublabel("Notes")
                .icon(Icon::named("plus"))
                .folder()
                .opens(|_| form_step()),
            Item::new("base64", "Base64 Encode")
                .sublabel("Text")
                .icon(Icon::named("code"))
                .folder()
                .opens(|_| input_step()),
            Item::new("hotkey", "Change Palette Hotkey")
                .sublabel("Settings")
                .icon(Icon::named("keyboard"))
                .folder()
                .accessory(Accessory::text(self.hotkey.lock().unwrap().clone()))
                .opens(move |_| hotkey_step(hotkey.clone())),
            Item::new("themes", "Themes")
                .sublabel("Appearance")
                .icon(Icon::named("brush"))
                .folder()
                .opens(|_| themes_step()),
            Item::new("icons", "Icon Gallery")
                .sublabel("Debug")
                .icon(Icon::named("sparkle"))
                .folder()
                .opens(|_| icons_step()),
            Item::new("broken", "Broken Folder")
                .sublabel("Debug")
                .icon(Icon::named("warning"))
                .folder()
                .opens(|_| {
                    Step::list(
                        "broken",
                        "Broken Folder",
                        Arc::new(|_| Err("Provider exploded: access denied".into())),
                    )
                }),
            Item::new("restart-explorer", "Restart Explorer")
                .sublabel("System")
                .icon(Icon::named("refresh"))
                .confirm(Confirm {
                    title: "Restart Explorer?".into(),
                    message: "The taskbar and open folders will close briefly.".into(),
                    confirm_label: "Restart".into(),
                    destructive: true,
                })
                .action(|ctx| {
                    ctx.toast("Explorer restarted", ToastKind::Success);
                    StepResult::Close
                }),
            Item::new("toast-error", "Show Error Toast")
                .sublabel("Debug")
                .icon(Icon::named("warning"))
                .action(|ctx| {
                    ctx.toast("Something went wrong", ToastKind::Error);
                    StepResult::Stay
                }),
            Item::new("swatch", "Accent Colour")
                .sublabel("Appearance")
                .icon(Icon::Swatch(Color::rgba(0.97, 0.46, 0.56, 1.0))),
            Item::new("notepad", "Notepad")
                .sublabel(r"C:\Windows\System32\notepad.exe")
                .icon(Icon::File(PathBuf::from(r"C:\Windows\System32\notepad.exe")))
                .search_only(),
        ]
    }

    fn search(&self, _ctx: &Ctx, query: &str) -> Vec<Item> {
        std::thread::sleep(Duration::from_millis(80));
        vec![
            Item::new(format!("web:{query}"), format!("Search the web for \"{query}\""))
                .icon(Icon::named("globe"))
                .action_label("Search"),
        ]
    }
}

// ── Fake panels ─────────────────────────────────────────────────────────────

struct Stats;

impl Panel for Stats {
    fn id(&self) -> &str {
        "stats"
    }
    fn enabled(&self, _cfg: &Config) -> bool {
        true
    }
    fn interval(&self) -> Duration {
        Duration::from_secs(1)
    }
    fn refresh(&self, _ctx: &Ctx) -> PanelData {
        let row = |label: &str, f: f32| PanelRow {
            label: label.into(),
            value: format!("{:.0}%", f * 100.0),
            fraction: Some(f),
            hint: None,
            tone: commandeer_core::Tone::for_usage(f),
        };
        PanelData {
            title: "System".into(),
            icon: Icon::named("cpu"),
            rows: vec![row("CPU", 0.23), row("Memory", 0.64), row("GPU", 0.91)],
            error: None,
        }
    }
}

struct Usage {
    show: Arc<AtomicBool>,
}

impl Panel for Usage {
    fn id(&self) -> &str {
        "usage"
    }
    fn enabled(&self, _cfg: &Config) -> bool {
        self.show.load(Ordering::Relaxed)
    }
    fn interval(&self) -> Duration {
        Duration::from_secs(30)
    }
    fn refresh(&self, _ctx: &Ctx) -> PanelData {
        PanelData {
            title: "AI Usage".into(),
            icon: Icon::named("sparkle"),
            rows: vec![
                PanelRow {
                    label: "Claude · 5h".into(),
                    value: "42%".into(),
                    fraction: Some(0.42),
                    hint: Some("resets in 2h 13m".into()),
                    tone: commandeer_core::Tone::Normal,
                },
                PanelRow {
                    label: "Codex · weekly".into(),
                    value: "78%".into(),
                    fraction: Some(0.78),
                    hint: Some("resets Mon 09:00".into()),
                    tone: commandeer_core::Tone::Warning,
                },
                PanelRow {
                    label: "Plan".into(),
                    value: "Max".into(),
                    fraction: None,
                    hint: None,
                    tone: commandeer_core::Tone::Normal,
                },
            ],
            error: None,
        }
    }
}

// ── Script replay ───────────────────────────────────────────────────────────

fn vk_for(name: &str) -> Option<u16> {
    let vk = match name.to_ascii_lowercase().as_str() {
        "up" => 0x26,
        "down" => 0x28,
        "left" => 0x25,
        "right" => 0x27,
        "enter" => 0x0D,
        "esc" => 0x1B,
        "tab" => 0x09,
        "back" => 0x08,
        "del" => 0x2E,
        "home" => 0x24,
        "end" => 0x23,
        "pgup" => 0x21,
        "pgdn" => 0x22,
        "space" => 0x20,
        f if f.starts_with('f') && f.len() > 1 => {
            let n: u16 = f[1..].parse().ok()?;
            if !(1..=24).contains(&n) {
                return None;
            }
            0x70 + n - 1
        }
        _ => return None,
    };
    Some(vk)
}

fn settle(palette: &Palette, max: Duration) {
    let end = Instant::now() + max;
    // Let workers start, then wait for them.
    commandeer_ui::pump_for(Duration::from_millis(60));
    while Instant::now() < end && !palette.is_settled() {
        commandeer_ui::pump_for(Duration::from_millis(30));
    }
    commandeer_ui::pump_for(Duration::from_millis(60));
}

fn run_script(palette: &Palette, script: &str) {
    let hwnd = HWND(palette.hwnd() as *mut _);
    for step in script.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(text) = step.strip_prefix("type:") {
            for unit in text.encode_utf16() {
                unsafe {
                    let _ = PostMessageW(hwnd, WM_CHAR, WPARAM(unit as usize), LPARAM(1));
                }
            }
        } else if let Some(ms) = step.strip_prefix("wait:") {
            commandeer_ui::pump_for(Duration::from_millis(ms.parse().unwrap_or(100)));
            continue;
        } else if let Some(text) = step.strip_prefix("toast:") {
            palette.ctx().toast(text, ToastKind::Info);
        } else if let Some(vk) = vk_for(step) {
            unsafe {
                let _ = PostMessageW(hwnd, WM_KEYDOWN, WPARAM(vk as usize), LPARAM(1));
                let _ = PostMessageW(hwnd, WM_KEYUP, WPARAM(vk as usize), LPARAM(0xC000_0001u32 as isize));
            }
        } else {
            eprintln!("demo: unknown script step {step:?}");
        }
        settle(palette, Duration::from_secs(3));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let screenshot = arg("--screenshot");

    // Keep demo state (frecency etc.) out of the real data directory.
    let sandbox = std::env::temp_dir().join("commandeer-ui-demo");
    let _ = std::fs::create_dir_all(&sandbox);
    std::env::set_var("APPDATA", &sandbox);
    std::env::set_var("LOCALAPPDATA", &sandbox);

    let mut cfg = Config::default();
    if let Some(t) = arg("--theme") {
        cfg.theme = t;
    }
    if let Some(s) = arg("--scale").and_then(|s| s.parse().ok()) {
        cfg.palette_scale = s;
    }
    if let Some(s) = arg("--transparency").and_then(|s| s.parse().ok()) {
        cfg.transparency = s;
    }
    let config = ConfigStore::in_memory(cfg);
    let demo = Demo {
        volume: Arc::new(Mutex::new(42.0)),
        mixer: Arc::new(Mutex::new(vec![
            SliderRow {
                id: "master".into(),
                label: "Speakers".into(),
                sublabel: Some("Realtek Audio".into()),
                icon: Icon::named("volume"),
                value: 0.42,
                muted: false,
            },
            SliderRow {
                id: "spotify".into(),
                label: "Spotify".into(),
                sublabel: None,
                icon: Icon::File(PathBuf::from(r"C:\Windows\System32\notepad.exe")),
                value: 0.8,
                muted: false,
            },
            SliderRow {
                id: "discord".into(),
                label: "Discord".into(),
                sublabel: None,
                icon: Icon::named("app"),
                value: 0.35,
                muted: true,
            },
            SliderRow {
                id: "chrome".into(),
                label: "Google Chrome".into(),
                sublabel: None,
                icon: Icon::named("globe"),
                value: 1.0,
                muted: false,
            },
        ])),
        hotkey: Arc::new(Mutex::new("Alt+Space".into())),
    };
    let palette = Palette::create(PaletteOptions {
        config,
        providers: vec![Arc::new(demo)],
        panels: vec![
            Arc::new(Stats),
            Arc::new(Usage {
                show: Arc::new(AtomicBool::new(args.iter().any(|a| a == "--usage"))),
            }),
        ],
    })
    .expect("create palette");

    match screenshot {
        Some(out) => {
            palette.set_headless(true);
            palette.set_auto_hide(false);
            palette.show();
            settle(&palette, Duration::from_secs(3));
            if let Some(script) = arg("--script") {
                run_script(&palette, &script);
            }
            // Let enter animations / toasts finish fading in.
            commandeer_ui::pump_for(Duration::from_millis(250));
            let backdrop = Some(Color::rgba(0.16, 0.18, 0.22, 1.0));
            let result = palette.render_png(std::path::Path::new(&out), backdrop);
            palette.destroy();
            match result {
                Ok(()) => println!("wrote {out}"),
                Err(e) => {
                    eprintln!("demo: screenshot failed: {e}");
                    std::process::exit(1);
                }
            }
        }
        None if arg("--live-ms").is_some() => {
            // On-screen check: show for real, print the window rect (for an
            // external screen grab), then hide and exit after the given time.
            let ms: u64 = arg("--live-ms").and_then(|v| v.parse().ok()).unwrap_or(1500);
            palette.set_auto_hide(false);
            palette.show();
            settle(&palette, Duration::from_secs(3));
            if let Some(script) = arg("--script") {
                run_script(&palette, &script);
            }
            commandeer_ui::pump_for(Duration::from_millis(200));
            // Report the palette, or the HUD if the script hid the palette.
            let mut target = HWND(palette.hwnd() as *mut _);
            if !palette.is_visible() {
                if let Ok(hud) = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::FindWindowW(windows::core::w!("CommandeerHud"), None)
                } {
                    target = hud;
                }
            }
            let mut r = windows::Win32::Foundation::RECT::default();
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(target, &mut r);
            }
            println!("rect {} {} {} {}", r.left, r.top, r.right, r.bottom);
            use std::io::Write;
            let _ = std::io::stdout().flush();
            commandeer_ui::pump_for(Duration::from_millis(ms));
            palette.hide();
            commandeer_ui::pump_for(Duration::from_millis(50));
            palette.destroy();
        }
        None => {
            palette.show();
            // Exit once the palette hides (Escape / focus loss).
            let mut was_visible = false;
            loop {
                if !commandeer_ui::pump_for(Duration::from_millis(100)) {
                    break;
                }
                let visible = palette.is_visible();
                if was_visible && !visible {
                    break;
                }
                was_visible |= visible;
            }
            commandeer_ui::pump_for(Duration::from_millis(100));
            palette.destroy();
        }
    }
}
