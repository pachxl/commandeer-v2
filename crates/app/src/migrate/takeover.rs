//! Closing a running v1 (the "full takeover" on the first automatic
//! migration). Only processes named `commandeer.exe` whose full image path is
//! one of the given v1 locations — and never this process's own exe — are
//! touched.
//!
//! Each match gets `WM_CLOSE` on its top-level windows first (v1 is a Tauri
//! app without an exit guard: closing its windows ends it cleanly, which also
//! lets its WebView2 flush localStorage). After the grace period it is
//! terminated. Either way we then wait for its WebView2 child processes
//! (`msedgewebview2.exe` descendants, which own the localStorage database) to
//! exit, so the data read afterwards is final.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE};

const EXE_NAME: &str = "commandeer.exe";
const WEBVIEW_NAME: &str = "msedgewebview2.exe";
/// How long WebView2 children may take to wind down after v1 is gone.
const WEBVIEW_WAIT: Duration = Duration::from_secs(5);
const KILL_WAIT: Duration = Duration::from_secs(5);

/// What happened to one v1 process.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Closed {
    pub pid: u32,
    pub path: String,
    /// "closed" (exited after WM_CLOSE), "terminated", "still running" or an error.
    pub outcome: String,
}

#[derive(Clone, Debug)]
struct Proc {
    pid: u32,
    parent: u32,
    name: String,
}

fn snapshot() -> Vec<Proc> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            out.push(Proc {
                pid: e.th32ProcessID,
                parent: e.th32ParentProcessID,
                name: String::from_utf16_lossy(&e.szExeFile[..len]),
            });
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn open(pid: u32, terminate: bool) -> Option<Handle> {
    let mut access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    if terminate {
        access |= PROCESS_TERMINATE;
    }
    unsafe { OpenProcess(access, false, pid).ok().map(Handle) }
}

fn image_path(h: &Handle) -> Option<PathBuf> {
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            h.0,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .ok()?;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
}

fn wait(h: &Handle, timeout: Duration) -> bool {
    unsafe { WaitForSingleObject(h.0, timeout.as_millis() as u32) == WAIT_OBJECT_0 }
}

/// Case-insensitive, separator-insensitive path equality.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    n(a) == n(b)
}

/// The exe path in a command line (`"C:\x\commandeer.exe" --autostart`, unquoted too).
pub fn exe_from_command(cmd: &str) -> Option<PathBuf> {
    let cmd = cmd.trim();
    let path = match cmd.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => {
            // Unquoted: up to ".exe" (paths may contain spaces), else the first token.
            let lower = cmd.to_ascii_lowercase();
            match lower.find(".exe") {
                Some(i) => &cmd[..i + 4],
                None => cmd.split_whitespace().next()?,
            }
        }
    };
    let path = path.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// Running `commandeer.exe` processes at one of `targets` (never `own_exe`).
pub fn find(targets: &[PathBuf], own_exe: Option<&Path>) -> Vec<(u32, PathBuf)> {
    let own_pid = std::process::id();
    snapshot()
        .into_iter()
        .filter(|p| p.pid != own_pid && p.name.eq_ignore_ascii_case(EXE_NAME))
        .filter_map(|p| {
            let h = open(p.pid, false)?;
            let path = image_path(&h)?;
            if own_exe.is_some_and(|own| same_path(own, &path)) {
                return None;
            }
            targets.iter().any(|t| same_path(t, &path)).then_some((p.pid, path))
        })
        .collect()
}

/// `msedgewebview2.exe` processes descending from `root`.
fn webview_descendants(all: &[Proc], root: u32) -> Vec<u32> {
    let mut found = Vec::new();
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        for p in all.iter().filter(|p| p.parent == parent && p.pid != root) {
            if found.contains(&p.pid) {
                continue;
            }
            if p.name.eq_ignore_ascii_case(WEBVIEW_NAME) {
                found.push(p.pid);
                frontier.push(p.pid);
            }
        }
    }
    found
}

fn post_close_to_windows(pid: u32) -> usize {
    struct Search {
        pid: u32,
        posted: usize,
    }
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        let s = &mut *(lp.0 as *mut Search);
        let mut owner = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut owner));
        if owner == s.pid && PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok() {
            s.posted += 1;
        }
        BOOL(1)
    }
    let mut s = Search { pid, posted: 0 };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut s as *mut Search as isize));
    }
    s.posted
}

/// Close every matching v1 process (graceful first, then terminate) and wait
/// for it and its WebView2 children to exit.
pub fn close(targets: &[PathBuf], own_exe: Option<&Path>, grace: Duration) -> Vec<Closed> {
    let found = find(targets, own_exe);
    if found.is_empty() {
        return Vec::new();
    }
    let all = snapshot();
    let mut results = Vec::new();
    let mut webviews: Vec<Handle> = Vec::new();
    for (pid, path) in found {
        let path_s = path.display().to_string();
        let Some(h) = open(pid, true) else {
            results.push(Closed {
                pid,
                path: path_s,
                outcome: "could not open the process".into(),
            });
            continue;
        };
        webviews.extend(
            webview_descendants(&all, pid)
                .into_iter()
                .filter_map(|p| open(p, false)),
        );
        let posted = post_close_to_windows(pid);
        let outcome = if posted > 0 && wait(&h, grace) {
            "closed".to_string()
        } else {
            let terminated = unsafe { TerminateProcess(h.0, 0) };
            match terminated {
                Ok(()) if wait(&h, KILL_WAIT) => "terminated".to_string(),
                Ok(()) => "still running after TerminateProcess".to_string(),
                Err(e) if wait(&h, Duration::ZERO) => format!("exited ({e})"),
                Err(e) => format!("could not terminate: {e}"),
            }
        };
        results.push(Closed {
            pid,
            path: path_s,
            outcome,
        });
    }
    // WebView2 shuts itself down once its host is gone; give it time to flush.
    let deadline = Instant::now() + WEBVIEW_WAIT;
    for h in &webviews {
        let left = deadline.saturating_duration_since(Instant::now());
        wait(h, left);
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_lines_to_exe_paths() {
        assert_eq!(
            exe_from_command(r#""C:\dev\commandeer\bin\commandeer.exe" --autostart"#),
            Some(PathBuf::from(r"C:\dev\commandeer\bin\commandeer.exe"))
        );
        assert_eq!(
            exe_from_command(r"C:\dev\commandeer\bin\commandeer.exe"),
            Some(PathBuf::from(r"C:\dev\commandeer\bin\commandeer.exe"))
        );
        assert_eq!(
            exe_from_command(r#"C:\Program Files\Commandeer\commandeer.exe "%1""#),
            Some(PathBuf::from(r"C:\Program Files\Commandeer\commandeer.exe"))
        );
        assert_eq!(exe_from_command("  "), None);
        assert!(same_path(Path::new("c:/DEV/x.exe"), Path::new(r"C:\dev\X.EXE")));
        assert!(!same_path(Path::new(r"C:\dev\x.exe"), Path::new(r"C:\dev\y.exe")));
    }

    #[test]
    fn webview_tree_is_followed() {
        let p = |pid, parent, name: &str| Proc {
            pid,
            parent,
            name: name.into(),
        };
        let all = vec![
            p(10, 1, "commandeer.exe"),
            p(11, 10, "msedgewebview2.exe"),
            p(12, 11, "msedgewebview2.exe"),
            p(13, 10, "conhost.exe"),
            p(14, 99, "msedgewebview2.exe"),
        ];
        let mut got = webview_descendants(&all, 10);
        got.sort();
        assert_eq!(got, vec![11, 12]);
    }

    /// A dummy `commandeer.exe` (a copy of ping.exe) we spawn ourselves is
    /// closed; another copy at a path that isn't a target survives.
    #[test]
    fn closes_only_targeted_dummy_processes() {
        let base = std::env::temp_dir().join(format!("commandeer-takeover-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (a, b) = (base.join("v1"), base.join("other"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let ping = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()))
            .join(r"System32\PING.EXE");
        let target = a.join("commandeer.exe");
        let bystander = b.join("commandeer.exe");
        std::fs::copy(&ping, &target).unwrap();
        std::fs::copy(&ping, &bystander).unwrap();
        let spawn = |exe: &Path| {
            std::process::Command::new(exe)
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let mut t = spawn(&target);
        let mut other = spawn(&bystander);

        let found = find(std::slice::from_ref(&target), None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, t.id());
        // Our own exe is never a match even when listed.
        assert!(find(std::slice::from_ref(&target), Some(&target)).is_empty());

        let res = close(std::slice::from_ref(&target), None, Duration::from_millis(300));
        assert_eq!(res.len(), 1, "{res:?}");
        assert_eq!(res[0].outcome, "terminated");
        assert!(t.try_wait().unwrap().is_some(), "target exited");
        assert!(other.try_wait().unwrap().is_none(), "bystander untouched");
        let _ = other.kill();
        let _ = other.wait();
        let _ = std::fs::remove_dir_all(&base);
    }
}
