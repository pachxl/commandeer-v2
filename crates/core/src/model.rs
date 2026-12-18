//! Data model rendered by the palette.
//!
//! A root palette is the concatenation of every [`Provider`]'s items. Selecting
//! an [`Item`] runs its [`Item::action`] on a worker thread, which returns a
//! [`StepResult`] telling the UI what to do next (close, stay, push a
//! [`Step`], …).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::ctx::Ctx;
use crate::theme::Color;

/// Root id of the Settings command (opened by `Ctrl+,` in the palette and the tray menu).
pub const SETTINGS_COMMAND_ID: &str = "builtin:settings";

/// Runs when an item is activated (Enter / click). Worker thread.
pub type ActionFn = Arc<dyn Fn(&Ctx) -> StepResult + Send + Sync>;
/// Loads the rows of a list step. Worker thread. `Err` is shown in place of the list.
pub type LoadFn = Arc<dyn Fn(&Ctx) -> Result<Vec<Item>, String> + Send + Sync>;
/// Fire-and-forget callback. Worker thread.
pub type CallbackFn = Arc<dyn Fn(&Ctx) + Send + Sync>;

/// What the UI should do after an action ran.
#[derive(Clone)]
pub enum StepResult {
    /// Hide the palette and reset it to the root.
    Close,
    /// Keep the palette open exactly as it is.
    Stay,
    /// Push a new step on top of the current one.
    Push(Step),
    /// Replace the current step (the root cannot be replaced; acts like Push there).
    Replace(Step),
    /// Pop the current step (go back one level).
    Pop,
    /// Re-run the current step's loader (or re-query providers at the root)
    /// and stay, keeping the selection index where possible.
    Reload,
}

/// Icon shown for a row, panel or step.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Icon {
    #[default]
    None,
    /// A built-in icon by name. The UI maps names to glyphs; unknown names
    /// fall back to a generic glyph. Names in use: see [`ICON_NAMES`].
    Named(String),
    /// The Windows shell icon of a file (script, shortcut, executable).
    File(PathBuf),
    /// A filled colour swatch.
    Swatch(Color),
}

impl Icon {
    pub fn named(name: &str) -> Self {
        Icon::Named(name.to_string())
    }
}

/// Built-in icon names the UI must support. Feature crates should only use these.
pub const ICON_NAMES: &[&str] = &[
    "app",
    "arrow-left",
    "bolt",
    "brush",
    "camera",
    "chart",
    "check",
    "chevron-right",
    "clock",
    "code",
    "copy",
    "cpu",
    "eye",
    "file",
    "folder",
    "gamepad",
    "gear",
    "globe",
    "keyboard",
    "kill",
    "link",
    "list",
    "lock",
    "memory",
    "moon",
    "mute",
    "note",
    "palette",
    "plus",
    "power",
    "refresh",
    "scale",
    "screenshot",
    "script",
    "sparkle",
    "speaker",
    "sun",
    "terminal",
    "trash",
    "update",
    "volume",
    "warning",
    "window",
    "x",
];

/// A right-aligned badge on a row.
#[derive(Clone, Debug, Default)]
pub struct Accessory {
    pub text: Option<String>,
    pub icon: Option<Icon>,
    /// Tint for the text/icon; theme accent if `None`.
    pub color: Option<Color>,
}

impl Accessory {
    pub fn text(t: impl Into<String>) -> Self {
        Accessory {
            text: Some(t.into()),
            ..Default::default()
        }
    }
}

/// Live, periodically refreshed sublabel (inline scripts).
#[derive(Clone)]
pub struct LiveOutput {
    /// Stable key, used by the UI to cache the last value across palette openings.
    pub key: String,
    pub interval: Duration,
    /// Produces the new sublabel text. Worker thread.
    pub fetch: Arc<dyn Fn(&Ctx) -> Result<String, String> + Send + Sync>,
}

/// Confirmation shown before an item's action runs.
#[derive(Clone, Debug)]
pub struct Confirm {
    pub title: String,
    pub message: String,
    /// Label of the confirm button, e.g. "Kill".
    pub confirm_label: String,
    /// Render the confirm button in a warning/danger colour.
    pub destructive: bool,
}

/// One row in a list or grid (root commands included).
#[derive(Clone, Default)]
pub struct Item {
    /// Stable id. Root ids are namespaced: `system:volume`, `script:<path>`, …
    /// Used for frecency, deep links (`commandeer://command/<id>`) and selection restore.
    pub id: String,
    pub label: String,
    pub sublabel: Option<String>,
    pub icon: Icon,
    /// Extra fuzzy-search terms.
    pub keywords: Vec<String>,
    /// Section/folder name shown as the sublabel prefix in search results.
    /// Sectioned items are kept off the unfiltered root list (the front page,
    /// which shows only the user's scripts); they appear once you type.
    pub section: Option<String>,
    /// Hidden from the unfiltered root list; only found by typing.
    pub search_only: bool,
    /// Renders with a folder chevron (selecting it pushes a step).
    pub is_folder: bool,
    pub accessories: Vec<Accessory>,
    /// Key/value rows in the detail pane.
    pub metadata: Vec<(String, String)>,
    /// Free text in the detail pane, lightweight markdown: `#` headings, `-`/`1.`
    /// bullets, `> quotes`, `---` rules, `` `code` ``, `**bold**`, `*italic*` and
    /// fenced code blocks (a closing fence must be at least as long as the
    /// opening one, so output containing ```` ``` ```` can be wrapped in ```` ```` ````).
    pub detail: Option<String>,
    /// Footer label for Enter, e.g. "Run Script". Defaults to "Open"/"Run".
    pub action_label: Option<String>,
    pub live: Option<LiveOutput>,
    pub confirm: Option<Confirm>,
    /// Called while this row is highlighted (arrow keys / hover), e.g. live theme preview.
    pub on_highlight: Option<CallbackFn>,
    pub action: Option<ActionFn>,
}

impl Item {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Item {
            id: id.into(),
            label: label.into(),
            ..Default::default()
        }
    }
    pub fn sublabel(mut self, s: impl Into<String>) -> Self {
        self.sublabel = Some(s.into());
        self
    }
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = icon;
        self
    }
    pub fn named_icon(self, name: &str) -> Self {
        self.icon(Icon::named(name))
    }
    pub fn keywords<I: IntoIterator<Item = S>, S: Into<String>>(mut self, k: I) -> Self {
        self.keywords = k.into_iter().map(Into::into).collect();
        self
    }
    pub fn section(mut self, s: impl Into<String>) -> Self {
        self.section = Some(s.into());
        self
    }
    pub fn search_only(mut self) -> Self {
        self.search_only = true;
        self
    }
    pub fn folder(mut self) -> Self {
        self.is_folder = true;
        self
    }
    pub fn action_label(mut self, s: impl Into<String>) -> Self {
        self.action_label = Some(s.into());
        self
    }
    pub fn confirm(mut self, c: Confirm) -> Self {
        self.confirm = Some(c);
        self
    }
    pub fn accessory(mut self, a: Accessory) -> Self {
        self.accessories.push(a);
        self
    }
    pub fn action(mut self, f: impl Fn(&Ctx) -> StepResult + Send + Sync + 'static) -> Self {
        self.action = Some(Arc::new(f));
        self
    }
    /// Convenience: selecting the item pushes the step built by `f`.
    pub fn opens(self, f: impl Fn(&Ctx) -> Step + Send + Sync + 'static) -> Self {
        self.folder().action(move |ctx| StepResult::Push(f(ctx)))
    }
}

/// A screen pushed on top of the root palette.
#[derive(Clone)]
pub struct Step {
    pub id: String,
    /// Breadcrumb title.
    pub title: String,
    /// Search box placeholder.
    pub placeholder: String,
    pub icon: Icon,
    pub kind: StepKind,
    /// Called when the step leaves the stack (pop, replace, palette reset),
    /// e.g. to undo an uncommitted live preview.
    pub on_exit: Option<CallbackFn>,
}

impl Step {
    pub fn new(id: impl Into<String>, title: impl Into<String>, kind: StepKind) -> Self {
        let title = title.into();
        Step {
            id: id.into(),
            placeholder: String::new(),
            title,
            icon: Icon::None,
            kind,
            on_exit: None,
        }
    }
    pub fn placeholder(mut self, p: impl Into<String>) -> Self {
        self.placeholder = p.into();
        self
    }
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = icon;
        self
    }
    pub fn on_exit(mut self, f: impl Fn(&Ctx) + Send + Sync + 'static) -> Self {
        self.on_exit = Some(Arc::new(f));
        self
    }
    /// Shorthand for a list step.
    pub fn list(id: impl Into<String>, title: impl Into<String>, load: LoadFn) -> Self {
        Step::new(
            id,
            title,
            StepKind::List {
                load,
                grid_columns: None,
                refresh: None,
            },
        )
    }
}

/// Live preview shown at the right of the search box in an input step.
#[derive(Clone, Debug)]
pub struct Preview {
    pub label: String,
    pub sublabel: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    Text,
    Password,
    TextArea,
    /// (label, value) options.
    Dropdown(Vec<(String, String)>),
    Checkbox,
}

#[derive(Clone, Debug)]
pub struct FormField {
    pub id: String,
    pub label: String,
    pub kind: FieldKind,
    pub placeholder: String,
    pub description: Option<String>,
    /// Initial value. Checkbox: "true"/"false". Dropdown: an option value.
    pub default: String,
    pub required: bool,
}

/// Submitted form values keyed by field id. Checkboxes are "true"/"false".
pub type FormValues = BTreeMap<String, String>;

/// One row of a slider list (volume mixer).
#[derive(Clone, Debug)]
pub struct SliderRow {
    pub id: String,
    pub label: String,
    pub sublabel: Option<String>,
    pub icon: Icon,
    /// 0.0..=1.0
    pub value: f64,
    pub muted: bool,
}

#[derive(Clone)]
pub enum StepKind {
    /// Filterable list (or grid) of items.
    List {
        load: LoadFn,
        /// `Some(n)` renders a grid with `n` columns.
        grid_columns: Option<u32>,
        /// Re-run `load` periodically while the step is visible.
        refresh: Option<Duration>,
    },
    /// Free text entry; Enter commits the query text.
    Input {
        initial: String,
        /// Live preview of the current text, computed on the UI thread — must be cheap.
        preview: Option<Arc<dyn Fn(&str) -> Option<Preview> + Send + Sync>>,
        on_commit: Arc<dyn Fn(&Ctx, &str) -> StepResult + Send + Sync>,
    },
    /// Horizontal slider; Left/Right adjust, Shift = 10 steps, Enter/Escape leave.
    Slider {
        min: f64,
        max: f64,
        step: f64,
        /// Formats the value for display, e.g. `|v| format!("{v:.0}%")`.
        format: Arc<dyn Fn(f64) -> String + Send + Sync>,
        /// Starting value. Worker thread.
        load: Arc<dyn Fn(&Ctx) -> f64 + Send + Sync>,
        /// Called (throttled by the UI) as the value changes. Worker thread.
        on_change: Arc<dyn Fn(&Ctx, f64) + Send + Sync>,
    },
    /// Multi-field form submitted at once (Ctrl+Enter or the submit button).
    Form {
        fields: Vec<FormField>,
        submit_label: String,
        on_submit: Arc<dyn Fn(&Ctx, &FormValues) -> StepResult + Send + Sync>,
    },
    /// Press a key combination; the UI formats it like `Ctrl+Shift+Space` / `Alt+Space` / `Insert`.
    /// Escape cancels (pops), Backspace alone clears (calls `on_capture` with "").
    HotkeyCapture {
        current: String,
        on_capture: Arc<dyn Fn(&Ctx, &str) -> StepResult + Send + Sync>,
    },
    /// List of sliders with mute toggles (volume mixer). Up/Down select a row,
    /// Left/Right change volume (Shift = 10%), Space/Enter toggle mute.
    SliderList {
        load: Arc<dyn Fn(&Ctx) -> Result<Vec<SliderRow>, String> + Send + Sync>,
        /// Reload interval while visible (sessions come and go).
        refresh: Option<Duration>,
        on_value: Arc<dyn Fn(&Ctx, &str, f64) + Send + Sync>,
        on_toggle_mute: Arc<dyn Fn(&Ctx, &str) + Send + Sync>,
    },
}

/// A source of root-palette commands.
pub trait Provider: Send + Sync {
    /// Short stable id, e.g. "system", "scripts".
    fn id(&self) -> &str;
    /// Items shown at the root. Called on a worker thread every time the
    /// palette opens (cache internally if expensive).
    fn commands(&self, ctx: &Ctx) -> Vec<Item>;
    /// Extra items for a non-empty root query (e.g. `kill chrome`). Called on a
    /// worker thread, debounced by the UI; results are merged with the fuzzy
    /// matches of `commands`. Default: none.
    fn search(&self, _ctx: &Ctx, _query: &str) -> Vec<Item> {
        Vec::new()
    }
}

/// Severity of a [`PanelRow`]: the UI draws its bar (and value) in the theme
/// accent, a warning colour or a danger colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Normal,
    Warning,
    Danger,
}

impl Tone {
    /// v1's usage thresholds: Warning from 75 %, Danger from 90 %.
    pub fn for_usage(fraction: f32) -> Tone {
        if fraction >= 0.9 {
            Tone::Danger
        } else if fraction >= 0.75 {
            Tone::Warning
        } else {
            Tone::Normal
        }
    }
}

/// One line of a status panel.
#[derive(Clone, Debug, Default)]
pub struct PanelRow {
    pub label: String,
    pub value: String,
    /// 0.0..=1.0, drawn as a bar if present.
    pub fraction: Option<f32>,
    /// Small dim text, e.g. "resets in 2h 14m".
    pub hint: Option<String>,
    /// Bar/value colour (see [`Tone::for_usage`]).
    pub tone: Tone,
}

#[derive(Clone, Debug, Default)]
pub struct PanelData {
    pub title: String,
    pub icon: Icon,
    pub rows: Vec<PanelRow>,
    /// Shown instead of / under the rows when set.
    pub error: Option<String>,
}

/// A status panel shown below the palette list (system stats, AI usage, …).
pub trait Panel: Send + Sync {
    fn id(&self) -> &str;
    /// Whether the user has the panel switched on. Default: `config.panel_enabled(self.id())`.
    fn enabled(&self, cfg: &crate::Config) -> bool {
        cfg.panel_enabled(self.id())
    }
    /// How often the UI calls `refresh` while the palette is visible.
    fn interval(&self) -> Duration;
    /// Worker thread. Should return quickly-ish; the UI never calls it concurrently with itself.
    fn refresh(&self, ctx: &Ctx) -> PanelData;
}
