//! Process enumeration, grouping and termination.

use std::path::Path;

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE, PROCESS_VM_READ,
};

/// One running process.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessInfo {
    pub pid: u32,
    /// Executable file name, e.g. `chrome.exe`.
    pub name: String,
    /// Working set in bytes.
    pub memory_bytes: u64,
    /// Full Win32 path of the executable (for the icon), if readable.
    pub exe_path: Option<String>,
}

/// Processes sharing an executable name (case-insensitive), as listed by Kill Process.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessGroup {
    pub name: String,
    pub pids: Vec<u32>,
    pub memory_bytes: u64,
    pub exe_path: Option<String>,
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn image_path(h: HANDLE) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).ok()?;
    }
    (len > 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

/// Running processes this user can inspect (like v1: processes that can be
/// opened for query + VM read, i.e. roughly the ones that can be killed).
/// Excludes the idle/system pseudo-processes and Commandeer itself.
/// Best effort: returns an empty list if the snapshot fails.
pub fn snapshot() -> Vec<ProcessInfo> {
    let me = std::process::id();
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let snap = Handle(snap);
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap.0, &mut entry).is_ok();
        while ok {
            let pid = entry.th32ProcessID;
            let name_len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..name_len]);
            if pid > 4 && pid != me && !name.is_empty() {
                if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, false, pid) {
                    let h = Handle(h);
                    let mut mem = PROCESS_MEMORY_COUNTERS {
                        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                        ..Default::default()
                    };
                    let _ = K32GetProcessMemoryInfo(h.0, &mut mem, mem.cb);
                    out.push(ProcessInfo {
                        pid,
                        name,
                        memory_bytes: mem.WorkingSetSize as u64,
                        exe_path: image_path(h.0),
                    });
                }
            }
            ok = Process32NextW(snap.0, &mut entry).is_ok();
        }
    }
    out
}

/// Group by case-insensitive name, summing memory; sorted by memory
/// (descending), then name. Pids within a group are ascending.
pub fn group(procs: Vec<ProcessInfo>) -> Vec<ProcessGroup> {
    let mut groups: Vec<ProcessGroup> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = Default::default();
    for p in procs {
        let key = p.name.to_lowercase();
        let i = *index.entry(key).or_insert_with(|| {
            groups.push(ProcessGroup {
                name: p.name.clone(),
                pids: Vec::new(),
                memory_bytes: 0,
                exe_path: None,
            });
            groups.len() - 1
        });
        let g = &mut groups[i];
        g.pids.push(p.pid);
        g.memory_bytes += p.memory_bytes;
        if g.exe_path.is_none() {
            g.exe_path = p.exe_path;
        }
    }
    for g in &mut groups {
        g.pids.sort_unstable();
    }
    groups.sort_by(|a, b| {
        b.memory_bytes
            .cmp(&a.memory_bytes)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    groups
}

/// Current process groups.
pub fn groups() -> Vec<ProcessGroup> {
    group(snapshot())
}

/// `1.2 GB` at or above 1 GiB, else whole `MB` (v1 format).
pub fn format_memory(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else {
        format!("{} MB", (b / MB).round() as u64)
    }
}

/// `kill <name>` → lowercase needle (at least 2 chars), like v1's
/// `/^kill\s+(.{2,})$/i` on the trimmed query.
pub fn parse_kill_query(query: &str) -> Option<String> {
    let q = query.trim();
    let head = q.get(..4)?;
    if !head.eq_ignore_ascii_case("kill") {
        return None;
    }
    let rest = &q[4..];
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let needle = rest.trim_start();
    (needle.chars().count() >= 2).then(|| needle.to_lowercase())
}

/// Groups whose name contains `needle` (lowercase), at most `limit`.
pub fn matching<'a>(groups: &'a [ProcessGroup], needle: &str, limit: usize) -> Vec<&'a ProcessGroup> {
    groups
        .iter()
        .filter(|g| g.name.to_lowercase().contains(needle))
        .take(limit)
        .collect()
}

fn file_name_eq(path: &str, name: &str) -> bool {
    Path::new(path)
        .file_name()
        .map(|f| f.to_string_lossy().eq_ignore_ascii_case(name))
        .unwrap_or(false)
}

/// Terminate one process. If `expected_name` is given, the pid is first
/// checked to still belong to an executable of that name (guards against pid
/// reuse between listing and killing).
pub fn kill_pid(pid: u32, expected_name: Option<&str>) -> Result<(), String> {
    if pid <= 4 || pid == std::process::id() {
        return Err(format!("refusing to kill process {pid}"));
    }
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            .map_err(|e| format!("could not open process {pid}: {}", e.message()))?;
        let h = Handle(h);
        if let Some(name) = expected_name {
            if let Some(path) = image_path(h.0) {
                if !file_name_eq(&path, name) {
                    return Err(format!("process {pid} is no longer {name}"));
                }
            }
        }
        TerminateProcess(h.0, 1).map_err(|e| format!("could not terminate process {pid}: {}", e.message()))
    }
}

/// Kill every pid of a group. Succeeds if at least one was killed (others may
/// have exited in the meantime); returns how many were killed.
pub fn kill_group(g: &ProcessGroup) -> Result<usize, String> {
    let mut killed = 0;
    let mut first_err = None;
    for &pid in &g.pids {
        match kill_pid(pid, Some(&g.name)) {
            Ok(()) => killed += 1,
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    match (killed, first_err) {
        (0, Some(e)) => Err(e),
        (0, None) => Err("nothing to kill".into()),
        (n, _) => Ok(n),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, name: &str, mem: u64, exe: Option<&str>) -> ProcessInfo {
        ProcessInfo {
            pid,
            name: name.into(),
            memory_bytes: mem,
            exe_path: exe.map(Into::into),
        }
    }

    #[test]
    fn groups_by_name_and_sorts_by_memory() {
        let g = group(vec![
            p(30, "chrome.exe", 100, None),
            p(10, "Code.exe", 50, Some("C:\\code.exe")),
            p(20, "Chrome.exe", 300, Some("C:\\chrome.exe")),
            p(40, "a.exe", 50, None),
        ]);
        assert_eq!(g.len(), 3);
        assert_eq!(g[0].name, "chrome.exe");
        assert_eq!(g[0].pids, [20, 30]);
        assert_eq!(g[0].memory_bytes, 400);
        assert_eq!(g[0].exe_path.as_deref(), Some("C:\\chrome.exe"));
        // Equal memory: by name.
        assert_eq!(g[1].name, "a.exe");
        assert_eq!(g[2].name, "Code.exe");
    }

    #[test]
    fn memory_format() {
        assert_eq!(format_memory(0), "0 MB");
        assert_eq!(format_memory(1536 * 1024), "2 MB");
        assert_eq!(format_memory(512 * 1024 * 1024), "512 MB");
        assert_eq!(format_memory(1024 * 1024 * 1024), "1.0 GB");
        assert_eq!(format_memory(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
    }

    #[test]
    fn kill_query_parsing() {
        assert_eq!(parse_kill_query("kill chrome").as_deref(), Some("chrome"));
        assert_eq!(parse_kill_query("  KILL   Code  ").as_deref(), Some("code"));
        assert_eq!(parse_kill_query("kill\tab").as_deref(), Some("ab"));
        assert_eq!(parse_kill_query("kill c"), None);
        assert_eq!(parse_kill_query("kill"), None);
        assert_eq!(parse_kill_query("kill "), None);
        assert_eq!(parse_kill_query("killchrome"), None);
        assert_eq!(parse_kill_query("skill chrome"), None);
        assert_eq!(parse_kill_query("ki"), None);
        assert_eq!(parse_kill_query("kill über").as_deref(), Some("über"));
        assert_eq!(parse_kill_query("kïll x"), None);
    }

    #[test]
    fn matching_filters_and_limits() {
        let g = group(vec![
            p(1, "chrome.exe", 3, None),
            p(2, "chromedriver.exe", 2, None),
            p(3, "code.exe", 1, None),
        ]);
        let m = matching(&g, "chrome", 8);
        assert_eq!(m.len(), 2);
        assert_eq!(matching(&g, "e", 1).len(), 1);
        assert!(matching(&g, "zzz", 8).is_empty());
    }

    #[test]
    fn exe_name_compare() {
        assert!(file_name_eq("C:\\Windows\\System32\\PING.EXE", "ping.exe"));
        assert!(!file_name_eq("C:\\x\\ping.exe", "pong.exe"));
    }

    #[test]
    fn snapshot_lists_processes_but_not_self() {
        let procs = snapshot();
        assert!(!procs.is_empty());
        assert!(procs.iter().all(|p| p.pid != std::process::id()));
        assert!(procs.iter().any(|p| p.exe_path.is_some()));
    }

    #[test]
    fn refuses_to_kill_self_and_system() {
        assert!(kill_pid(std::process::id(), None).is_err());
        assert!(kill_pid(0, None).is_err());
        assert!(kill_pid(4, None).is_err());
    }

    /// Spawns its own `ping` and kills it through the same path the UI uses.
    #[test]
    fn kills_spawned_process() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn ping");
        let pid = child.id();

        let listed = snapshot().into_iter().find(|p| p.pid == pid);
        let listed = listed.expect("spawned ping is listed");
        assert!(listed.name.eq_ignore_ascii_case("ping.exe"));
        assert!(listed.memory_bytes > 0);

        // Wrong expected name must not kill it.
        assert!(kill_pid(pid, Some("notping.exe")).is_err());
        assert!(child.try_wait().unwrap().is_none());

        let g = ProcessGroup {
            name: listed.name.clone(),
            pids: vec![pid],
            memory_bytes: listed.memory_bytes,
            exe_path: listed.exe_path.clone(),
        };
        assert_eq!(kill_group(&g), Ok(1));
        let status = child.wait().expect("wait");
        assert_eq!(status.code(), Some(1));
        // Gone now: killing again fails.
        assert!(kill_group(&g).is_err());
    }
}
