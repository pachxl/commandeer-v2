//! Running scripts: hidden fire-and-forget, captured with a timeout, in a
//! visible console, or through the shell (shortcuts / executables).

use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, SW_SHOWNORMAL};

use crate::text;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
const ASFW_ANY: u32 = u32::MAX;

/// Inline (live) captures: v1's 10-second deadline.
pub const INLINE_TIMEOUT: Duration = Duration::from_secs(10);
/// `compact` / `fullOutput` captures (user-initiated, may legitimately take longer).
pub const RUN_TIMEOUT: Duration = Duration::from_secs(60);
/// Bytes kept per captured stream; the rest is drained and dropped.
const CAPTURE_CAP: usize = 1 << 20;
/// After the direct child exits, how long to wait for its pipes to close (a
/// grandchild such as `start notepad` can keep them open indefinitely).
const PIPE_GRACE: Duration = Duration::from_millis(300);

/// How a file is launched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `.ps1` → `powershell.exe -NoProfile -ExecutionPolicy Bypass -File`.
    PowerShell,
    /// `.bat` / `.cmd` → `cmd.exe /c`.
    Batch,
    /// `.lnk` / `.exe` → ShellExecute (no capture, no arguments).
    Shell,
}

impl Kind {
    /// Supported script extensions (case-insensitive).
    pub fn from_path(path: &Path) -> Option<Kind> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "ps1" => Kind::PowerShell,
            "bat" | "cmd" => Kind::Batch,
            "lnk" | "exe" => Kind::Shell,
            _ => return None,
        })
    }
}

/// Everything needed to start a script once.
#[derive(Clone, Debug)]
pub struct Invocation {
    pub path: PathBuf,
    pub kind: Kind,
    /// Positional arguments (`$args` / `%1`…).
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

impl Invocation {
    /// No arguments, working directory = the script's folder.
    pub fn new(path: impl Into<PathBuf>) -> Option<Invocation> {
        let path = path.into();
        let kind = Kind::from_path(&path)?;
        let cwd = path.parent().map(Path::to_path_buf).unwrap_or_default();
        Some(Invocation {
            path,
            kind,
            args: Vec::new(),
            cwd,
        })
    }
    pub fn args(mut self, args: Vec<String>) -> Self {
        self.args = args;
        self
    }
    pub fn cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = cwd.into();
        self
    }
}

/// A hidden, non-interactive process for silent and captured runs.
fn hidden_command(inv: &Invocation) -> Result<Command, String> {
    let mut cmd = match inv.kind {
        Kind::PowerShell => {
            let mut c = Command::new("powershell.exe");
            c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&inv.path)
                .args(&inv.args);
            c
        }
        // std runs batch files through `cmd.exe /c` and escapes arguments for
        // cmd's parser (or refuses ones it cannot pass safely).
        Kind::Batch => {
            let mut c = Command::new(&inv.path);
            c.args(&inv.args);
            c
        }
        Kind::Shell => return Err("Shortcuts and executables can only be launched, not captured".into()),
    };
    cmd.creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null());
    if inv.cwd.is_dir() {
        cmd.current_dir(&inv.cwd);
    }
    Ok(cmd)
}

fn allow_foreground() {
    // Let whatever the script starts (e.g. an editor launched from a .bat)
    // take the foreground: the palette owns it right now.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// Collects up to `cap` bytes of a pipe, draining (and dropping) the rest.
struct Sink {
    data: Mutex<Vec<u8>>,
    truncated: AtomicBool,
}

impl Sink {
    fn new() -> Arc<Sink> {
        Arc::new(Sink {
            data: Mutex::new(Vec::new()),
            truncated: AtomicBool::new(false),
        })
    }
    fn snapshot(&self) -> Vec<u8> {
        self.data.lock().unwrap().clone()
    }
}

fn spawn_drain(mut pipe: impl Read + Send + 'static, sink: Arc<Sink>, done: mpsc::Sender<()>) {
    let spawned = std::thread::Builder::new().name("script-pipe".into()).spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut data = sink.data.lock().unwrap();
                    let room = CAPTURE_CAP.saturating_sub(data.len());
                    data.extend_from_slice(&buf[..n.min(room)]);
                    if n > room {
                        sink.truncated.store(true, Ordering::Relaxed);
                    }
                }
            }
        }
        let _ = done.send(());
    });
    if spawned.is_err() {
        // Nothing reads the pipe; the caller's grace period covers it.
    }
}

/// Wait (at most `grace`) for `n` drain threads to signal completion.
fn wait_drains(rx: &mpsc::Receiver<()>, n: usize, grace: Duration) {
    let deadline = Instant::now() + grace;
    for _ in 0..n {
        let left = deadline.saturating_duration_since(Instant::now());
        if rx.recv_timeout(left).is_err() {
            return;
        }
    }
}

/// Kills a whole process tree on timeout (the job holds the child and every
/// process it starts afterwards). Closing the handle does not kill anything.
struct Job(HANDLE);

impl Job {
    fn assign(child: &Child) -> Option<Job> {
        unsafe {
            let job = CreateJobObjectW(None, PCWSTR::null()).ok()?;
            let job = Job(job);
            AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle())).ok()?;
            Some(job)
        }
    }
    fn terminate(&self) {
        unsafe {
            let _ = TerminateJobObject(self.0, 1);
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Wait for a child to exit, at most `timeout`. `true` if it exited.
fn wait_child(child: &Child, timeout: Duration) -> bool {
    let ms = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
    unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), ms) == WAIT_OBJECT_0 }
}

/// Result of a captured run.
#[derive(Clone, Debug, Default)]
pub struct Output {
    /// Decoded, ANSI-stripped stdout.
    pub stdout: String,
    /// Decoded, ANSI-stripped stderr (PowerShell CLIXML unwrapped).
    pub stderr: String,
    /// Exit code (`None` if killed after a timeout).
    pub code: Option<i32>,
    pub timed_out: bool,
    /// Output exceeded the capture limit and was cut.
    pub truncated: bool,
    pub elapsed: Duration,
}

impl Output {
    pub fn success(&self) -> bool {
        !self.timed_out && self.code == Some(0)
    }
    /// Short description of a failure: the stderr tail, else the stdout tail, else the exit code.
    pub fn error_summary(&self, timeout: Duration) -> String {
        if self.timed_out {
            return format!("Timed out after {}s", timeout.as_secs());
        }
        let tail = Some(text::tail_lines(&self.stderr, 3))
            .filter(|s| !s.is_empty())
            .or_else(|| Some(text::tail_lines(&self.stdout, 2)).filter(|s| !s.is_empty()));
        let code = self
            .code
            .map(|c| format!("exit code {c}"))
            .unwrap_or_else(|| "killed".into());
        match tail {
            Some(t) => format!("{t} ({code})"),
            None => format!("Failed with {code}"),
        }
    }
}

/// Run a script hidden, capturing stdout/stderr. The process tree is killed
/// after `timeout`. `Err` only when the process could not be started.
pub fn capture(inv: &Invocation, timeout: Duration) -> Result<Output, String> {
    let mut cmd = hidden_command(inv)?;
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let start = Instant::now();
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start script: {e}"))?;
    let job = Job::assign(&child);

    let (tx, rx) = mpsc::channel();
    let (out_sink, err_sink) = (Sink::new(), Sink::new());
    let mut pipes = 0;
    if let Some(p) = child.stdout.take() {
        spawn_drain(p, out_sink.clone(), tx.clone());
        pipes += 1;
    }
    if let Some(p) = child.stderr.take() {
        spawn_drain(p, err_sink.clone(), tx.clone());
        pipes += 1;
    }
    drop(tx);

    let exited = wait_child(&child, timeout);
    if !exited {
        if let Some(job) = &job {
            job.terminate();
        }
        let _ = child.kill();
    }
    let status = child.wait().ok();
    wait_drains(&rx, pipes, PIPE_GRACE);

    Ok(Output {
        stdout: text::decode_output(&out_sink.snapshot()),
        stderr: text::clean_stderr(&text::decode_output(&err_sink.snapshot())),
        code: if exited { status.and_then(|s| s.code()) } else { None },
        timed_out: !exited,
        truncated: out_sink.truncated.load(Ordering::Relaxed) || err_sink.truncated.load(Ordering::Relaxed),
        elapsed: start.elapsed(),
    })
}

/// Start a script hidden and return immediately. If it later exits with a
/// non-zero code, `on_failure` is called (on a background thread) with a
/// summary that includes the stderr tail.
pub fn spawn_hidden(inv: &Invocation, on_failure: impl FnOnce(String) + Send + 'static) -> Result<(), String> {
    if inv.kind == Kind::Shell {
        return shell_open(&inv.path, Some(&inv.cwd));
    }
    let mut cmd = hidden_command(inv)?;
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    allow_foreground();
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start script: {e}"))?;
    let (tx, rx) = mpsc::channel();
    let sink = Sink::new();
    let pipes = match child.stderr.take() {
        Some(p) => {
            spawn_drain(p, sink.clone(), tx);
            1
        }
        None => 0,
    };
    std::thread::Builder::new()
        .name("script-wait".into())
        .spawn(move || {
            let Ok(status) = child.wait() else { return };
            if status.success() {
                return;
            }
            wait_drains(&rx, pipes, PIPE_GRACE);
            let out = Output {
                stderr: text::clean_stderr(&text::decode_output(&sink.snapshot())),
                code: status.code(),
                ..Default::default()
            };
            on_failure(out.error_summary(Duration::ZERO));
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// `wt.exe` on PATH (Windows Terminal installs an app-execution alias there).
fn find_windows_terminal() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join("wt.exe"))
        // App-execution aliases are reparse points that `metadata()` can't follow.
        .find(|p| std::fs::symlink_metadata(p).is_ok())
}

/// Quote one argument for `cmd.exe` (best effort: user-typed values only).
fn cmd_quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c.is_whitespace() || "&|<>^\"(),;=".contains(c)) {
        return arg.to_string();
    }
    format!("\"{}\"", arg.replace('"', "\"\""))
}

/// Open the script in a visible console that stays open afterwards:
/// Windows Terminal if installed, else a classic console window.
pub fn open_terminal(inv: &Invocation) -> Result<(), String> {
    if inv.kind == Kind::Shell {
        return shell_open(&inv.path, Some(&inv.cwd));
    }
    allow_foreground();
    let path = inv.path.to_string_lossy().into_owned();
    let cwd = if inv.cwd.is_dir() {
        inv.cwd.clone()
    } else {
        inv.path.parent().map(Path::to_path_buf).unwrap_or_default()
    };

    // Program + args as a plain argv (used by wt.exe and the PowerShell fallback).
    let argv: Vec<String> = match inv.kind {
        Kind::PowerShell => [
            "powershell.exe",
            "-NoExit",
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ]
        .into_iter()
        .map(String::from)
        .chain(std::iter::once(path.clone()))
        .chain(inv.args.iter().cloned())
        .collect(),
        // `call` keeps cmd from stripping the quotes around the script path.
        _ => ["cmd.exe", "/k", "call"]
            .into_iter()
            .map(String::from)
            .chain(std::iter::once(path.clone()))
            .chain(inv.args.iter().cloned())
            .collect(),
    };

    if let Some(wt) = find_windows_terminal() {
        let mut cmd = Command::new(wt);
        cmd.arg("-d").arg(&cwd);
        // `;` separates wt sub-commands; escape it inside our arguments.
        cmd.args(argv.iter().map(|a| a.replace(';', "\\;")));
        cmd.current_dir(&cwd);
        if cmd.spawn().is_ok() {
            return Ok(());
        }
    }

    let mut cmd = match inv.kind {
        Kind::PowerShell => {
            let mut c = Command::new(&argv[0]);
            c.args(&argv[1..]);
            c
        }
        _ => {
            let mut c = Command::new("cmd.exe");
            let args: Vec<String> = inv.args.iter().map(|a| cmd_quote(a)).collect();
            c.raw_arg(format!("/k call \"{}\" {}", path, args.join(" ")));
            c
        }
    };
    cmd.creation_flags(CREATE_NEW_CONSOLE).current_dir(&cwd);
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Couldn't open a terminal: {e}"))
}

/// Open a file (shortcut, executable, …) with the shell, like double-clicking it.
pub fn shell_open(path: &Path, cwd: Option<&Path>) -> Result<(), String> {
    allow_foreground();
    let file = HSTRING::from(path.as_os_str());
    let dir = cwd.filter(|d| d.is_dir()).map(|d| HSTRING::from(d.as_os_str()));
    unsafe {
        // ShellExecute may hand off to COM shell extensions.
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: w!("open"),
            lpFile: PCWSTR(file.as_ptr()),
            lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let result = ShellExecuteExW(&mut info);
        let err = GetLastError();
        if com.is_ok() {
            CoUninitialize();
        }
        result.map_err(|e| {
            let code = err.0;
            match code {
                2 => format!("File not found: {}", path.display()),
                3 => "Path not found (broken shortcut?)".to_string(),
                5 => "Access denied".to_string(),
                1155 => "No application is associated with this file".to_string(),
                1223 => "Cancelled".to_string(),
                _ => format!("Couldn't open {}: {}", path.display(), e.message()),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_by_extension() {
        assert_eq!(Kind::from_path(Path::new("a.ps1")), Some(Kind::PowerShell));
        assert_eq!(Kind::from_path(Path::new("a.PS1")), Some(Kind::PowerShell));
        assert_eq!(Kind::from_path(Path::new("a.bat")), Some(Kind::Batch));
        assert_eq!(Kind::from_path(Path::new("a.CMD")), Some(Kind::Batch));
        assert_eq!(Kind::from_path(Path::new("a.lnk")), Some(Kind::Shell));
        assert_eq!(Kind::from_path(Path::new("a.exe")), Some(Kind::Shell));
        assert_eq!(Kind::from_path(Path::new("a.png")), None);
        assert_eq!(Kind::from_path(Path::new("a.sh")), None);
        assert_eq!(Kind::from_path(Path::new("noext")), None);
    }

    #[test]
    fn cmd_quoting() {
        assert_eq!(cmd_quote("plain"), "plain");
        assert_eq!(cmd_quote("two words"), "\"two words\"");
        assert_eq!(cmd_quote("a&b"), "\"a&b\"");
        assert_eq!(cmd_quote(""), "\"\"");
        assert_eq!(cmd_quote("say \"hi\""), "\"say \"\"hi\"\"\"");
    }

    #[test]
    fn error_summary_prefers_stderr_tail() {
        let out = Output {
            stdout: "progress\n".into(),
            stderr: "warning\nreal error\n".into(),
            code: Some(2),
            ..Default::default()
        };
        assert_eq!(out.error_summary(RUN_TIMEOUT), "warning\nreal error (exit code 2)");
        let out = Output {
            code: Some(1),
            ..Default::default()
        };
        assert_eq!(out.error_summary(RUN_TIMEOUT), "Failed with exit code 1");
        let out = Output {
            timed_out: true,
            ..Default::default()
        };
        assert_eq!(out.error_summary(Duration::from_secs(10)), "Timed out after 10s");
    }
}
