//! Palette state machine (UI thread): navigation, provider/loader/worker
//! orchestration, timers and lifecycle. Input handling lives in `input.rs`,
//! layout + drawing in `paint.rs`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

use commandeer_core::{
    ConfigStore, Ctx, FieldKind, FormValues, Item, Panel, PanelData, Provider, SliderRow, Step, StepKind, StepResult,
    Theme, ToastKind,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use crate::frecency::{self, Frecency};
use crate::gfx::{self, Device, Factories, WindowSurface};
use crate::handle::{spawn, Msg, Shared};
use crate::nav::{self, NavStack};
use crate::ranking;
use crate::shellicon::{IconLoader, Pixels};
use crate::style;
use crate::textedit::{TextBuf, Utf16Assembler};
use crate::window::{self, Effect};

pub const TIMER_TICK: usize = 1;
pub const TIMER_ANIM: usize = 2;
pub const TIMER_SEARCH: usize = 3;
pub const TIMER_SLIDER: usize = 4;
pub const TIMER_HUD: usize = 5;

const SEARCH_DEBOUNCE_MS: u32 = 120;
const SLIDER_THROTTLE: Duration = Duration::from_millis(30);
const TOAST_TTL: Duration = Duration::from_millis(2000);
const TOAST_ERROR_TTL: Duration = Duration::from_millis(3500);
/// Busy visuals only after this long, so instant actions don't flash a spinner.
pub const BUSY_GRACE: Duration = Duration::from_millis(150);

/// One visible row of a list/grid.
#[derive(Clone)]
pub struct Row {
    pub item: Arc<Item>,
    /// Matched char positions in the label.
    pub hl: Vec<usize>,
    /// Display sublabel (root search prefixes the section).
    pub sub: Option<String>,
}

pub struct FieldState {
    pub text: TextBuf,
    pub checked: bool,
    pub choice: usize,
    pub error: Option<String>,
}

pub struct RowWrite {
    pub in_flight: bool,
    pub desired: Option<f64>,
    /// Keep the local mute state until this instant (optimistic toggle).
    pub mute_hold: Option<Instant>,
}

pub enum Body {
    Root,
    List {
        items: Vec<Arc<Item>>,
        loading: bool,
        error: Option<String>,
        seq: u64,
        grid: Option<u32>,
        refresh: Option<Duration>,
        next_refresh: Option<Instant>,
    },
    Input,
    Slider {
        value: f64,
        loaded: bool,
        in_flight: bool,
        sent: Option<f64>,
        last_send: Option<Instant>,
    },
    Form {
        fields: Vec<FieldState>,
        focus: usize,
        /// Open dropdown: (field index, highlighted option).
        dropdown: Option<(usize, usize)>,
        scroll: f32,
    },
    Hotkey {
        /// Modifiers held right now (live hint), e.g. "Ctrl+Shift+".
        held: String,
        /// Last committed combination (shown while the commit runs).
        pressed: Option<String>,
    },
    SliderList {
        rows: Vec<SliderRow>,
        loading: bool,
        error: Option<String>,
        seq: u64,
        refresh: Option<Duration>,
        next_refresh: Option<Instant>,
        writes: HashMap<String, RowWrite>,
    },
}

pub struct Level {
    pub id: u64,
    pub step: Option<Step>,
    pub query: TextBuf,
    pub selected: usize,
    /// Vertical scroll of the list/grid/mixer in px.
    pub scroll: f32,
    /// Horizontal scroll of the search text in px.
    pub query_scroll: f32,
    /// The user moved the selection since the last query change.
    pub user_moved: bool,
    pub body: Body,
}

impl Level {
    pub fn grid(&self) -> Option<u32> {
        match &self.body {
            Body::List { grid, .. } => *grid,
            _ => None,
        }
    }
    pub fn has_search(&self) -> bool {
        matches!(self.body, Body::Root | Body::List { .. } | Body::Input)
    }
}

pub struct Toast {
    pub message: String,
    pub kind: ToastKind,
    pub born: Instant,
    pub ttl: Duration,
}

pub struct ConfirmState {
    pub item: Arc<Item>,
    pub focus_confirm: bool,
}

#[derive(Default)]
pub struct LiveState {
    pub in_flight: bool,
    pub next_due: Option<Instant>,
    /// A forced refresh arrived while a fetch was in flight: fetch again as
    /// soon as it lands (its result may predate the refresh).
    pub force_again: bool,
}

#[derive(Default)]
pub struct PanelState {
    pub data: Option<PanelData>,
    pub in_flight: bool,
    pub next_due: Option<Instant>,
    pub enabled: bool,
}

/// What a mouse drag is manipulating.
#[derive(Clone, Debug, PartialEq)]
pub enum Drag {
    None,
    /// Scrollbar thumb: grab offset within the thumb.
    Scrollbar {
        grab: f32,
    },
    Slider,
    MixerSlider(usize),
    SearchText,
    FieldText(usize),
}

/// Hit-test targets recorded while painting.
#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    Row(usize),
    SearchText,
    Scrollbar,
    ScrollTrack,
    FooterAction,
    ConfirmOk,
    ConfirmCancel,
    ConfirmBackdrop,
    SliderTrack,
    FieldText(usize),
    Checkbox(usize),
    Dropdown(usize),
    DropdownOption(usize, usize),
    Submit,
    MixerRow(usize),
    MixerTrack(usize),
    MixerMute(usize),
    Detail,
    Crumb(usize),
}

pub struct HudState {
    pub hwnd: HWND,
    pub surface: Option<(u64, WindowSurface)>,
    pub message: String,
    pub kind: ToastKind,
    pub born: Instant,
    pub visible: bool,
    pub dpi: u32,
    pub size: (i32, i32),
}

pub struct App {
    pub shared: Arc<Shared>,
    rx: Receiver<Msg>,
    pub ctx: Ctx,
    pub config: ConfigStore,
    pub hwnd: HWND,
    pub visible: bool,
    pub auto_hide: bool,
    /// Never put the window on screen (screenshot tooling): "showing" only
    /// updates state and renders.
    pub headless: bool,

    pub providers: Vec<Arc<dyn Provider>>,
    pub panels: Vec<Arc<dyn Panel>>,

    // Appearance
    pub theme: Theme,
    pub preview: Option<Theme>,
    pub dpi: u32,
    pub palette_scale: f32,
    pub transparency: f32,
    /// DWM acrylic backdrop available (else the background is painted opaque).
    pub backdrop: bool,

    // Graphics
    pub fx: Factories,
    pub device: Option<Device>,
    pub device_gen: u64,
    pub surface: Option<(u64, WindowSurface)>,
    pub bitmaps: HashMap<(PathBuf, u32), ID2D1Bitmap1>,
    pub bitmap_gen: u64,
    pub pixels: HashMap<(PathBuf, u32), Option<Pixels>>,
    pub icon_pending: HashSet<(PathBuf, u32)>,
    loader: IconLoader,
    /// Physical window rect (x, y, w, h).
    pub win_rect: (i32, i32, i32, i32),

    // Navigation + data
    pub nav: NavStack<Level>,
    next_id: u64,
    root_slots: Vec<Option<Vec<Arc<Item>>>>,
    root_gen: u64,
    pub root_pending: usize,
    pub root_items: Vec<Arc<Item>>,
    search_slots: Vec<Vec<Arc<Item>>>,
    search_gen: u64,
    pub search_pending: usize,
    pub rows: Vec<Row>,
    pub frecency: Frecency,

    pub live_cache: HashMap<String, String>,
    live_state: HashMap<String, LiveState>,
    pub panel_states: Vec<PanelState>,

    pub toasts: Vec<Toast>,
    pub hud: Option<HudState>,
    pub confirm: Option<ConfirmState>,
    /// Token of the running action; `Some` = busy (Enter ignored).
    pub busy: Option<u64>,
    pub busy_since: Instant,
    highlight_in_flight: bool,
    highlight_pending: Option<Arc<Item>>,
    pending_nav: Option<String>,

    // Input state
    pub drag: Drag,
    pub hover: Option<Hit>,
    pub last_mouse: Option<(i32, i32)>,
    pub hits: Vec<(gfx::Rect, Hit)>,
    pub utf16: Utf16Assembler,
    pub caret_epoch: Instant,
    pub detail_scroll: f32,
    pub last_click: Option<(Instant, Hit)>,
    pub text_boxes: Vec<crate::paint::TextBox>,
    pub caret_rect: Option<(f32, f32, f32)>,

    pub anim_epoch: Instant,
    anim_running: bool,
    tick_running: bool,
    dirty: bool,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        shared: Arc<Shared>,
        rx: Receiver<Msg>,
        ctx: Ctx,
        config: ConfigStore,
        hwnd: HWND,
        providers: Vec<Arc<dyn Provider>>,
        panels: Vec<Arc<dyn Panel>>,
        fx: Factories,
    ) -> App {
        let cfg = config.get();
        let theme = Theme::by_name(&cfg.theme);
        let loader_shared = shared.clone();
        let loader = IconLoader::start(move |path, px, pixels| loader_shared.post(Msg::Icon { path, px, pixels }));
        let (_, dpi) = window::window_monitor(hwnd);
        let root = Level {
            id: 0,
            step: None,
            query: TextBuf::default(),
            selected: 0,
            scroll: 0.0,
            query_scroll: 0.0,
            user_moved: false,
            body: Body::Root,
        };
        let n_prov = providers.len();
        let n_pan = panels.len();
        let mut app = App {
            shared,
            rx,
            ctx,
            config,
            hwnd,
            visible: false,
            auto_hide: true,
            headless: false,
            providers,
            panels,
            theme,
            preview: None,
            dpi,
            palette_scale: cfg.palette_scale as f32,
            transparency: cfg.transparency as f32,
            backdrop: window::enable_backdrop(hwnd),
            fx,
            device: None,
            device_gen: 0,
            surface: None,
            bitmaps: HashMap::new(),
            bitmap_gen: 0,
            pixels: HashMap::new(),
            icon_pending: HashSet::new(),
            loader,
            win_rect: (0, 0, 0, 0),
            nav: NavStack::new(root),
            next_id: 1,
            root_slots: vec![None; n_prov],
            root_gen: 0,
            root_pending: 0,
            root_items: Vec::new(),
            search_slots: vec![Vec::new(); n_prov],
            search_gen: 0,
            search_pending: 0,
            rows: Vec::new(),
            frecency: Frecency::load(),
            live_cache: HashMap::new(),
            live_state: HashMap::new(),
            panel_states: (0..n_pan).map(|_| PanelState::default()).collect(),
            toasts: Vec::new(),
            hud: None,
            confirm: None,
            busy: None,
            busy_since: Instant::now(),
            highlight_in_flight: false,
            highlight_pending: None,
            pending_nav: None,
            drag: Drag::None,
            hover: None,
            last_mouse: None,
            hits: Vec::new(),
            utf16: Utf16Assembler::default(),
            caret_epoch: Instant::now(),
            detail_scroll: 0.0,
            last_click: None,
            text_boxes: Vec::new(),
            caret_rect: None,
            anim_epoch: Instant::now(),
            anim_running: false,
            tick_running: false,
            dirty: true,
        };
        app.apply_dwm();
        // Warm the root cache so the first open is already populated.
        app.refresh_root();
        app
    }

    pub fn theme(&self) -> &Theme {
        self.preview.as_ref().unwrap_or(&self.theme)
    }

    /// DIP → physical pixel factor.
    pub fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0 * self.palette_scale
    }

    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    pub fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn apply_dwm(&self) {
        let t = self.theme();
        let border = style::over(
            t.border_strong,
            style::over(t.bg, commandeer_core::Color::rgba(0.0, 0.0, 0.0, 1.0)),
        );
        window::apply_dwm_theme(self.hwnd, !t.is_light, border);
    }

    // ── Worker messages ────────────────────────────────────────────────────

    /// Drain the channel (called on `WM_APP_WAKE`).
    pub fn drain(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            self.handle_msg(msg);
        }
    }

    fn handle_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Toast(m, k) => self.toast(m, k),
            Msg::Show => self.show(),
            Msg::Hide => self.hide(),
            Msg::Toggle => {
                if self.visible {
                    self.hide()
                } else {
                    self.show()
                }
            }
            Msg::Reload => self.reload_current(),
            Msg::ApplyAppearance => self.apply_appearance(),
            Msg::PreviewTheme(name) => {
                self.preview = name.map(|n| Theme::by_name(&n));
                self.apply_dwm();
                self.dirty = true;
            }
            Msg::NavigateTo(id) => self.navigate_to(id),
            Msg::ReloadFrecency => {
                self.frecency = Frecency::load();
                self.reload_current();
            }
            Msg::RootCommands { gen, provider, items } => {
                if gen != self.root_gen {
                    return;
                }
                if let Some(items) = items_opt(items) {
                    self.root_slots[provider] = Some(items.into_iter().map(Arc::new).collect());
                }
                self.root_pending = self.root_pending.saturating_sub(1);
                self.rebuild_root();
                if self.nav.depth() == 0 {
                    self.refilter(true);
                }
                self.try_resolve_nav();
                self.dirty = true;
            }
            Msg::SearchResults { gen, provider, items } => {
                if gen != self.search_gen {
                    return;
                }
                self.search_slots[provider] = items.into_iter().map(Arc::new).collect();
                self.search_pending = self.search_pending.saturating_sub(1);
                if self.nav.depth() == 0 {
                    self.refilter(true);
                }
                self.dirty = true;
            }
            Msg::StepLoaded { level, seq, result } => {
                let is_top = self.nav.top().id == level;
                let Some(l) = self.level_mut(level) else { return };
                if let Body::List {
                    items,
                    loading,
                    error,
                    seq: s,
                    refresh,
                    next_refresh,
                    ..
                } = &mut l.body
                {
                    if *s != seq {
                        return;
                    }
                    *loading = false;
                    match result {
                        Ok(v) => {
                            *items = v.into_iter().map(Arc::new).collect();
                            *error = None;
                        }
                        Err(e) => *error = Some(e),
                    }
                    *next_refresh = refresh.map(|d| Instant::now() + d);
                }
                if is_top {
                    self.refilter(true);
                }
                self.dirty = true;
            }
            Msg::SliderLoaded { level, value } => {
                if let Some(l) = self.level_mut(level) {
                    if let (Body::Slider { value: v, loaded, .. }, Some(step)) = (&mut l.body, &l.step) {
                        if let StepKind::Slider { min, max, .. } = &step.kind {
                            *v = value.clamp(*min, *max);
                            *loaded = true;
                        }
                    }
                }
                self.dirty = true;
            }
            Msg::SliderSent { level } => {
                if let Some(l) = self.level_mut(level) {
                    if let Body::Slider { in_flight, .. } = &mut l.body {
                        *in_flight = false;
                    }
                }
                self.slider_schedule();
            }
            Msg::SliderRowsLoaded { level, seq, result } => {
                if let Some(l) = self.level_mut(level) {
                    let selected_id = match &l.body {
                        Body::SliderList { rows, .. } => rows.get(l.selected).map(|r| r.id.clone()),
                        _ => None,
                    };
                    let old_sel = l.selected;
                    if let Body::SliderList {
                        rows,
                        loading,
                        error,
                        seq: s,
                        refresh,
                        next_refresh,
                        writes,
                    } = &mut l.body
                    {
                        if *s != seq {
                            return;
                        }
                        *loading = false;
                        *next_refresh = refresh.map(|d| Instant::now() + d);
                        match result {
                            Ok(mut incoming) => {
                                let now = Instant::now();
                                // Rows with writes in flight keep their local value/mute.
                                for r in incoming.iter_mut() {
                                    if let (Some(w), Some(prev)) =
                                        (writes.get(&r.id), rows.iter().find(|p| p.id == r.id))
                                    {
                                        if w.in_flight || w.desired.is_some() {
                                            r.value = prev.value;
                                        }
                                        if w.mute_hold.is_some_and(|t| t > now) {
                                            r.muted = prev.muted;
                                        }
                                    }
                                }
                                *rows = incoming;
                                *error = None;
                            }
                            Err(e) => *error = Some(e),
                        }
                        let count = rows.len();
                        l.selected = nav::restore_selection(
                            selected_id.as_deref(),
                            old_sel,
                            rows.iter().map(|r| r.id.as_str()),
                            count,
                        );
                    }
                }
                self.dirty = true;
            }
            Msg::SliderRowSent { level, row } => self.mixer_row_sent(level, row),
            Msg::ActionDone { level, result } => {
                if self.busy != Some(level) {
                    return;
                }
                self.busy = None;
                self.apply_result(result);
                self.dirty = true;
            }
            Msg::HighlightDone => {
                self.highlight_in_flight = false;
                if let Some(item) = self.highlight_pending.take() {
                    self.run_highlight(item);
                }
            }
            Msg::LiveValue { key, result } => {
                let text = match result {
                    Ok(s) => s.trim().lines().next().unwrap_or("").to_string(),
                    Err(e) => format!("⚠ {e}"),
                };
                self.live_cache.insert(key.clone(), text);
                let mut again = false;
                if let Some(st) = self.live_state.get_mut(&key) {
                    st.in_flight = false;
                    if std::mem::take(&mut st.force_again) {
                        st.next_due = None;
                        again = true;
                    }
                }
                if again {
                    self.poll(false);
                }
                self.dirty = true;
            }
            Msg::PanelData { index, data } => {
                if let Some(p) = self.panel_states.get_mut(index) {
                    p.data = Some(data);
                    p.in_flight = false;
                }
                self.dirty = true;
            }
            Msg::Icon { path, px, pixels } => {
                let key = (path, px);
                self.icon_pending.remove(&key);
                self.pixels.insert(key, pixels);
                self.dirty = true;
            }
        }
    }

    fn level_mut(&mut self, id: u64) -> Option<&mut Level> {
        self.nav.levels_mut().iter_mut().find(|l| l.id == id)
    }

    // ── Visibility ─────────────────────────────────────────────────────────

    pub fn show(&mut self) {
        if self.visible {
            self.focus();
            return;
        }
        let (work, dpi) = window::cursor_monitor();
        self.dpi = dpi;
        self.visible = true;
        self.caret_epoch = Instant::now();
        self.last_mouse = None;
        self.refresh_root();
        self.refilter(true);
        self.start_tick();
        self.poll(true);
        // Size for the current content, render the first frame while hidden,
        // then position + show (the Effect runs after rendering).
        let (w, h) = self.physical_size();
        let x = work.left + ((work.right - work.left) - w) / 2;
        let y = work.top + (work.bottom - work.top) / 5;
        self.win_rect = (x, y, w, h);
        self.dirty = true;
        self.render_if_dirty();
        if !self.headless {
            window::queue(Effect::Show {
                hwnd: self.hwnd,
                x,
                y,
                w,
                h,
            });
        }
        if let Some(hud) = &mut self.hud {
            if hud.visible {
                hud.visible = false;
                window::queue(Effect::HideHud(hud.hwnd));
            }
        }
    }

    fn focus(&self) {
        if !self.headless {
            window::queue(Effect::Focus(self.hwnd));
        }
    }

    pub fn hide(&mut self) {
        if !self.visible {
            return;
        }
        self.visible = false;
        window::queue(Effect::Hide(self.hwnd));
        if self.drag != Drag::None {
            self.drag = Drag::None;
            window::queue(Effect::ReleaseCapture);
        }
        self.reset_to_root();
        self.toasts.clear();
        self.busy = None;
        self.stop_timers();
    }

    /// Back to the root with an empty query; exited steps get `on_exit`.
    pub fn reset_to_root(&mut self) {
        for level in self.nav.reset() {
            self.exit_level(level);
        }
        let root = self.nav.root_mut();
        root.query.clear();
        root.selected = 0;
        root.scroll = 0.0;
        root.query_scroll = 0.0;
        root.user_moved = false;
        self.confirm = None;
        self.pending_nav = None;
        self.search_slots.iter_mut().for_each(Vec::clear);
        self.search_gen += 1;
        self.search_pending = 0;
        self.detail_scroll = 0.0;
        self.refilter(false);
        self.dirty = true;
    }

    fn exit_level(&mut self, level: Level) {
        if let Some(cb) = level.step.and_then(|s| s.on_exit) {
            let ctx = self.ctx.clone();
            spawn(&self.shared, None, move || {
                cb(&ctx);
                None
            });
        }
    }

    pub fn apply_appearance(&mut self) {
        let cfg = self.config.get();
        self.theme = Theme::by_name(&cfg.theme);
        self.palette_scale = cfg.palette_scale.clamp(0.5, 1.5) as f32;
        self.transparency = cfg.transparency.clamp(0.0, 0.9) as f32;
        self.apply_dwm();
        // Icon bitmaps are sized for the old scale.
        self.bitmaps.clear();
        if self.visible {
            let (work, dpi) = window::window_monitor(self.hwnd);
            self.dpi = dpi;
            let (w, h) = self.physical_size();
            let x = work.left + ((work.right - work.left) - w) / 2;
            self.win_rect = (x, self.win_rect.1, w, h);
            window::queue(Effect::Resize {
                hwnd: self.hwnd,
                x,
                y: self.win_rect.1,
                w,
                h,
            });
        }
        self.dirty = true;
    }

    // ── Timers ─────────────────────────────────────────────────────────────

    fn start_tick(&mut self) {
        if !self.tick_running {
            unsafe { SetTimer(self.hwnd, TIMER_TICK, 100, None) };
            self.tick_running = true;
        }
    }

    fn stop_timers(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_TICK);
            let _ = KillTimer(self.hwnd, TIMER_ANIM);
            let _ = KillTimer(self.hwnd, TIMER_SEARCH);
        }
        self.tick_running = false;
        self.anim_running = false;
    }

    /// Run the 16ms animation timer while something animates.
    pub fn update_anim_timer(&mut self) {
        let want = self.visible && self.wants_animation();
        if want && !self.anim_running {
            unsafe { SetTimer(self.hwnd, TIMER_ANIM, 16, None) };
            self.anim_running = true;
        } else if !want && self.anim_running {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_ANIM);
            }
            self.anim_running = false;
        }
    }

    fn wants_animation(&self) -> bool {
        self.is_loading() || self.busy.is_some() || !self.toasts.is_empty()
    }

    /// Is the current view waiting for data (drives the spinner)?
    pub fn is_loading(&self) -> bool {
        let top = self.nav.top();
        match &top.body {
            Body::Root => {
                (self.root_pending > 0 && self.root_items.is_empty())
                    || (self.search_pending > 0 && !top.query.is_empty())
            }
            Body::List { loading, .. } => *loading,
            Body::SliderList { loading, .. } => *loading,
            Body::Slider { loaded, .. } => !*loaded,
            _ => false,
        }
    }

    pub fn on_timer(&mut self, id: usize) {
        match id {
            TIMER_TICK => {
                self.poll(false);
                let now = Instant::now();
                let before = self.toasts.len();
                self.toasts
                    .retain(|t| now.duration_since(t.born) < t.ttl + Duration::from_millis(200));
                if before != self.toasts.len() {
                    self.dirty = true;
                }
                // Caret blink.
                if self.caret_needed() {
                    self.dirty = true;
                }
            }
            TIMER_ANIM => {
                self.dirty = true;
            }
            TIMER_SEARCH => {
                unsafe {
                    let _ = KillTimer(self.hwnd, TIMER_SEARCH);
                }
                self.run_search();
            }
            TIMER_SLIDER => {
                unsafe {
                    let _ = KillTimer(self.hwnd, TIMER_SLIDER);
                }
                self.slider_schedule();
            }
            TIMER_HUD => self.hud_tick(),
            _ => {}
        }
        self.update_anim_timer();
    }

    fn caret_needed(&self) -> bool {
        let top = self.nav.top();
        top.has_search() || matches!(top.body, Body::Form { .. })
    }

    /// Periodic work while visible: live outputs, panels, step refreshes.
    fn poll(&mut self, force: bool) {
        if !self.visible {
            return;
        }
        let now = Instant::now();
        // Panels.
        let cfg = self.config.get();
        for (i, panel) in self.panels.iter().enumerate() {
            let st = &mut self.panel_states[i];
            let enabled = panel.enabled(&cfg);
            if enabled != st.enabled {
                st.enabled = enabled;
                self.dirty = true;
            }
            if !enabled || st.in_flight {
                continue;
            }
            if force || st.next_due.is_none_or(|d| now >= d) {
                st.in_flight = true;
                st.next_due = Some(now + panel.interval().max(Duration::from_millis(250)));
                let (panel, ctx) = (panel.clone(), self.ctx.clone());
                let fallback = Msg::PanelData {
                    index: i,
                    data: PanelData {
                        title: panel.id().to_string(),
                        error: Some("panel refresh failed".into()),
                        ..Default::default()
                    },
                };
                spawn(&self.shared, Some(fallback), move || {
                    Some(Msg::PanelData {
                        index: i,
                        data: panel.refresh(&ctx),
                    })
                });
            }
        }
        // Live outputs of on-screen rows.
        let (first, last) = self.visible_row_range();
        for row in self.rows.iter().take(last).skip(first) {
            let Some(live) = &row.item.live else { continue };
            let st = self.live_state.entry(live.key.clone()).or_default();
            if st.in_flight || st.next_due.is_some_and(|d| now < d) {
                continue;
            }
            st.in_flight = true;
            st.next_due = Some(now + live.interval.max(Duration::from_millis(250)));
            let (fetch, key, ctx) = (live.fetch.clone(), live.key.clone(), self.ctx.clone());
            let fallback = Msg::LiveValue {
                key: key.clone(),
                result: Err("failed".into()),
            };
            spawn(&self.shared, Some(fallback), move || {
                Some(Msg::LiveValue {
                    result: fetch(&ctx),
                    key,
                })
            });
        }
        // Periodic step reloads.
        let top = self.nav.top();
        let due = match &top.body {
            Body::List {
                next_refresh: Some(t),
                loading: false,
                ..
            } => now >= *t,
            Body::SliderList {
                next_refresh: Some(t),
                loading: false,
                ..
            } => now >= *t,
            _ => false,
        };
        if due {
            self.reload_current();
        }
    }

    /// Index range of rows currently on screen (approximate for grids).
    pub fn visible_row_range(&self) -> (usize, usize) {
        let top = self.nav.top();
        let n = self.rows.len();
        match top.grid() {
            Some(cols) => {
                let cols = cols.max(1) as usize;
                let row_h = style::GRID_CELL_H + style::GRID_GAP;
                let first = (top.scroll / row_h).floor().max(0.0) as usize * cols;
                let count = ((style::LIST_MAX_H / row_h).ceil() as usize + 1) * cols;
                (first.min(n), (first + count).min(n))
            }
            None => {
                let first = (top.scroll / style::ROW_H).floor().max(0.0) as usize;
                let count = (style::LIST_MAX_H / style::ROW_H).ceil() as usize + 1;
                (first.min(n), (first + count).min(n))
            }
        }
    }

    // ── Root list + provider search ────────────────────────────────────────

    pub fn refresh_root(&mut self) {
        self.root_gen += 1;
        self.root_pending = self.providers.len();
        let gen = self.root_gen;
        for (i, p) in self.providers.iter().enumerate() {
            let (p, ctx) = (p.clone(), self.ctx.clone());
            let fallback = Msg::RootCommands {
                gen,
                provider: i,
                items: Vec::new(),
            };
            // An empty fallback vector means "keep the cached slot" (see items_opt).
            spawn(&self.shared, Some(fallback), move || {
                Some(Msg::RootCommands {
                    gen,
                    provider: i,
                    items: wrap_items(p.commands(&ctx)),
                })
            });
        }
    }

    fn rebuild_root(&mut self) {
        let mut seen = HashSet::new();
        self.root_items = self
            .root_slots
            .iter()
            .flatten()
            .flatten()
            .filter(|i| seen.insert(i.id.clone()))
            .cloned()
            .collect();
    }

    /// Debounce a provider search for the current root query.
    pub fn schedule_search(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_SEARCH);
        }
        self.search_gen += 1;
        self.search_slots.iter_mut().for_each(Vec::clear);
        let q = self.nav.root().query.text().trim().to_string();
        if q.is_empty() || self.providers.is_empty() {
            self.search_pending = 0;
            return;
        }
        self.search_pending = self.providers.len();
        unsafe { SetTimer(self.hwnd, TIMER_SEARCH, SEARCH_DEBOUNCE_MS, None) };
    }

    fn run_search(&mut self) {
        let q = self.nav.root().query.text().trim().to_string();
        if q.is_empty() || self.nav.depth() != 0 {
            self.search_pending = 0;
            return;
        }
        let gen = self.search_gen;
        for (i, p) in self.providers.iter().enumerate() {
            let (p, ctx, q) = (p.clone(), self.ctx.clone(), q.clone());
            let fallback = Msg::SearchResults {
                gen,
                provider: i,
                items: Vec::new(),
            };
            spawn(&self.shared, Some(fallback), move || {
                Some(Msg::SearchResults {
                    gen,
                    provider: i,
                    items: p.search(&ctx, &q),
                })
            });
        }
    }

    /// Recompute visible rows for the top level. `keep` restores the selection
    /// by id (unless the user hasn't moved since the query changed).
    pub fn refilter(&mut self, keep: bool) {
        let old_id = self.rows.get(self.nav.top().selected).map(|r| r.item.id.clone());
        let top = self.nav.top();
        let query = top.query.text().to_string();
        let rows: Vec<Row> = match &top.body {
            Body::Root if query.trim().is_empty() => self
                .root_items
                .iter()
                .filter(|i| shown_on_front_page(i))
                .map(|i| Row {
                    item: i.clone(),
                    hl: Vec::new(),
                    sub: i.sublabel.clone(),
                })
                .collect(),
            Body::Root => {
                let mut seen = HashSet::new();
                let merged: Vec<Arc<Item>> = self
                    .root_items
                    .iter()
                    .chain(self.search_slots.iter().flatten())
                    .filter(|i| seen.insert(i.id.clone()))
                    .cloned()
                    .collect();
                let now = frecency::now_ms();
                let fr = &self.frecency;
                ranking::rank_root(&merged, query.trim(), |id| fr.bonus(id, now))
                    .into_iter()
                    .map(|idx| {
                        let i = &merged[idx];
                        let sub = match (&i.section, &i.sublabel) {
                            (Some(s), Some(l)) => Some(format!("{s} · {l}")),
                            (Some(s), None) => Some(s.clone()),
                            (None, l) => l.clone(),
                        };
                        Row {
                            hl: ranking::label_highlights(query.trim(), &i.label),
                            item: i.clone(),
                            sub,
                        }
                    })
                    .collect()
            }
            Body::List { items, .. } => ranking::filter_step(items, &query)
                .into_iter()
                .map(|idx| {
                    let i = &items[idx];
                    Row {
                        hl: ranking::label_highlights(&query, &i.label),
                        item: i.clone(),
                        sub: i.sublabel.clone(),
                    }
                })
                .collect(),
            _ => Vec::new(),
        };
        self.rows = rows;
        let count = self.rows.len();
        let top = self.nav.top_mut();
        top.selected = if keep && top.user_moved {
            nav::restore_selection(
                old_id.as_deref(),
                top.selected,
                self.rows.iter().map(|r| r.item.id.as_str()),
                count,
            )
        } else if keep {
            nav::clamp_index(top.selected, count)
        } else {
            0
        };
        self.clamp_scroll();
        self.dirty = true;
    }

    /// Called after the query text of the top level changed.
    pub fn query_changed(&mut self) {
        let top = self.nav.top_mut();
        top.selected = 0;
        top.scroll = 0.0;
        top.user_moved = false;
        self.detail_scroll = 0.0;
        if self.nav.depth() == 0 {
            self.schedule_search();
        }
        if matches!(self.nav.top().body, Body::Root | Body::List { .. }) {
            self.refilter(false);
        }
        self.caret_epoch = Instant::now();
        self.dirty = true;
    }

    // ── Steps ──────────────────────────────────────────────────────────────

    pub fn push_step(&mut self, step: Step, replace: bool) {
        let id = self.new_id();
        let same = replace && self.nav.top().step.as_ref().is_some_and(|s| s.id == step.id);
        let body = match &step.kind {
            StepKind::List {
                grid_columns, refresh, ..
            } => Body::List {
                items: Vec::new(),
                loading: true,
                error: None,
                seq: 0,
                grid: grid_columns.map(|c| c.max(1)),
                refresh: *refresh,
                next_refresh: None,
            },
            StepKind::Input { .. } => Body::Input,
            StepKind::Slider { min, .. } => Body::Slider {
                value: *min,
                loaded: false,
                in_flight: false,
                sent: None,
                last_send: None,
            },
            StepKind::Form { fields, .. } => Body::Form {
                fields: fields.iter().map(field_state).collect(),
                focus: 0,
                dropdown: None,
                scroll: 0.0,
            },
            StepKind::HotkeyCapture { .. } => Body::Hotkey {
                held: String::new(),
                pressed: None,
            },
            StepKind::SliderList { refresh, .. } => Body::SliderList {
                rows: Vec::new(),
                loading: true,
                error: None,
                seq: 0,
                refresh: *refresh,
                next_refresh: None,
                writes: HashMap::new(),
            },
        };
        let query = match &step.kind {
            StepKind::Input { initial, .. } => TextBuf::new(initial.clone()),
            _ => TextBuf::default(),
        };
        let mut level = Level {
            id,
            step: Some(step),
            query,
            selected: 0,
            scroll: 0.0,
            query_scroll: 0.0,
            user_moved: false,
            body,
        };
        if same {
            // Same-id replace = the step refreshing itself: keep the user's spot.
            let old = self.nav.top();
            level.query = old.query.clone();
            level.selected = old.selected;
            level.scroll = old.scroll;
            level.user_moved = true;
            // Keep the old rows visible while the new loader runs.
            if let (Body::List { items, .. }, Body::List { items: old_items, .. }) = (&mut level.body, &old.body) {
                *items = old_items.clone();
            }
        }
        if replace {
            if let Some(old) = self.nav.replace(level) {
                self.exit_level(old);
            }
        } else {
            self.nav.push(level);
        }
        self.after_level_change();
        self.load_top();
    }

    pub fn pop(&mut self) {
        if let Some(old) = self.nav.pop() {
            self.exit_level(old);
            // Re-query whatever is revealed so labels, badges and sublabels
            // changed by the popped step (settings, notes, …) are never stale:
            // providers at the root, the loader of a list / slider-list step.
            if self.nav.depth() == 0 {
                self.refresh_root();
            } else if matches!(self.nav.top().body, Body::List { .. } | Body::SliderList { .. }) {
                self.load_top();
            }
            self.after_level_change();
        }
    }

    fn after_level_change(&mut self) {
        self.confirm = None;
        self.detail_scroll = 0.0;
        self.caret_epoch = Instant::now();
        if self.drag != Drag::None {
            self.drag = Drag::None;
            window::queue(Effect::ReleaseCapture);
        }
        self.refilter(true);
        self.dirty = true;
    }

    /// Start whatever loading the top level needs.
    fn load_top(&mut self) {
        let shared = self.shared.clone();
        let ctx = self.ctx.clone();
        let top = self.nav.top_mut();
        let level = top.id;
        let Some(step) = &top.step else { return };
        match (&step.kind, &mut top.body) {
            (StepKind::List { load, .. }, Body::List { loading, seq, .. }) => {
                *seq += 1;
                *loading = true;
                let (load, seq) = (load.clone(), *seq);
                let fallback = Msg::StepLoaded {
                    level,
                    seq,
                    result: Err("the loader crashed".into()),
                };
                spawn(&shared, Some(fallback), move || {
                    Some(Msg::StepLoaded {
                        level,
                        seq,
                        result: load(&ctx),
                    })
                });
            }
            (StepKind::Slider { load, min, .. }, Body::Slider { .. }) => {
                let (load, min) = (load.clone(), *min);
                let fallback = Msg::SliderLoaded { level, value: min };
                spawn(&shared, Some(fallback), move || {
                    Some(Msg::SliderLoaded {
                        level,
                        value: load(&ctx),
                    })
                });
            }
            (StepKind::SliderList { load, .. }, Body::SliderList { loading, seq, .. }) => {
                *seq += 1;
                *loading = true;
                let (load, seq) = (load.clone(), *seq);
                let fallback = Msg::SliderRowsLoaded {
                    level,
                    seq,
                    result: Err("the loader crashed".into()),
                };
                spawn(&shared, Some(fallback), move || {
                    Some(Msg::SliderRowsLoaded {
                        level,
                        seq,
                        result: load(&ctx),
                    })
                });
            }
            _ => {}
        }
        self.dirty = true;
    }

    /// `UiHandle::reload` / `StepResult::Reload`.
    pub fn reload_current(&mut self) {
        if self.nav.depth() == 0 {
            self.refresh_root();
            if !self.nav.root().query.is_empty() {
                self.schedule_search();
            }
        } else {
            self.load_top();
        }
    }

    // ── Actions ────────────────────────────────────────────────────────────

    /// Enter / click on a row.
    pub fn activate_row(&mut self, index: usize) {
        if self.busy.is_some() {
            return;
        }
        let Some(row) = self.rows.get(index) else { return };
        let item = row.item.clone();
        if item.action.is_none() {
            return;
        }
        if item.confirm.is_some() {
            self.confirm = Some(ConfirmState {
                item,
                focus_confirm: true,
            });
            self.dirty = true;
            return;
        }
        self.run_item_action(item);
    }

    pub fn resolve_confirm(&mut self, ok: bool) {
        if let Some(c) = self.confirm.take() {
            if ok {
                self.run_item_action(c.item);
            }
        }
        self.dirty = true;
    }

    pub fn run_item_action(&mut self, item: Arc<Item>) {
        let Some(action) = item.action.clone() else { return };
        self.frecency.record(&item.id, frecency::now_ms());
        self.frecency.save_async();
        let ctx = self.ctx.clone();
        self.run_busy(move || action(&ctx));
    }

    /// Run a step-producing callback on a worker, marking the palette busy.
    pub fn run_busy(&mut self, f: impl FnOnce() -> StepResult + Send + 'static) {
        if self.busy.is_some() {
            return;
        }
        let token = self.new_id();
        self.busy = Some(token);
        self.busy_since = Instant::now();
        let fallback = Msg::ActionDone {
            level: token,
            result: StepResult::Stay,
        };
        spawn(&self.shared, Some(fallback), move || {
            Some(Msg::ActionDone {
                level: token,
                result: f(),
            })
        });
        self.update_anim_timer();
        self.dirty = true;
    }

    pub fn apply_result(&mut self, result: StepResult) {
        match result {
            StepResult::Close => self.hide(),
            StepResult::Stay => {}
            StepResult::Push(step) => self.push_step(step, false),
            StepResult::Replace(step) => self.push_step(step, true),
            StepResult::Pop => self.pop(),
            StepResult::Reload => {
                self.reload_current();
                self.refresh_visible_live();
            }
        }
    }

    /// Re-fetch the live output of every on-screen row now (after `StepResult::Reload`,
    /// e.g. an inline script's "Enter forces refresh").
    fn refresh_visible_live(&mut self) {
        let (first, last) = self.visible_row_range();
        let keys: Vec<String> = self.rows[first..last]
            .iter()
            .filter_map(|r| r.item.live.as_ref().map(|l| l.key.clone()))
            .collect();
        for key in keys {
            let st = self.live_state.entry(key).or_default();
            st.next_due = None;
            if st.in_flight {
                st.force_again = true;
            }
        }
        self.poll(false);
    }

    /// Selection moved by the user (keyboard/hover): fire `on_highlight`.
    pub fn selection_changed(&mut self) {
        self.nav.top_mut().user_moved = true;
        self.detail_scroll = 0.0;
        self.dirty = true;
        let Some(row) = self.rows.get(self.nav.top().selected) else {
            return;
        };
        if row.item.on_highlight.is_none() {
            return;
        }
        let item = row.item.clone();
        if self.highlight_in_flight {
            self.highlight_pending = Some(item);
        } else {
            self.run_highlight(item);
        }
    }

    fn run_highlight(&mut self, item: Arc<Item>) {
        let Some(cb) = item.on_highlight.clone() else { return };
        self.highlight_in_flight = true;
        let ctx = self.ctx.clone();
        spawn(&self.shared, Some(Msg::HighlightDone), move || {
            cb(&ctx);
            Some(Msg::HighlightDone)
        });
    }

    // ── Input / form / hotkey commits ──────────────────────────────────────

    pub fn commit_input(&mut self) {
        let top = self.nav.top();
        let Some(StepKind::Input { on_commit, .. }) = top.step.as_ref().map(|s| &s.kind) else {
            return;
        };
        let (cb, text, ctx) = (on_commit.clone(), top.query.text().to_string(), self.ctx.clone());
        self.run_busy(move || cb(&ctx, &text));
    }

    pub fn submit_form(&mut self) {
        let top = self.nav.top_mut();
        let Some(StepKind::Form { fields, on_submit, .. }) = top.step.as_ref().map(|s| &s.kind) else {
            return;
        };
        let Body::Form {
            fields: states, focus, ..
        } = &mut top.body
        else {
            return;
        };
        let mut values = FormValues::new();
        let mut first_invalid = None;
        for (i, (f, st)) in fields.iter().zip(states.iter_mut()).enumerate() {
            let v = field_value(f, st);
            let missing = f.required
                && match f.kind {
                    FieldKind::Checkbox => v != "true",
                    _ => v.trim().is_empty(),
                };
            st.error = missing.then(|| "Required".to_string());
            if missing && first_invalid.is_none() {
                first_invalid = Some(i);
            }
            values.insert(f.id.clone(), v);
        }
        if let Some(i) = first_invalid {
            *focus = i;
            self.caret_epoch = Instant::now();
            self.dirty = true;
            return;
        }
        let (cb, ctx) = (on_submit.clone(), self.ctx.clone());
        self.run_busy(move || cb(&ctx, &values));
    }

    pub fn commit_hotkey(&mut self, combo: String) {
        let top = self.nav.top_mut();
        let Some(StepKind::HotkeyCapture { on_capture, .. }) = top.step.as_ref().map(|s| &s.kind) else {
            return;
        };
        let cb = on_capture.clone();
        if let Body::Hotkey { pressed, held } = &mut top.body {
            *pressed = Some(combo.clone());
            held.clear();
        }
        let ctx = self.ctx.clone();
        self.run_busy(move || cb(&ctx, &combo));
    }

    // ── Slider ─────────────────────────────────────────────────────────────

    pub fn slider_set(&mut self, v: f64) {
        let top = self.nav.top_mut();
        let Some(StepKind::Slider { min, max, step, .. }) = top.step.as_ref().map(|s| &s.kind) else {
            return;
        };
        let (min, max, step) = (*min, *max, *step);
        let Body::Slider { value, loaded, .. } = &mut top.body else {
            return;
        };
        let mut nv = v.clamp(min, max);
        if step > 0.0 {
            nv = (min + ((nv - min) / step).round() * step).clamp(min, max);
        }
        *loaded = true;
        if (nv - *value).abs() < f64::EPSILON {
            return;
        }
        *value = nv;
        self.dirty = true;
        self.slider_schedule();
    }

    /// Throttled, serialised `on_change`: at most one call in flight, ≥30ms
    /// apart, and the final value is always delivered.
    pub fn slider_schedule(&mut self) {
        let hwnd = self.hwnd;
        let shared = self.shared.clone();
        let ctx = self.ctx.clone();
        let top = self.nav.top_mut();
        let level = top.id;
        let Some(StepKind::Slider { on_change, .. }) = top.step.as_ref().map(|s| &s.kind) else {
            return;
        };
        let on_change = on_change.clone();
        let Body::Slider {
            value,
            in_flight,
            sent,
            last_send,
            ..
        } = &mut top.body
        else {
            return;
        };
        if *in_flight || *sent == Some(*value) {
            return;
        }
        let now = Instant::now();
        if let Some(last) = *last_send {
            let since = now.duration_since(last);
            if since < SLIDER_THROTTLE {
                let wait = (SLIDER_THROTTLE - since).as_millis().max(1) as u32;
                unsafe { SetTimer(hwnd, TIMER_SLIDER, wait, None) };
                return;
            }
        }
        *in_flight = true;
        *sent = Some(*value);
        *last_send = Some(now);
        let v = *value;
        spawn(&shared, Some(Msg::SliderSent { level }), move || {
            on_change(&ctx, v);
            Some(Msg::SliderSent { level })
        });
    }

    // ── Slider list (mixer) ────────────────────────────────────────────────

    pub fn mixer_set(&mut self, index: usize, v: f64) {
        let shared = self.shared.clone();
        let ctx = self.ctx.clone();
        let top = self.nav.top_mut();
        let level = top.id;
        let Some(StepKind::SliderList { on_value, .. }) = top.step.as_ref().map(|s| &s.kind) else {
            return;
        };
        let on_value = on_value.clone();
        let Body::SliderList { rows, writes, .. } = &mut top.body else {
            return;
        };
        let Some(row) = rows.get_mut(index) else { return };
        let v = v.clamp(0.0, 1.0);
        if (row.value - v).abs() < 1e-9 {
            return;
        }
        row.value = v;
        let id = row.id.clone();
        let w = writes.entry(id.clone()).or_insert(RowWrite {
            in_flight: false,
            desired: None,
            mute_hold: None,
        });
        if w.in_flight {
            w.desired = Some(v);
        } else {
            w.in_flight = true;
            let fallback = Msg::SliderRowSent { level, row: id.clone() };
            spawn(&shared, Some(fallback), move || {
                on_value(&ctx, &id, v);
                Some(Msg::SliderRowSent { level, row: id })
            });
        }
        self.dirty = true;
    }

    fn mixer_row_sent(&mut self, level: u64, row_id: String) {
        let next = {
            let Some(l) = self.level_mut(level) else { return };
            let Body::SliderList { writes, rows, .. } = &mut l.body else {
                return;
            };
            let Some(w) = writes.get_mut(&row_id) else { return };
            w.in_flight = false;
            match w.desired.take() {
                Some(v) => rows.iter().position(|r| r.id == row_id).map(|i| (i, v)),
                None => None,
            }
        };
        if let Some((i, v)) = next {
            if self.nav.top().id == level {
                // Force a resend by nudging the stored value first.
                if let Body::SliderList { rows, .. } = &mut self.nav.top_mut().body {
                    rows[i].value = f64::NAN;
                }
                self.mixer_set(i, v);
            }
        }
    }

    pub fn mixer_toggle_mute(&mut self, index: usize) {
        let ctx = self.ctx.clone();
        let shared = self.shared.clone();
        let top = self.nav.top_mut();
        let Some(StepKind::SliderList { on_toggle_mute, .. }) = top.step.as_ref().map(|s| &s.kind) else {
            return;
        };
        let cb = on_toggle_mute.clone();
        let Body::SliderList { rows, writes, .. } = &mut top.body else {
            return;
        };
        let Some(row) = rows.get_mut(index) else { return };
        row.muted = !row.muted;
        let id = row.id.clone();
        writes
            .entry(id.clone())
            .or_insert(RowWrite {
                in_flight: false,
                desired: None,
                mute_hold: None,
            })
            .mute_hold = Some(Instant::now() + Duration::from_millis(1500));
        spawn(&shared, None, move || {
            cb(&ctx, &id);
            None
        });
        self.dirty = true;
    }

    /// Ctrl+G: flip Game Mode (the app re-registers the toggle hotkey on the
    /// config change) and refresh the current view so its state is current.
    pub fn toggle_game_mode(&mut self) {
        let mut on = false;
        self.config.update(|c| {
            c.game_mode = !c.game_mode;
            on = c.game_mode;
        });
        let cfg = self.config.get();
        let msg = if on {
            format!(
                "Game Mode on \u{2014} toggle hotkey is {}",
                or_none(&cfg.global_hotkey_game)
            )
        } else {
            format!(
                "Game Mode off \u{2014} toggle hotkey is {}",
                or_none(&cfg.global_hotkey)
            )
        };
        self.toast(msg, ToastKind::Success);
        self.reload_current();
    }

    // ── Toasts / HUD ───────────────────────────────────────────────────────

    pub fn toast(&mut self, message: String, kind: ToastKind) {
        let ttl = if kind == ToastKind::Error {
            TOAST_ERROR_TTL
        } else {
            TOAST_TTL
        };
        if self.visible {
            self.toasts.push(Toast {
                message,
                kind,
                born: Instant::now(),
                ttl,
            });
            if self.toasts.len() > 3 {
                self.toasts.remove(0);
            }
            self.update_anim_timer();
            self.dirty = true;
        } else {
            self.show_hud(message, kind);
        }
    }

    // ── Deep links ─────────────────────────────────────────────────────────

    pub fn navigate_to(&mut self, id: String) {
        if self.visible {
            self.reset_to_root();
            self.focus();
        } else {
            self.show();
        }
        self.pending_nav = Some(id);
        self.try_resolve_nav();
    }

    fn try_resolve_nav(&mut self) {
        let Some(id) = self.pending_nav.clone() else { return };
        if self.nav.depth() != 0 {
            self.pending_nav = None;
            return;
        }
        let Some(item) = self.root_items.iter().find(|i| i.id == id).cloned() else {
            if self.root_pending == 0 {
                self.pending_nav = None;
                self.toast(format!("Command not found: {id}"), ToastKind::Error);
            }
            return;
        };
        self.pending_nav = None;
        if item.is_folder && item.action.is_some() {
            // Folder / step-opening item: open it (never a leaf action).
            if item.confirm.is_some() {
                self.confirm = Some(ConfirmState {
                    item,
                    focus_confirm: true,
                });
            } else {
                self.run_item_action(item);
            }
        } else {
            if item.search_only {
                self.nav.root_mut().query.set_text(item.label.clone());
                self.query_changed();
            }
            if let Some(i) = self.rows.iter().position(|r| r.item.id == id) {
                self.nav.root_mut().selected = i;
                self.nav.root_mut().user_moved = true;
                self.reveal_selection();
            }
        }
        self.dirty = true;
    }

    // ── Rendering entry ────────────────────────────────────────────────────

    /// Physical window size for the current content.
    pub fn physical_size(&self) -> (i32, i32) {
        let lay = self.layout();
        let s = self.scale();
        ((style::WIDTH * s).round() as i32, (lay.height * s).ceil() as i32)
    }

    pub fn render_if_dirty(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        if !self.visible {
            // Still keep the HUD alive.
            return;
        }
        if let Err(e) = self.render() {
            if gfx::is_device_lost(&e) || self.device.as_ref().is_some_and(Device::is_lost) {
                self.drop_device();
                self.dirty = true;
                let _ = self.render();
            } else {
                eprintln!("commandeer-ui: render failed: {e}");
            }
        }
    }

    pub fn drop_device(&mut self) {
        self.device = None;
        self.surface = None;
        self.bitmaps.clear();
        if let Some(h) = &mut self.hud {
            h.surface = None;
        }
    }

    pub fn ensure_device(&mut self) -> windows::core::Result<()> {
        if self.device.is_none() {
            self.device = Some(Device::new(&self.fx)?);
            self.device_gen += 1;
            self.bitmaps.clear();
        }
        Ok(())
    }

    fn render(&mut self) -> windows::core::Result<()> {
        self.ensure_device()?;
        let (w, h) = self.physical_size();
        let (x, y, ow, oh) = self.win_rect;
        if (w, h) != (ow, oh) {
            self.win_rect = (x, y, w, h);
            window::queue(Effect::Resize {
                hwnd: self.hwnd,
                x,
                y,
                w,
                h,
            });
        }
        let gen = self.device_gen;
        if self.surface.as_ref().is_none_or(|(g, _)| *g != gen) {
            let dev = self.device.as_ref().unwrap();
            self.surface = Some((gen, WindowSurface::new(dev, self.hwnd, w as u32, h as u32)?));
        }
        let scale = self.scale();
        self.prepare_bitmaps();
        let (_, mut surface) = self.surface.take().unwrap();
        let mut out = None;
        let result = (|| {
            let dev = self.device.as_ref().unwrap();
            surface.begin(dev, w as u32, h as u32, scale)?;
            out = Some(self.paint(&dev.dc, &dev.brush, None));
            surface.end(dev)
        })();
        self.surface = Some((gen, surface));
        if let Some(out) = out {
            self.absorb(out);
        }
        self.update_anim_timer();
        result
    }

    /// Render the current palette into a PNG (screenshot tooling). The image
    /// has a margin of `backdrop` around the palette, clipped to rounded corners
    /// like the DWM window; `backdrop = None` keeps transparency.
    pub fn render_png(
        &mut self,
        path: &std::path::Path,
        backdrop: Option<commandeer_core::Color>,
    ) -> Result<(), String> {
        self.ensure_device().map_err(|e| e.to_string())?;
        self.prepare_bitmaps();
        let scale = self.scale();
        let lay = self.layout();
        let margin = 24.0;
        let (lw, lh) = (style::WIDTH + margin * 2.0, lay.height + margin * 2.0);
        let (pw, ph) = ((lw * scale).ceil() as u32, (lh * scale).ceil() as u32);
        let dev = self.device.as_ref().unwrap();
        let mut out = None;
        let pixels = gfx::render_offscreen(dev, pw, ph, scale, |dc| {
            out = Some(self.paint(dc, &dev.brush, Some((margin, backdrop))));
        })
        .map_err(|e| e.to_string())?;
        if let Some(out) = out {
            self.absorb(out);
        }
        gfx::save_png(&self.fx, path, pw, ph, &pixels).map_err(|e| e.to_string())
    }

    /// Turn loaded icon pixels into D2D bitmaps (needs the device).
    fn prepare_bitmaps(&mut self) {
        if self.bitmap_gen != self.device_gen {
            self.bitmaps.clear();
            self.bitmap_gen = self.device_gen;
        }
        let Some(dev) = &self.device else { return };
        for (key, px) in &self.pixels {
            if let Some(px) = px {
                if !self.bitmaps.contains_key(key) {
                    if let Ok(b) = gfx::bitmap_from_pixels(dev, px.w, px.h, &px.data) {
                        self.bitmaps.insert(key.clone(), b);
                    }
                }
            }
        }
    }

    /// Bitmap for a file icon at `px` pixels, if loaded. Missing ones are
    /// requested after painting (see [`absorb`](Self::absorb)).
    pub fn file_bitmap(&self, path: &std::path::Path, px: u32, out: &mut PaintOut) -> Option<ID2D1Bitmap1> {
        let key = (path.to_path_buf(), px);
        if let Some(b) = self.bitmaps.get(&key) {
            return Some(b.clone());
        }
        if !self.pixels.contains_key(&key) && !self.icon_pending.contains(&key) {
            out.icons.push(key);
        }
        None
    }

    /// Apply the side outputs of a paint pass (hit regions, icon requests).
    fn absorb(&mut self, out: PaintOut) {
        self.hits = out.hits;
        self.text_boxes = out.text_boxes;
        self.caret_rect = out.caret;
        for key in out.icons {
            if self.icon_pending.insert(key.clone()) {
                self.loader.request(key.0, key.1);
            }
        }
    }

    /// Stop timers before the window is destroyed.
    pub fn shutdown(&mut self) {
        self.visible = false;
        self.stop_timers();
        self.hide_hud();
    }

    /// Wait (pumping messages) until background loads settle — screenshot tooling.
    pub fn is_settled(&self) -> bool {
        self.busy.is_none()
            && self.icon_pending.is_empty()
            && self.root_pending == 0
            && self.search_pending == 0
            && !self.is_loading()
            && self.panel_states.iter().all(|p| !p.in_flight)
    }
}

/// Side outputs of a paint pass.
#[derive(Default)]
pub struct PaintOut {
    pub hits: Vec<(gfx::Rect, Hit)>,
    pub icons: Vec<(PathBuf, u32)>,
    pub text_boxes: Vec<crate::paint::TextBox>,
    /// Focused caret (x, y, height) in DIPs, for IME placement.
    pub caret: Option<(f32, f32, f32)>,
}

/// `RootCommands.items` is always a vector; `wrap_items` / `items_opt` mark the
/// panic fallback (empty) so a crashed provider keeps its cached slot. A
/// provider legitimately returning nothing is encoded as a single sentinel-free
/// empty list *plus* a marker item.
const EMPTY_MARKER: &str = "\u{0}commandeer-empty";

fn or_none(hotkey: &str) -> &str {
    if hotkey.is_empty() {
        "not set"
    } else {
        hotkey
    }
}

fn wrap_items(items: Vec<Item>) -> Vec<Item> {
    if items.is_empty() {
        vec![Item::new(EMPTY_MARKER, "")]
    } else {
        items
    }
}

fn items_opt(items: Vec<Item>) -> Option<Vec<Item>> {
    if items.is_empty() {
        None
    } else if items.len() == 1 && items[0].id == EMPTY_MARKER {
        Some(Vec::new())
    } else {
        Some(items)
    }
}

fn field_state(f: &commandeer_core::FormField) -> FieldState {
    let (checked, choice) = match &f.kind {
        FieldKind::Checkbox => (f.default == "true", 0),
        FieldKind::Dropdown(opts) => (false, opts.iter().position(|(_, v)| *v == f.default).unwrap_or(0)),
        _ => (false, 0),
    };
    FieldState {
        text: match f.kind {
            FieldKind::Text | FieldKind::Password | FieldKind::TextArea => TextBuf::new(f.default.clone()),
            _ => TextBuf::default(),
        },
        checked,
        choice,
        error: None,
    }
}

pub fn field_value(f: &commandeer_core::FormField, st: &FieldState) -> String {
    match &f.kind {
        FieldKind::Checkbox => st.checked.to_string(),
        FieldKind::Dropdown(opts) => opts.get(st.choice).map(|(_, v)| v.clone()).unwrap_or_default(),
        _ => st.text.text().to_string(),
    }
}

/// Footer label for Enter on an item.
pub fn action_label(item: &Item) -> Option<String> {
    item.action.as_ref()?;
    Some(
        item.action_label
            .clone()
            .unwrap_or_else(|| if item.is_folder { "Open".into() } else { "Run".into() }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_items_marker_roundtrip() {
        assert!(items_opt(Vec::new()).is_none());
        let wrapped = wrap_items(Vec::new());
        assert_eq!(items_opt(wrapped).map(|v| v.len()), Some(0));
        let wrapped = wrap_items(vec![Item::new("a", "A")]);
        assert_eq!(items_opt(wrapped).map(|v| v.len()), Some(1));
    }

    #[test]
    fn default_action_labels() {
        assert_eq!(action_label(&Item::new("a", "A")), None);
        assert_eq!(
            action_label(&Item::new("a", "A").action(|_| StepResult::Close)).as_deref(),
            Some("Run")
        );
        assert_eq!(
            action_label(&Item::new("a", "A").folder().action(|_| StepResult::Close)).as_deref(),
            Some("Open")
        );
        assert_eq!(
            action_label(&Item::new("a", "A").action_label("Kill").action(|_| StepResult::Close)).as_deref(),
            Some("Kill")
        );
    }
}

/// The unfiltered root list (the "front page") shows only the user's own
/// commands: built-ins that belong to a section (System, Tools, Notes, …) and
/// search-only items appear only once you type, as in v1.
fn shown_on_front_page(item: &Item) -> bool {
    !item.search_only && item.section.is_none()
}

#[cfg(test)]
mod front_page_tests {
    use super::*;

    #[test]
    fn only_unsectioned_visible_items_are_on_the_front_page() {
        assert!(shown_on_front_page(&Item::new("script:FiveM.lnk", "FiveM")));
        assert!(!shown_on_front_page(
            &Item::new("volume:mixer", "Volume Mixer").section("System")
        ));
        assert!(!shown_on_front_page(
            &Item::new("builtin:settings", "Settings").search_only()
        ));
    }
}
