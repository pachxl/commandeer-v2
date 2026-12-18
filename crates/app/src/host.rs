//! The hidden host window: single-instance IPC (`WM_COPYDATA`), global
//! hotkeys (`WM_HOTKEY`), the tray icon and the config-driven services.
//!
//! It is a never-shown top-level tool window rather than a message-only
//! window: message-only windows don't receive the `TaskbarCreated` broadcast
//! (needed to re-add the tray icon after Explorer restarts) and can't own the
//! foreground for the tray menu. Second launches find it by class name
//! ([`instance::HOST_CLASS`]).
//!
//! Everything here runs on the main (UI) thread. Other threads talk to it only
//! through [`post`] / [`request_quit`] / [`sync_hotkeys_blocking`].

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use commandeer_core::{ConfigStore, Ctx};
use commandeer_ui::Palette;
use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, KillTimer, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SendMessageTimeoutW, SetTimer, SMTO_NORMAL, WM_APP, WM_CONTEXTMENU, WM_COPYDATA,
    WM_ENDSESSION, WM_HOTKEY, WM_MOUSEMOVE, WM_TIMER, WM_USER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::deeplink::{self, Route};
use crate::hotkey::{Hotkeys, Slot};
use crate::instance;
use crate::log::log;
use crate::tray::{self, Tray};

const WM_APP_TRAY: u32 = WM_APP + 0x40;
const WM_APP_SYNC_HOTKEYS: u32 = WM_APP + 0x41;
const WM_APP_QUIT: u32 = WM_APP + 0x42;
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;
const TIMER_HOTKEY_RETRY: usize = 1;
/// A hotkey that failed to register (taken by another app) is retried silently this often.
const HOTKEY_RETRY_MS: u32 = 30_000;
/// A tray click within this long of seeing the palette open means the click
/// itself just auto-hid it (focus moved to the taskbar): don't re-show it.
const TRAY_HIDE_GRACE: Duration = Duration::from_millis(1000);

static HOST_HWND: AtomicIsize = AtomicIsize::new(0);
static SHUT_DOWN: AtomicBool = AtomicBool::new(false);

/// Thread-safe handles, set once in [`run`].
struct App {
    palette: Palette,
    ctx: Ctx,
}

static APP: OnceLock<App> = OnceLock::new();

/// Main-thread state.
struct Host {
    hotkeys: Hotkeys,
    tray: Tray,
    /// Last time the palette was seen open while the mouse hovered the tray icon.
    hover_visible: Option<Instant>,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
}

fn with_host<R>(f: impl FnOnce(&mut Host) -> R) -> Option<R> {
    HOST.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        guard.as_mut().map(f)
    })
}

fn app() -> &'static App {
    APP.get().expect("host::run not called")
}

fn hwnd() -> HWND {
    HWND(HOST_HWND.load(Ordering::SeqCst) as *mut _)
}

fn post(msg: u32) {
    let h = hwnd();
    if !h.0.is_null() {
        unsafe {
            let _ = PostMessageW(h, msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// Quit the app (any thread): tray icon removed, hotkeys unregistered,
/// Alt-drag disabled, message loop ended.
pub fn request_quit() {
    post(WM_APP_QUIT);
}

/// Re-register hotkeys from the current config and wait for it (worker
/// threads only — e.g. a settings step that needs the outcome). No-op when
/// the host isn't running (tests).
pub fn sync_hotkeys_blocking() {
    let h = hwnd();
    if h.0.is_null() {
        return;
    }
    unsafe {
        let mut out = 0usize;
        let _ = SendMessageTimeoutW(
            h,
            WM_APP_SYNC_HOTKEYS,
            WPARAM(0),
            LPARAM(0),
            SMTO_NORMAL,
            5000,
            Some(&mut out),
        );
    }
}

/// Re-read `frecency.json` in the palette (after a v1 re-import). No-op
/// when the host isn't running (tests).
pub fn reload_frecency() {
    if let Some(app) = APP.get() {
        app.palette.reload_frecency();
    }
}

/// Re-import v1 into the running instance on a worker thread, then toast.
pub fn import_v1_live(ctx: &Ctx) {
    let ctx = ctx.clone();
    std::thread::spawn(move || crate::migrate::import_live_and_toast(&ctx));
}

/// Start a region capture (hides the palette first). Ignored while one runs.
pub fn start_screenshot(ctx: &Ctx) {
    if commandeer_screenshot::is_running() {
        return;
    }
    ctx.ui.hide();
    commandeer_screenshot::start(ctx);
}

fn create_window() -> Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(host_proc),
            hInstance: hinst.into(),
            lpszClassName: instance::HOST_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            instance::HOST_CLASS,
            w!("Commandeer"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            hinst,
            None,
        )
    }
}

/// Create the host window, tray icon, hotkeys and services, act on the
/// first instance's own `route`, then pump messages until quit. `notice`
/// (message, is-error) replaces the "running" toast — e.g. the v1 import result.
pub fn run(palette: Palette, route: Route, notice: Option<(String, bool)>) -> i32 {
    let ctx = palette.ctx();
    let config = ctx.config.clone();
    let hwnd = match create_window() {
        Ok(h) => h,
        Err(e) => {
            log!("host: could not create the host window: {e}");
            return 1;
        }
    };
    HOST_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
    TASKBAR_CREATED.with(|c| c.set(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }));
    let _ = APP.set(App {
        palette: palette.clone(),
        ctx: ctx.clone(),
    });

    // Development / screenshot aid: keep the palette open when it loses focus.
    if std::env::var_os("COMMANDEER_KEEP_OPEN").is_some_and(|v| v == "1") {
        palette.set_auto_hide(false);
        log!("COMMANDEER_KEEP_OPEN=1: auto-hide disabled");
    }
    let mut tray = Tray::new(hwnd, WM_APP_TRAY);
    if !tray.add() {
        log!("tray: Shell_NotifyIcon(NIM_ADD) failed; waiting for TaskbarCreated");
    }
    let mut hotkeys = Hotkeys::new(hwnd);
    let hotkey_errors = hotkeys.sync(&config.get());
    for e in &hotkey_errors {
        log!("hotkey: {e}");
    }
    HOST.with(|c| {
        *c.borrow_mut() = Some(Host {
            hotkeys,
            tray,
            hover_visible: None,
        })
    });
    unsafe {
        SetTimer(hwnd, TIMER_HOTKEY_RETRY, HOTKEY_RETRY_MS, None);
    }

    start_services(&ctx, &config);

    let has_notice = notice.is_some();
    match route {
        Route::Toggle if hotkey_errors.is_empty() && !has_notice => {
            let cfg = config.get();
            let key = cfg.active_hotkey();
            if key.is_empty() {
                ctx.info("Commandeer is running \u{2014} open it from the tray icon");
            } else {
                ctx.info(format!("Commandeer is running \u{2014} press {key} to open"));
            }
        }
        Route::Toggle | Route::Autostart | Route::Quit | Route::ImportV1 => {}
        other => dispatch(other),
    }
    if let Some((msg, is_error)) = notice {
        if is_error {
            ctx.error(msg);
        } else {
            ctx.success(msg);
        }
    }
    if !hotkey_errors.is_empty() {
        ctx.error(hotkey_errors.join(" \u{00b7} "));
    }

    let code = commandeer_ui::run_message_loop();
    shutdown();
    unsafe {
        let _ = KillTimer(hwnd, TIMER_HOTKEY_RETRY);
        let _ = DestroyWindow(hwnd);
    }
    HOST_HWND.store(0, Ordering::SeqCst);
    code
}

/// Alt-drag at startup, then every config change that needs a service update.
fn start_services(ctx: &Ctx, config: &ConfigStore) {
    if config.get().window_drag {
        if let Err(e) = commandeer_windowdrag::set_enabled(true) {
            log!("windowdrag: {e}");
            ctx.error(format!("Couldn't enable Alt-drag: {e}"));
        }
    }
    match crate::registry::register_url_protocol() {
        Ok(true) => log!("registered the commandeer:// protocol"),
        Ok(false) => {}
        Err(e) => log!("could not register the commandeer:// protocol: {e}"),
    }
    // Start at login is only ever written on change; just report drift.
    let (want, have) = (config.get().start_at_login, crate::registry::autostart_enabled());
    if want != have {
        log!("start at login: config says {want}, the Run key says {have} (left as is)");
    }
    let ctx = ctx.clone();
    config.subscribe(move |old, new| {
        if old.active_hotkey() != new.active_hotkey() || old.screenshot_hotkey != new.screenshot_hotkey {
            post(WM_APP_SYNC_HOTKEYS);
        }
        if old.window_drag != new.window_drag {
            let (ctx, on) = (ctx.clone(), new.window_drag);
            // `set_enabled(false)` joins threads; never block the caller (and
            // a revert below must not run inside this listener).
            std::thread::spawn(move || {
                if let Err(e) = commandeer_windowdrag::set_enabled(on) {
                    log!("windowdrag: {e}");
                    ctx.error(format!("Couldn't toggle Alt-drag: {e}"));
                    if on {
                        ctx.config.update(|c| c.window_drag = false);
                    }
                }
            });
        }
        if old.start_at_login != new.start_at_login {
            match crate::registry::set_autostart(new.start_at_login) {
                Ok(()) => log!("start at login: {}", new.start_at_login),
                Err(e) => {
                    log!("start at login: {e}");
                    ctx.error(format!("Couldn't change start at login: {e}"));
                }
            }
        }
    });
}

fn dispatch(route: Route) {
    let App { palette, ctx } = app();
    match route {
        Route::Toggle => palette.toggle(),
        Route::Show => palette.show(),
        Route::Screenshot => start_screenshot(ctx),
        // Navigation only: folders/steps open, leaf actions are just selected.
        Route::Navigate(id) => ctx.ui.navigate_to(&id),
        Route::Quit => request_quit(),
        Route::Autostart => {}
        Route::ImportV1 => import_v1_live(ctx),
    }
}

fn sync_hotkeys(toast: bool) {
    let cfg = app().ctx.config.get();
    let Some(errors) = with_host(|h| h.hotkeys.sync(&cfg)) else {
        return;
    };
    for e in &errors {
        log!("hotkey: {e}");
    }
    if toast && !errors.is_empty() {
        app().ctx.error(errors.join(" \u{00b7} "));
    }
}

fn on_hotkey(id: i32) {
    let Some(slot) = with_host(|h| h.hotkeys.slot_for(id)).flatten() else {
        return;
    };
    log!("hotkey pressed: {slot:?}");
    match slot {
        Slot::Toggle => app().palette.toggle(),
        Slot::Screenshot => start_screenshot(&app().ctx),
    }
}

fn on_tray(hwnd: HWND, event: u32) {
    let palette = &app().palette;
    match event {
        WM_MOUSEMOVE => {
            if palette.is_visible() {
                with_host(|h| h.hover_visible = Some(Instant::now()));
            }
        }
        NIN_SELECT | NIN_KEYSELECT => {
            let just_hidden = with_host(|h| h.hover_visible.take())
                .flatten()
                .is_some_and(|t| t.elapsed() < TRAY_HIDE_GRACE);
            if palette.is_visible() || !just_hidden {
                palette.toggle();
            }
        }
        WM_CONTEXTMENU => {
            let game_mode = app().ctx.config.get().game_mode;
            // No host borrow while the menu's modal loop runs (it dispatches messages).
            match tray::menu(hwnd, game_mode) {
                tray::CMD_OPEN => palette.show(),
                tray::CMD_SCREENSHOT => start_screenshot(&app().ctx),
                tray::CMD_GAME_MODE => toggle_game_mode(&app().ctx),
                tray::CMD_SETTINGS => app().ctx.ui.navigate_to(crate::settings::SETTINGS_ID),
                tray::CMD_QUIT => request_quit(),
                _ => {}
            }
        }
        _ => {}
    }
}

/// Flip Game Mode (tray menu / settings) and say which hotkey is now active.
pub fn toggle_game_mode(ctx: &Ctx) {
    ctx.config.update(|c| c.game_mode = !c.game_mode);
    let cfg = ctx.config.get();
    let key = cfg.active_hotkey();
    let key = if key.is_empty() { "not set" } else { key };
    let state = if cfg.game_mode { "on" } else { "off" };
    ctx.success(format!("Game Mode {state} \u{2014} toggle hotkey is {key}"));
}

/// Release everything the app holds system-wide. Idempotent.
fn shutdown() {
    if SHUT_DOWN.swap(true, Ordering::SeqCst) {
        return;
    }
    log!("shutting down");
    with_host(|h| {
        h.hotkeys.unregister_all();
        h.tray.remove();
    });
    if let Err(e) = commandeer_windowdrag::set_enabled(false) {
        log!("windowdrag: {e}");
    }
    if let Some(app) = APP.get() {
        app.palette.destroy();
    }
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA => {
            let cds = &*(lp.0 as *const COPYDATASTRUCT);
            if cds.dwData != instance::COPYDATA_ARGS || APP.get().is_none() {
                return LRESULT(0);
            }
            let bytes = if cds.lpData.is_null() {
                &[][..]
            } else {
                std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)
            };
            let args = instance::decode_args(bytes).unwrap_or_default();
            let route = deeplink::parse_args(&args);
            log!("second launch {args:?} -> {route:?}");
            // Quit is posted so the sender isn't kept waiting on the teardown.
            dispatch(route);
            LRESULT(1)
        }
        WM_HOTKEY => {
            on_hotkey(wp.0 as i32);
            LRESULT(0)
        }
        WM_APP_TRAY => {
            on_tray(hwnd, (lp.0 as u32) & 0xFFFF);
            LRESULT(0)
        }
        WM_APP_SYNC_HOTKEYS => {
            sync_hotkeys(true);
            LRESULT(0)
        }
        WM_APP_QUIT => {
            shutdown();
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_HOTKEY_RETRY => {
            if with_host(|h| h.hotkeys.any_failed()).unwrap_or(false) {
                sync_hotkeys(false);
            }
            LRESULT(0)
        }
        WM_ENDSESSION => {
            if wp.0 != 0 {
                // Logging off / shutting down: the process ends after this returns.
                shutdown();
            }
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED.with(Cell::get) => {
            log!("Explorer restarted: re-adding the tray icon");
            with_host(|h| {
                if !h.tray.add() {
                    log!("tray: re-adding the icon failed");
                }
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
