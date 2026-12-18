//! Turning scanned [`Entry`]s into palette [`Item`]s.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use commandeer_core::{
    shell, Accessory, Confirm, Ctx, FieldKind, FormField, FormValues, Icon, Item, LiveOutput, Step, StepKind,
    StepResult, ICON_NAMES,
};

use crate::exec::{self, Invocation, Kind, Output, INLINE_TIMEOUT, RUN_TIMEOUT};
use crate::meta::{ArgKind, Metadata, Mode};
use crate::scan::{Entry, Folder, Script};
use crate::text;

/// Inline output is cut to this many characters (v1).
pub const INLINE_MAX_CHARS: usize = 200;
/// Longest text put in a toast.
const TOAST_MAX_CHARS: usize = 300;
/// Full output shown in the detail pane is cut to its last this-many characters.
const DETAIL_MAX_CHARS: usize = 64 * 1024;

/// Item id of a script or folder: `script:<relative path>`.
pub fn item_id(rel: &str) -> String {
    format!("script:{rel}")
}

/// Root items: root scripts, folders, and every nested script as a
/// search-only item (sectioned by its folder path) so typing finds it.
pub fn root_items(entries: &[Entry], dark: bool) -> Vec<Item> {
    let mut items: Vec<Item> = entries.iter().map(|e| entry_item(e, dark)).collect();
    for e in entries {
        if let Entry::Folder(f) = e {
            nested_search_items(f, &f.name, dark, &mut items);
        }
    }
    items
}

fn nested_search_items(folder: &Folder, section: &str, dark: bool, out: &mut Vec<Item>) {
    for e in &folder.children {
        match e {
            Entry::Script(s) => {
                let mut item = script_item(s, dark);
                item.section = Some(section.to_string());
                item.search_only = true;
                out.push(item);
            }
            Entry::Folder(f) => nested_search_items(f, &format!("{section} / {}", f.name), dark, out),
        }
    }
}

fn entry_item(e: &Entry, dark: bool) -> Item {
    match e {
        Entry::Script(s) => script_item(s, dark),
        Entry::Folder(f) => folder_item(f, dark),
    }
}

fn folder_item(f: &Folder, dark: bool) -> Item {
    let children: Arc<Vec<Item>> = Arc::new(f.children.iter().map(|e| entry_item(e, dark)).collect());
    let icon = f.png.clone().map(Icon::File).unwrap_or_else(|| Icon::named("folder"));
    let (rel, name) = (f.rel.clone(), f.name.clone());
    let step_icon = icon.clone();
    Item::new(item_id(&f.rel), &f.name).icon(icon).opens(move |_| {
        let children = children.clone();
        Step::list(
            format!("script-folder:{rel}"),
            name.clone(),
            Arc::new(move |_: &Ctx| Ok(children.as_ref().clone())),
        )
        .placeholder(format!("Search {name}..."))
        .icon(step_icon.clone())
    })
}

/// How a script actually runs.
pub fn effective_mode(s: &Script) -> Mode {
    if s.kind == Kind::Shell {
        return Mode::Silent;
    }
    let meta = s.meta.as_ref();
    match meta.and_then(|m| m.mode) {
        // `refreshTime` is required for a live row; without it show the output once.
        Some(Mode::Inline) if meta.and_then(|m| m.refresh_seconds).is_none() => Mode::Compact,
        Some(m) => m,
        None => Mode::Silent,
    }
}

fn is_image_path(v: &str) -> bool {
    let lower = v.to_ascii_lowercase();
    [".png", ".ico", ".jpg", ".jpeg", ".bmp", ".gif"]
        .iter()
        .any(|e| lower.ends_with(e))
}

/// Directive icon (built-in name or image path) > sibling PNG > shell icon for
/// `.lnk`/`.exe` > generic script glyph.
pub fn script_icon(s: &Script, dark: bool) -> Icon {
    let meta = s.meta.as_ref();
    let directive = meta.and_then(|m| {
        if dark {
            m.icon_dark.as_ref().or(m.icon.as_ref())
        } else {
            m.icon.as_ref()
        }
    });
    if let Some(name) = directive {
        if ICON_NAMES.contains(&name.as_str()) {
            return Icon::named(name);
        }
        if is_image_path(name) {
            let p = expand_path(name, s.path.parent().unwrap_or(Path::new("")));
            if p.is_file() {
                return Icon::File(p);
            }
        }
    }
    if let Some(png) = &s.png {
        return Icon::File(png.clone());
    }
    if s.kind == Kind::Shell {
        return Icon::File(s.path.clone());
    }
    Icon::named("script")
}

/// Expand `~` and `%VAR%`; relative paths are resolved against `base`.
pub fn expand_path(v: &str, base: &Path) -> PathBuf {
    let mut s = v.trim().to_string();
    if s == "~" || s.starts_with("~/") || s.starts_with("~\\") {
        if let Some(home) = std::env::var_os("USERPROFILE") {
            s = format!("{}{}", home.to_string_lossy(), &s[1..]);
        }
    }
    // %VAR% expansion; unknown variables are left as written.
    let mut out = String::new();
    let mut rest = s.as_str();
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => match std::env::var(&after[..end]) {
                Ok(val) => {
                    out.push_str(&val);
                    rest = &after[end + 1..];
                }
                Err(_) => {
                    out.push('%');
                    rest = after;
                }
            },
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    let p = PathBuf::from(out.replace('/', "\\"));
    if p.is_absolute() {
        p
    } else {
        base.join(p)
    }
}

/// Everything an action needs about one script.
struct Runner {
    script: Script,
    title: String,
    mode: Mode,
}

impl Runner {
    fn meta(&self) -> Option<&Metadata> {
        self.script.meta.as_ref()
    }

    fn invocation(&self, args: Vec<String>) -> Invocation {
        let dir = self.script.path.parent().map(Path::to_path_buf).unwrap_or_default();
        let cwd = self
            .meta()
            .and_then(|m| m.current_directory_path.as_deref())
            .map(|p| expand_path(p, &dir))
            .unwrap_or(dir);
        Invocation {
            path: self.script.path.clone(),
            kind: self.script.kind,
            args,
            cwd,
        }
    }

    /// Run with `args` according to the script's mode.
    fn run(self: &Arc<Self>, ctx: &Ctx, args: Vec<String>) -> StepResult {
        let inv = self.invocation(args);
        let title = self.title.clone();
        match self.mode {
            Mode::Silent | Mode::Inline => {
                let fail_ctx = ctx.clone();
                let fail_title = title.clone();
                let on_failure =
                    move |msg: String| fail_ctx.error(clip(&format!("{fail_title}: {msg}"), TOAST_MAX_CHARS));
                match exec::spawn_hidden(&inv, on_failure) {
                    Ok(()) => StepResult::Close,
                    Err(e) => {
                        ctx.error(format!("{title}: {e}"));
                        StepResult::Stay
                    }
                }
            }
            Mode::Terminal => match exec::open_terminal(&inv) {
                Ok(()) => StepResult::Close,
                Err(e) => {
                    ctx.error(format!("{title}: {e}"));
                    StepResult::Stay
                }
            },
            Mode::Compact => match exec::capture(&inv, RUN_TIMEOUT) {
                Ok(out) if out.success() => {
                    let msg = text::last_line(&out.stdout, TOAST_MAX_CHARS).unwrap_or_else(|| format!("Ran {title}"));
                    ctx.success(msg);
                    StepResult::Close
                }
                Ok(out) => {
                    ctx.error(clip(
                        &format!("{title}: {}", out.error_summary(RUN_TIMEOUT)),
                        TOAST_MAX_CHARS,
                    ));
                    StepResult::Stay
                }
                Err(e) => {
                    ctx.error(format!("{title}: {e}"));
                    StepResult::Stay
                }
            },
            Mode::FullOutput => match exec::capture(&inv, RUN_TIMEOUT) {
                Ok(out) => {
                    if !out.success() {
                        ctx.error(clip(
                            &format!("{title}: {}", out.error_summary(RUN_TIMEOUT)),
                            TOAST_MAX_CHARS,
                        ));
                    }
                    StepResult::Push(self.output_step(out, inv.args))
                }
                Err(e) => {
                    ctx.error(format!("{title}: {e}"));
                    StepResult::Stay
                }
            },
        }
    }

    /// `fullOutput` result: the output in the detail pane, plus Copy / Run Again.
    fn output_step(self: &Arc<Self>, out: Output, args: Vec<String>) -> Step {
        let detail = output_detail(&out);
        let mut metadata = vec![(
            "Exit code".to_string(),
            match (out.timed_out, out.code) {
                (true, _) => format!("timed out after {}s", RUN_TIMEOUT.as_secs()),
                (false, Some(c)) => c.to_string(),
                (false, None) => "unknown".into(),
            },
        )];
        metadata.push(("Duration".into(), format_duration(out.elapsed)));
        if out.truncated {
            metadata.push(("Note".into(), "output truncated".into()));
        }
        let copy_text = combined_output(&out);
        let mut copy = Item::new("copy-output", "Copy Output")
            .named_icon("copy")
            .action_label("Copy")
            .action(move |ctx| match shell::set_clipboard_text(&copy_text) {
                Ok(()) => {
                    ctx.success("Copied output");
                    StepResult::Close
                }
                Err(e) => {
                    ctx.error(format!("Couldn't copy: {e}"));
                    StepResult::Stay
                }
            });
        copy.detail = Some(detail.clone());
        copy.metadata = metadata.clone();
        let me = self.clone();
        let mut again = Item::new("run-again", "Run Again")
            .named_icon("refresh")
            .action_label("Run")
            .action(move |ctx| match me.run(ctx, args.clone()) {
                StepResult::Push(step) => StepResult::Replace(step),
                other => other,
            });
        again.detail = Some(detail);
        again.metadata = metadata;
        let items = vec![copy, again];
        let id = format!("script-output:{}", self.script.rel);
        let status = if out.success() { "" } else { " (failed)" };
        Step::list(
            id,
            format!("{}{status}", self.title),
            Arc::new(move |_: &Ctx| Ok(items.clone())),
        )
        .placeholder("Output")
        .icon(Icon::named("terminal"))
    }

    /// Form collecting `argument1..3` before running.
    fn args_form(self: &Arc<Self>) -> Step {
        let args = self.meta().map(|m| m.arguments.clone()).unwrap_or_default();
        let fields = args
            .iter()
            .map(|a| {
                let label = a.placeholder.clone().unwrap_or_else(|| format!("Argument {}", a.index));
                let (kind, default) = match &a.kind {
                    ArgKind::Text => (FieldKind::Text, String::new()),
                    ArgKind::Password => (FieldKind::Password, String::new()),
                    ArgKind::Dropdown(opts) => (
                        FieldKind::Dropdown(opts.clone()),
                        if a.optional {
                            String::new()
                        } else {
                            opts.first().map(|o| o.1.clone()).unwrap_or_default()
                        },
                    ),
                };
                FormField {
                    id: arg_field_id(a.index),
                    label,
                    kind,
                    placeholder: a.placeholder.clone().unwrap_or_default(),
                    description: None,
                    default,
                    required: !a.optional,
                }
            })
            .collect();
        let me = self.clone();
        Step::new(
            format!("script-args:{}", self.script.rel),
            self.title.clone(),
            StepKind::Form {
                fields,
                submit_label: "Run".into(),
                on_submit: Arc::new(move |ctx, values| {
                    let args = me.meta().map(|m| m.arguments.as_slice()).unwrap_or_default();
                    if let Some(missing) = args
                        .iter()
                        .find(|a| !a.optional && values.get(&arg_field_id(a.index)).is_none_or(|v| v.is_empty()))
                    {
                        let label = missing
                            .placeholder
                            .clone()
                            .unwrap_or_else(|| format!("Argument {}", missing.index));
                        ctx.error(format!("{label} is required"));
                        return StepResult::Stay;
                    }
                    me.run(ctx, positional_args(args, values))
                }),
            },
        )
        .icon(script_icon(&self.script, true))
    }
}

fn arg_field_id(index: u8) -> String {
    format!("argument{index}")
}

/// Form values → positional arguments. Gaps (e.g. only `argument1` and
/// `argument3` declared) and empty optional values become `""` so `$args[2]` /
/// `%3` always mean `argument3`.
pub fn positional_args(args: &[crate::meta::Argument], values: &FormValues) -> Vec<String> {
    let max = args.iter().map(|a| a.index).max().unwrap_or(0);
    (1..=max)
        .map(|i| values.get(&arg_field_id(i)).cloned().unwrap_or_default())
        .collect()
}

/// Live state for an inline script: one capture at a time, result shared.
struct Inline {
    runner: Arc<Runner>,
    running: Mutex<()>,
    last: Mutex<Option<(Instant, Result<String, String>)>>,
}

impl Inline {
    /// Return a result no older than `max_age`, capturing if needed. A caller
    /// arriving while a capture runs waits for it and shares its result.
    fn fetch(&self, max_age: Duration) -> Result<String, String> {
        let fresh = || {
            self.last
                .lock()
                .unwrap()
                .as_ref()
                .filter(|(t, _)| t.elapsed() <= max_age)
                .map(|(_, r)| r.clone())
        };
        if let Some(r) = fresh() {
            return r;
        }
        let _guard = match self.running.try_lock() {
            Ok(g) => g,
            Err(_) => {
                // Someone else is capturing: wait for them.
                let _g = self.running.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((_, r)) = self.last.lock().unwrap().as_ref() {
                    return r.clone();
                }
                return Err("No output".into());
            }
        };
        let r = capture_first_line(&self.runner.invocation(Vec::new()), INLINE_TIMEOUT);
        *self.last.lock().unwrap() = Some((Instant::now(), r.clone()));
        r
    }
}

/// First non-empty stdout line (≤ 200 chars); else the stderr summary as an error.
pub fn capture_first_line(inv: &Invocation, timeout: Duration) -> Result<String, String> {
    let out = exec::capture(inv, timeout)?;
    if out.timed_out {
        return Err(out.error_summary(timeout));
    }
    if let Some(line) = text::first_line(&out.stdout, INLINE_MAX_CHARS) {
        return Ok(line);
    }
    if !out.success() {
        return Err(clip(&out.error_summary(timeout), INLINE_MAX_CHARS));
    }
    match text::first_line(&out.stderr, INLINE_MAX_CHARS) {
        Some(l) => Err(l),
        None => Err("Script produced no output".into()),
    }
}

/// The palette row for one script.
pub fn script_item(s: &Script, dark: bool) -> Item {
    let meta = s.meta.clone().unwrap_or_default();
    let title = meta.title.clone().unwrap_or_else(|| s.name.clone());
    let mode = effective_mode(s);
    let runner = Arc::new(Runner {
        script: s.clone(),
        title: title.clone(),
        mode,
    });

    let mut item = Item::new(item_id(&s.rel), &title)
        .icon(script_icon(s, dark))
        .keywords(meta.keywords.clone());
    item.sublabel = meta.description.clone();
    if let Some(m) = &meta.mode_raw {
        item = item.accessory(Accessory::text(m));
    }
    if let Some(a) = &meta.author {
        item.metadata.push(("Author".into(), a.clone()));
    }
    if let Some(p) = &meta.package_name {
        item.metadata.push(("Package".into(), p.clone()));
    }

    if mode == Mode::Inline {
        let interval = Duration::from_secs(meta.refresh_seconds.unwrap_or(60).max(1));
        // Results this fresh are reused, so the refetch the UI does right after
        // an Enter-refresh doesn't run the script a second time.
        let reuse = (interval / 2).min(Duration::from_millis(1500));
        let inline = Arc::new(Inline {
            runner,
            running: Mutex::new(()),
            last: Mutex::new(None),
        });
        let live = inline.clone();
        item.live = Some(LiveOutput {
            key: item.id.clone(),
            interval,
            fetch: Arc::new(move |_| live.fetch(reuse)),
        });
        return item.action_label("Refresh").action(move |ctx| {
            if let Err(e) = inline.fetch(Duration::ZERO) {
                ctx.error(format!("{}: {e}", inline.runner.title));
            }
            StepResult::Reload
        });
    }

    if meta.needs_confirmation {
        item = item.confirm(Confirm {
            title: format!("Run {title}?"),
            message: meta
                .description
                .clone()
                .unwrap_or_else(|| format!("\"{title}\" asks for confirmation before running.")),
            confirm_label: "Run".into(),
            destructive: true,
        });
    }
    let has_args = s.kind != Kind::Shell && !meta.arguments.is_empty();
    let label = match (s.kind, has_args) {
        (Kind::Shell, _) => "Open",
        (_, true) => "Run…",
        _ => "Run Script",
    };
    item.action_label(label).action(move |ctx| {
        if has_args {
            StepResult::Push(runner.args_form())
        } else {
            runner.run(ctx, Vec::new())
        }
    })
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn combined_output(out: &Output) -> String {
    let stdout = out.stdout.trim_end();
    let stderr = out.stderr.trim_end();
    match (stdout.is_empty(), stderr.is_empty()) {
        (_, true) => stdout.to_string(),
        (true, false) => stderr.to_string(),
        (false, false) => format!("{stdout}\n\n{stderr}"),
    }
}

/// Output as a fenced code block (tail-cut to [`DETAIL_MAX_CHARS`]).
pub fn output_detail(out: &Output) -> String {
    let mut body = out.stdout.trim_end().to_string();
    let stderr = out.stderr.trim_end();
    if !stderr.is_empty() {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str("--- stderr ---\n");
        body.push_str(stderr);
    }
    if body.is_empty() {
        body = "(no output)".into();
    }
    let count = body.chars().count();
    if count > DETAIL_MAX_CHARS {
        let tail: String = body.chars().skip(count - DETAIL_MAX_CHARS).collect();
        let tail = tail.split_once('\n').map(|x| x.1).unwrap_or(&tail).to_string();
        body = format!("… (earlier output omitted)\n{tail}");
    }
    // A fence longer than any backtick run inside the output.
    let longest = body.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}\n{body}\n{fence}")
}

fn format_duration(d: Duration) -> String {
    if d.as_secs() >= 1 {
        format!("{:.1}s", d.as_secs_f64())
    } else {
        format!("{}ms", d.as_millis())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{parse_metadata, Argument};

    fn script(rel: &str, kind: Kind, header: Option<&str>) -> Script {
        let path = PathBuf::from(r"C:\scripts").join(rel.replace('/', "\\"));
        Script {
            rel: rel.into(),
            name: path.file_stem().unwrap().to_string_lossy().into_owned(),
            path,
            kind,
            png: None,
            meta: header.and_then(parse_metadata),
        }
    }

    #[test]
    fn ids_are_relative_paths() {
        assert_eq!(item_id("Games/Arena.bat"), "script:Games/Arena.bat");
        let s = script("Games/Arena.bat", Kind::Batch, None);
        assert_eq!(script_item(&s, true).id, "script:Games/Arena.bat");
    }

    #[test]
    fn icons_follow_precedence() {
        let mut s = script("a.ps1", Kind::PowerShell, Some("# @raycast.icon clock\n"));
        s.png = Some(PathBuf::from(r"C:\scripts\a.png"));
        assert_eq!(script_icon(&s, true), Icon::named("clock"));
        // Unknown name → sibling PNG.
        s.meta = parse_metadata("# @raycast.icon 🚀\n");
        assert_eq!(script_icon(&s, true), Icon::File(PathBuf::from(r"C:\scripts\a.png")));
        // No PNG → generic glyph.
        s.png = None;
        assert_eq!(script_icon(&s, true), Icon::named("script"));
        // Shortcuts/executables use their shell icon.
        let lnk = script("FiveM.lnk", Kind::Shell, None);
        assert_eq!(script_icon(&lnk, true), Icon::File(lnk.path.clone()));
        // iconDark only in dark themes.
        let s = script(
            "b.ps1",
            Kind::PowerShell,
            Some("# @raycast.icon sun\n# @raycast.iconDark moon\n"),
        );
        assert_eq!(script_icon(&s, true), Icon::named("moon"));
        assert_eq!(script_icon(&s, false), Icon::named("sun"));
    }

    #[test]
    fn modes_resolve() {
        let s = script(
            "a.ps1",
            Kind::PowerShell,
            Some("# @raycast.mode inline\n# @raycast.refreshTime 5s\n"),
        );
        assert_eq!(effective_mode(&s), Mode::Inline);
        let s = script("a.ps1", Kind::PowerShell, Some("# @raycast.mode inline\n"));
        assert_eq!(effective_mode(&s), Mode::Compact);
        let s = script("a.ps1", Kind::PowerShell, None);
        assert_eq!(effective_mode(&s), Mode::Silent);
        let s = script("a.lnk", Kind::Shell, None);
        assert_eq!(effective_mode(&s), Mode::Silent);
    }

    #[test]
    fn item_fields_from_metadata() {
        let s = script(
            "Tools/x.ps1",
            Kind::PowerShell,
            Some("# @raycast.title X Tool\n# @raycast.description Does X\n# @raycast.mode fullOutput\n# @raycast.keywords [\"ex\"]\n# @raycast.needsConfirmation true\n# @raycast.author me\n# @raycast.packageName pkg\n"),
        );
        let item = script_item(&s, true);
        assert_eq!(item.label, "X Tool");
        assert_eq!(item.sublabel.as_deref(), Some("Does X"));
        assert_eq!(item.keywords, vec!["ex"]);
        assert_eq!(item.accessories[0].text.as_deref(), Some("fullOutput"));
        assert!(item.confirm.as_ref().unwrap().destructive);
        assert_eq!(
            item.metadata,
            vec![
                ("Author".to_string(), "me".to_string()),
                ("Package".to_string(), "pkg".to_string())
            ]
        );
        assert!(item.live.is_none());

        let inline = script(
            "t.ps1",
            Kind::PowerShell,
            Some("# @raycast.mode inline\n# @raycast.refreshTime 2m\n"),
        );
        let item = script_item(&inline, true);
        let live = item.live.as_ref().unwrap();
        assert_eq!(live.interval, Duration::from_secs(120));
        assert_eq!(live.key, "script:t.ps1");
        assert_eq!(item.action_label.as_deref(), Some("Refresh"));
    }

    #[test]
    fn positional_args_fill_gaps() {
        let args = vec![
            Argument {
                index: 1,
                ..Default::default()
            },
            Argument {
                index: 3,
                optional: true,
                ..Default::default()
            },
        ];
        let mut v = FormValues::new();
        v.insert("argument1".into(), "a".into());
        v.insert("argument3".into(), "c".into());
        assert_eq!(positional_args(&args, &v), vec!["a", "", "c"]);
        v.remove("argument3");
        assert_eq!(positional_args(&args, &v), vec!["a", "", ""]);
        assert!(positional_args(&[], &v).is_empty());
    }

    #[test]
    fn expand_paths() {
        let base = Path::new(r"C:\scripts");
        assert_eq!(expand_path("sub", base), PathBuf::from(r"C:\scripts\sub"));
        assert_eq!(expand_path(r"D:\x", base), PathBuf::from(r"D:\x"));
        let home = std::env::var("USERPROFILE").unwrap();
        assert_eq!(expand_path("~/src", base), PathBuf::from(format!(r"{home}\src")));
        assert_eq!(
            expand_path("%USERPROFILE%\\a", base),
            PathBuf::from(format!(r"{home}\a"))
        );
        assert_eq!(
            expand_path("%NO_SUCH_VAR_X%\\a", base),
            PathBuf::from(r"C:\scripts\%NO_SUCH_VAR_X%\a")
        );
    }

    #[test]
    fn output_detail_is_fenced_and_bounded() {
        let out = Output {
            stdout: "# not a heading\n- not a bullet\n".into(),
            stderr: "warn".into(),
            ..Default::default()
        };
        assert_eq!(
            output_detail(&out),
            "```\n# not a heading\n- not a bullet\n\n--- stderr ---\nwarn\n```"
        );
        let out = Output {
            stdout: "has ``` fence".into(),
            ..Default::default()
        };
        assert!(output_detail(&out).starts_with("````\n"));
        let out = Output {
            stdout: "line\n".repeat(50_000),
            ..Default::default()
        };
        let d = output_detail(&out);
        assert!(d.chars().count() < DETAIL_MAX_CHARS + 100);
        assert!(d.contains("earlier output omitted"));
        assert_eq!(output_detail(&Output::default()), "```\n(no output)\n```");
    }

    #[test]
    fn nested_scripts_are_search_only_with_section() {
        let inner = Folder {
            rel: "Games/Deep".into(),
            path: PathBuf::from(r"C:\scripts\Games\Deep"),
            name: "Deep".into(),
            png: None,
            children: vec![Entry::Script(script("Games/Deep/x.ps1", Kind::PowerShell, None))],
        };
        let games = Folder {
            rel: "Games".into(),
            path: PathBuf::from(r"C:\scripts\Games"),
            name: "Games".into(),
            png: None,
            children: vec![
                Entry::Script(script("Games/a.bat", Kind::Batch, None)),
                Entry::Folder(inner),
            ],
        };
        let entries = vec![
            Entry::Script(script("root.ps1", Kind::PowerShell, None)),
            Entry::Folder(games),
        ];
        let items = root_items(&entries, true);
        let summary: Vec<(String, bool, bool, Option<String>)> = items
            .iter()
            .map(|i| (i.id.clone(), i.is_folder, i.search_only, i.section.clone()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("script:root.ps1".into(), false, false, None),
                ("script:Games".into(), true, false, None),
                ("script:Games/a.bat".into(), false, true, Some("Games".into())),
                (
                    "script:Games/Deep/x.ps1".into(),
                    false,
                    true,
                    Some("Games / Deep".into())
                ),
            ]
        );
        assert_eq!(items[1].icon, Icon::named("folder"));
    }
}
