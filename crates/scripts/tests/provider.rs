//! End-to-end: temp scripts → provider items → actions (real processes).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use commandeer_core::{
    Config, ConfigStore, Ctx, FormValues, Item, Provider, StepKind, StepResult, ToastKind, UiHandle,
};
use commandeer_scripts::{capture, Invocation, ScriptsProvider};

#[derive(Default)]
struct RecordingUi {
    toasts: Mutex<Vec<(String, ToastKind)>>,
}

impl RecordingUi {
    fn toasts(&self) -> Vec<(String, ToastKind)> {
        self.toasts.lock().unwrap().clone()
    }
    fn wait_for_toast(&self, timeout: Duration) -> Option<(String, ToastKind)> {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            if let Some(t) = self.toasts().last() {
                return Some(t.clone());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }
}

impl UiHandle for RecordingUi {
    fn toast(&self, message: &str, kind: ToastKind) {
        self.toasts.lock().unwrap().push((message.to_string(), kind));
    }
    fn show(&self) {}
    fn hide(&self) {}
    fn toggle(&self) {}
    fn reload(&self) {}
    fn apply_appearance(&self) {}
    fn preview_theme(&self, _: Option<&str>) {}
    fn navigate_to(&self, _: &str) {}
}

struct Fixture {
    dir: PathBuf,
    ctx: Ctx,
    ui: Arc<RecordingUi>,
    provider: ScriptsProvider,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("commandeer-scripts-it-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ui = Arc::new(RecordingUi::default());
        let cfg = Config {
            scripts_dir: dir.to_string_lossy().into_owned(),
            ..Config::default()
        };
        let ctx = Ctx::new(ConfigStore::in_memory(cfg), ui.clone());
        Fixture {
            dir,
            ctx,
            ui,
            provider: ScriptsProvider::without_seeding(),
        }
    }
    /// Write a script; `.ps1` gets a UTF-8 BOM so Windows PowerShell reads non-ASCII text correctly.
    fn write(&self, rel: &str, body: &str) -> PathBuf {
        let p = self.dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut bytes = Vec::new();
        if rel.ends_with(".ps1") {
            bytes.extend_from_slice(b"\xEF\xBB\xBF");
        }
        bytes.extend_from_slice(body.as_bytes());
        std::fs::write(&p, bytes).unwrap();
        p
    }
    fn item(&self, id: &str) -> Item {
        let items = self.provider.commands(&self.ctx);
        items
            .into_iter()
            .find(|i| i.id == id)
            .unwrap_or_else(|| panic!("no item {id}"))
    }
    fn run(&self, item: &Item) -> StepResult {
        (item.action.as_ref().expect("action"))(&self.ctx)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn list_items(r: StepResult, ctx: &Ctx) -> (String, Vec<Item>) {
    let step = match r {
        StepResult::Push(s) | StepResult::Replace(s) => s,
        _ => panic!("expected a pushed step"),
    };
    match &step.kind {
        StepKind::List { load, .. } => (step.title.clone(), load(ctx).unwrap()),
        _ => panic!("expected a list step"),
    }
}

#[test]
fn full_output_with_arguments_ansi_and_unicode() {
    let fx = Fixture::new("full");
    fx.write(
        "echo.ps1",
        concat!(
            "# @raycast.title Echo Args\n",
            "# @raycast.mode fullOutput\n",
            "# @raycast.argument1 {\"type\": \"text\", \"placeholder\": \"Name\"}\n",
            "# @raycast.argument2 {\"type\": \"dropdown\", \"placeholder\": \"Level\", \"optional\": true, \"data\": [{\"title\": \"Info\", \"value\": \"info\"}]}\n",
            "$e = [char]27\n",
            "Write-Output \"hello [$($args[0])] [$($args[1])] n=$($args.Count)\"\n",
            "Write-Output \"$e[31mred$e[0m café\"\n",
        ),
    );
    let item = fx.item("script:echo.ps1");
    assert_eq!(item.label, "Echo Args");
    let StepResult::Push(form) = fx.run(&item) else {
        panic!("expected form")
    };
    let StepKind::Form { fields, on_submit, .. } = &form.kind else {
        panic!("expected form")
    };
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[0].label, "Name");
    assert!(fields[0].required);
    assert!(!fields[1].required);

    // Missing required value → error, nothing runs.
    let r = on_submit(&fx.ctx, &FormValues::new());
    assert!(matches!(r, StepResult::Stay));
    assert_eq!(fx.ui.toasts().last().unwrap().1, ToastKind::Error);

    let mut v = FormValues::new();
    v.insert("argument1".into(), "two words & \"quotes\"".into());
    let (title, rows) = list_items(on_submit(&fx.ctx, &v), &fx.ctx);
    assert_eq!(title, "Echo Args");
    let detail = rows[0].detail.clone().unwrap();
    assert!(
        detail.contains("hello [two words & quotes] [] n=2")
            || detail.contains("hello [two words & \"quotes\"] [] n=2"),
        "{detail}"
    );
    assert!(detail.contains("red café"), "ANSI stripped + OEM decoded: {detail}");
    assert!(!detail.contains('\u{1b}'));
    assert_eq!(rows[0].metadata[0], ("Exit code".to_string(), "0".to_string()));
    assert_eq!(rows[1].id, "run-again");
}

#[test]
fn batch_arguments_are_passed_positionally() {
    let fx = Fixture::new("batargs");
    fx.write(
        "args.bat",
        "@echo off\r\nREM @raycast.mode fullOutput\r\nREM @raycast.argument1 {\"type\":\"text\"}\r\nREM @raycast.argument3 {\"type\":\"password\",\"optional\":true}\r\necho one=[%1] two=[%2] three=[%~3]\r\n",
    );
    let item = fx.item("script:args.bat");
    let StepResult::Push(form) = fx.run(&item) else {
        panic!()
    };
    let StepKind::Form { on_submit, fields, .. } = &form.kind else {
        panic!()
    };
    assert_eq!(fields[1].kind, commandeer_core::FieldKind::Password);
    let mut v = FormValues::new();
    v.insert("argument1".into(), "a b & c".into());
    v.insert("argument3".into(), "secret".into());
    let (_, rows) = list_items(on_submit(&fx.ctx, &v), &fx.ctx);
    let detail = rows[0].detail.clone().unwrap();
    assert!(
        detail.contains("one=[\"a b & c\"] two=[\"\"] three=[secret]"),
        "{detail}"
    );
}

#[test]
fn compact_success_and_failure() {
    let fx = Fixture::new("compact");
    fx.write(
        "ok.bat",
        "@echo off\r\n:: @raycast.mode compact\r\necho first\r\necho last line\r\necho.\r\n",
    );
    fx.write(
        "fail.cmd",
        "@echo off\r\nrem @raycast.mode compact\r\necho partial\r\necho something broke 1>&2\r\nexit /b 3\r\n",
    );

    let r = fx.run(&fx.item("script:ok.bat"));
    assert!(matches!(r, StepResult::Close));
    assert_eq!(
        fx.ui.toasts().last().unwrap(),
        &("last line".to_string(), ToastKind::Success)
    );

    let r = fx.run(&fx.item("script:fail.cmd"));
    assert!(matches!(r, StepResult::Stay));
    let (msg, kind) = fx.ui.toasts().last().unwrap().clone();
    assert_eq!(kind, ToastKind::Error);
    assert!(msg.contains("something broke") && msg.contains("exit code 3"), "{msg}");
}

#[test]
fn full_output_failure_shows_exit_code_and_toasts() {
    let fx = Fixture::new("fullfail");
    fx.write(
        "bad.ps1",
        "# @raycast.mode fullOutput\nWrite-Output 'before'\n[Console]::Error.WriteLine('bad thing')\nexit 4\n",
    );
    let (title, rows) = list_items(fx.run(&fx.item("script:bad.ps1")), &fx.ctx);
    assert_eq!(title, "bad (failed)");
    assert_eq!(rows[0].metadata[0].1, "4");
    let detail = rows[0].detail.clone().unwrap();
    assert!(detail.contains("before") && detail.contains("bad thing"), "{detail}");
    let (msg, kind) = fx.ui.toasts().last().unwrap().clone();
    assert_eq!(kind, ToastKind::Error);
    assert!(msg.contains("bad thing") && msg.contains("exit code 4"), "{msg}");
}

#[test]
fn silent_failure_toasts_later() {
    let fx = Fixture::new("silent");
    fx.write("quiet.bat", "@echo off\r\necho silent problem 1>&2\r\nexit /b 2\r\n");
    fx.write("fine.bat", "@echo off\r\nexit /b 0\r\n");
    let r = fx.run(&fx.item("script:fine.bat"));
    assert!(matches!(r, StepResult::Close));
    let r = fx.run(&fx.item("script:quiet.bat"));
    assert!(matches!(r, StepResult::Close));
    let (msg, kind) = fx.ui.wait_for_toast(Duration::from_secs(10)).expect("failure toast");
    assert_eq!(kind, ToastKind::Error);
    assert!(
        msg.starts_with("quiet: ") && msg.contains("silent problem") && msg.contains("exit code 2"),
        "{msg}"
    );
    assert_eq!(fx.ui.toasts().len(), 1, "the successful script must not toast");
}

#[test]
fn inline_live_output_and_forced_refresh() {
    let fx = Fixture::new("inline");
    fx.write(
        "counter.ps1",
        "# @raycast.mode inline\n# @raycast.refreshTime 5s\n$f = Join-Path $PSScriptRoot 'count.txt'\n$n = 1 + [int](Get-Content $f -ErrorAction SilentlyContinue)\nSet-Content $f $n\nWrite-Output ''\nWrite-Output \"count $n\"\nWrite-Output 'second line'\n",
    );
    let item = fx.item("script:counter.ps1");
    let live = item.live.clone().unwrap();
    assert_eq!(live.interval, Duration::from_secs(5));
    assert_eq!((live.fetch)(&fx.ctx).unwrap(), "count 1");
    // Immediately again → shared fresh result, no second run.
    assert_eq!((live.fetch)(&fx.ctx).unwrap(), "count 1");
    // Enter forces a refresh and asks the UI to reload.
    assert!(matches!(fx.run(&item), StepResult::Reload));
    assert_eq!((live.fetch)(&fx.ctx).unwrap(), "count 2");
    // Concurrent fetches share one run.
    std::thread::sleep(Duration::from_millis(1600));
    let l2 = live.clone();
    let c2 = fx.ctx.clone();
    let t = std::thread::spawn(move || (l2.fetch)(&c2));
    let a = (live.fetch)(&fx.ctx).unwrap();
    let b = t.join().unwrap().unwrap();
    assert_eq!(a, b);
    assert_eq!(a, "count 3");
    assert!(fx.ui.toasts().is_empty());
}

#[test]
fn inline_errors() {
    let fx = Fixture::new("inlineerr");
    fx.write(
        "err.bat",
        "@echo off\r\nREM @raycast.mode inline\r\nREM @raycast.refreshTime 1m\r\necho nope 1>&2\r\nexit /b 1\r\n",
    );
    let item = fx.item("script:err.bat");
    let err = (item.live.as_ref().unwrap().fetch)(&fx.ctx).unwrap_err();
    assert!(err.contains("nope"), "{err}");
    assert!(matches!(fx.run(&item), StepResult::Reload));
    assert_eq!(fx.ui.toasts().last().unwrap().1, ToastKind::Error);
}

fn process_alive(pid: u32) -> bool {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .creation_flags(0x0800_0000)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
}

#[test]
fn capture_timeout_kills_the_process_tree() {
    let fx = Fixture::new("timeout");
    let pid_file = fx.dir.join("pid.txt");
    let script = fx.write(
        "slow.bat",
        "@echo off\r\necho started\r\npowershell -NoProfile -Command \"$PID | Out-File -Encoding ascii '%~dp0pid.txt'; Start-Sleep 30\"\r\necho never\r\n",
    );
    let inv = Invocation::new(&script).unwrap();
    let start = Instant::now();
    // Wait until the grandchild has written its pid, then let the timeout hit.
    let out = capture(&inv, Duration::from_secs(4)).unwrap();
    assert!(start.elapsed() < Duration::from_secs(8), "{:?}", start.elapsed());
    assert!(out.timed_out);
    assert!(!out.success());
    assert_eq!(out.code, None);
    assert!(
        out.stdout.contains("started") && !out.stdout.contains("never"),
        "{:?}",
        out.stdout
    );
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("grandchild started")
        .trim()
        .parse()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(!process_alive(pid), "grandchild {pid} survived the timeout");
}

#[test]
fn exit_codes_and_working_directory() {
    let fx = Fixture::new("cwd");
    std::fs::create_dir_all(fx.dir.join("work")).unwrap();
    let s = fx.write(
        "where.ps1",
        "# @raycast.mode fullOutput\n# @raycast.currentDirectoryPath work\n(Get-Location).Path\nexit 7\n",
    );
    let (_, rows) = list_items(fx.run(&fx.item("script:where.ps1")), &fx.ctx);
    assert!(rows[0]
        .detail
        .as_ref()
        .unwrap()
        .contains(&format!("{}", fx.dir.join("work").display())));
    assert_eq!(rows[0].metadata[0].1, "7");
    let out = capture(&Invocation::new(&s).unwrap(), Duration::from_secs(20)).unwrap();
    assert_eq!(out.code, Some(7));
    // Default working dir = the script's folder.
    let s2 = fx.write("sub/pwd.bat", "@echo off\r\ncd\r\n");
    let out = capture(&Invocation::new(&s2).unwrap(), Duration::from_secs(20)).unwrap();
    assert_eq!(out.stdout.trim(), fx.dir.join("sub").display().to_string());
}

#[test]
fn ids_stable_and_cache_reused_until_tree_changes() {
    let fx = Fixture::new("cache");
    fx.write("a.ps1", "# @raycast.title A\n");
    fx.write("Games/b.bat", "@echo off\r\n");
    std::fs::write(fx.dir.join("Games.png"), b"png").unwrap();
    let first = fx.provider.commands(&fx.ctx);
    let ids: Vec<_> = first.iter().map(|i| i.id.clone()).collect();
    assert_eq!(ids, vec!["script:a.ps1", "script:Games", "script:Games/b.bat"]);
    assert!(first[2].search_only);
    assert_eq!(first[2].section.as_deref(), Some("Games"));
    assert_eq!(first[1].icon, commandeer_core::Icon::File(fx.dir.join("Games.png")));

    // Unchanged tree → the very same cached items (closures are shared).
    let second = fx.provider.commands(&fx.ctx);
    assert!(Arc::ptr_eq(
        first[0].action.as_ref().unwrap(),
        second[0].action.as_ref().unwrap()
    ));

    // Editing a header (in place) is picked up; ids stay the same.
    fx.write("a.ps1", "# @raycast.title A renamed\n");
    fx.write("c.cmd", "@echo off\r\n");
    let third = fx.provider.commands(&fx.ctx);
    assert!(!Arc::ptr_eq(
        first[0].action.as_ref().unwrap(),
        third[0].action.as_ref().unwrap()
    ));
    let ids: Vec<_> = third.iter().map(|i| i.id.clone()).collect();
    assert_eq!(
        ids,
        vec!["script:a.ps1", "script:c.cmd", "script:Games", "script:Games/b.bat"]
    );
    assert_eq!(third[0].label, "A renamed");

    // Folder step lists its children with the same ids.
    let (title, rows) = list_items(fx.run(&third[2]), &fx.ctx);
    assert_eq!(title, "Games");
    assert_eq!(
        rows.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        vec!["script:Games/b.bat"]
    );
    assert!(!rows[0].search_only);
}

#[test]
fn confirmation_and_cache_speed() {
    let fx = Fixture::new("confirm");
    fx.write(
        "danger.bat",
        "@echo off\r\nREM @raycast.needsConfirmation true\r\nREM @raycast.description Deletes things\r\n",
    );
    for i in 0..200 {
        fx.write(&format!("bulk/s{i}.ps1"), "# @raycast.title Bulk\n");
    }
    let item = fx.item("script:danger.bat");
    let c = item.confirm.unwrap();
    assert_eq!(c.message, "Deletes things");
    assert!(c.destructive);
    // Warm cache: re-listing ~200 files must be quick.
    let start = Instant::now();
    for _ in 0..10 {
        fx.provider.commands(&fx.ctx);
    }
    let per_call = start.elapsed() / 10;
    assert!(
        per_call < Duration::from_millis(50),
        "cached commands() took {per_call:?}"
    );
}

#[test]
fn missing_scripts_dir_yields_nothing() {
    let fx = Fixture::new("missing");
    let ctx = Ctx::new(
        ConfigStore::in_memory(Config {
            scripts_dir: fx.dir.join("nope").to_string_lossy().into_owned(),
            ..Config::default()
        }),
        fx.ui.clone(),
    );
    assert!(fx.provider.commands(&ctx).is_empty());
    assert!(!fx.dir.join("nope").exists(), "only the default dir is ever created");
}

#[test]
fn seeded_example_runs_inline() {
    let fx = Fixture::new("seed");
    let dir = fx.dir.join("fresh");
    assert!(commandeer_scripts::seed_scripts_dir(&dir).unwrap());
    let ctx = Ctx::new(
        ConfigStore::in_memory(Config {
            scripts_dir: dir.to_string_lossy().into_owned(),
            ..Config::default()
        }),
        fx.ui.clone(),
    );
    let items = fx.provider.commands(&ctx);
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(
        (item.id.as_str(), item.label.as_str()),
        ("script:current-time.ps1", "Current Time")
    );
    assert_eq!(item.icon, commandeer_core::Icon::named("clock"));
    let live = item.live.as_ref().unwrap();
    assert_eq!(live.interval, Duration::from_secs(60));
    let out = (live.fetch)(&ctx).unwrap();
    // e.g. "Fri 18 Dec · 21:04" — the middle dot survives PowerShell's OEM output.
    assert!(out.contains(" · ") && out.contains(':'), "{out:?}");
}
