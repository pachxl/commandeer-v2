//! Plain-text log at `%LOCALAPPDATA%\CommandeerCache\commandeer.log`.
//!
//! Size-capped: when the file passes [`MAX_BYTES`] it is rotated to
//! `commandeer.old.log` (one generation kept). When the process has no stderr
//! (the normal GUI launch) stderr is pointed at the log too, so the feature
//! crates' `eprintln!` diagnostics end up there. A panic hook logs panics
//! (with location and thread) before the default hook runs.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::sync::Mutex;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Console::{GetStdHandle, SetStdHandle, STD_ERROR_HANDLE};
use windows::Win32::System::SystemInformation::GetLocalTime;

const MAX_BYTES: u64 = 1024 * 1024;

struct Sink {
    file: File,
    /// Whether stderr was redirected to the log (and must follow rotations).
    owns_stderr: bool,
}

static SINK: Mutex<Option<Sink>> = Mutex::new(None);

pub fn log_path() -> PathBuf {
    commandeer_core::paths::cache_dir().join("commandeer.log")
}

fn old_path() -> PathBuf {
    commandeer_core::paths::cache_dir().join("commandeer.old.log")
}

fn open() -> Option<File> {
    OpenOptions::new().create(true).append(true).open(log_path()).ok()
}

/// Open the log, redirect a missing stderr into it and install the panic hook.
pub fn init() {
    rotate_if_big();
    let Some(file) = open() else { return };
    let owns_stderr = unsafe {
        match GetStdHandle(STD_ERROR_HANDLE) {
            Ok(h) if !h.is_invalid() && !h.0.is_null() => false,
            _ => SetStdHandle(STD_ERROR_HANDLE, HANDLE(file.as_raw_handle())).is_ok(),
        }
    };
    *SINK.lock().unwrap_or_else(|e| e.into_inner()) = Some(Sink { file, owns_stderr });

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "<non-string panic>".into());
        write(&format!("PANIC in thread '{name}' at {location}: {payload}"));
        default_hook(info);
    }));
}

fn rotate_if_big() {
    let path = log_path();
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = std::fs::remove_file(old_path());
        let _ = std::fs::rename(&path, old_path());
    }
}

pub fn timestamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

/// Append one line (thread-safe). Never panics.
pub fn write(message: &str) {
    let line = format!("{} {message}\r\n", timestamp());
    let mut guard = SINK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(sink) = guard.as_mut() else {
        // Not initialised (tests): stderr only.
        eprint!("{line}");
        return;
    };
    if sink.file.metadata().is_ok_and(|m| m.len() > MAX_BYTES) {
        // Std opens files with FILE_SHARE_DELETE, so the open log can be renamed.
        rotate_if_big();
        if let Some(file) = open() {
            if sink.owns_stderr {
                unsafe {
                    let _ = SetStdHandle(STD_ERROR_HANDLE, HANDLE(file.as_raw_handle()));
                }
            }
            sink.file = file;
        }
    }
    let _ = sink.file.write_all(line.as_bytes());
}

/// `log!("format {}", args)` — append a line to the log.
macro_rules! log {
    ($($arg:tt)*) => {
        $crate::log::write(&format!($($arg)*))
    };
}
pub(crate) use log;
