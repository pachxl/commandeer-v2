//! Output file naming (v1: `Screenshot-YYYY-MM-DD-HHMMSS.png`, same-second
//! captures get `-2`, `-3`, …).

use std::fs::File;
use std::path::{Path, PathBuf};

/// `YYYY-MM-DD-HHMMSS`, v1's `%Y-%m-%d-%H%M%S`.
pub fn timestamp(year: u16, month: u16, day: u16, hour: u16, minute: u16, second: u16) -> String {
    format!("{year:04}-{month:02}-{day:02}-{hour:02}{minute:02}{second:02}")
}

/// The current local time formatted with [`timestamp`].
pub fn local_timestamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    timestamp(t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// Atomically reserve an output file for `timestamp` in `dir` (create-new, so
/// concurrent callers can't race each other onto the same name).
pub fn reserve_file(dir: &Path, timestamp: &str) -> std::io::Result<(PathBuf, File)> {
    let stem = format!("Screenshot-{timestamp}");
    let mut sequence = 1u32;
    loop {
        let name = if sequence == 1 {
            format!("{stem}.png")
        } else {
            format!("{stem}-{sequence}.png")
        };
        let path = dir.join(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && sequence < 10_000 => {
                sequence += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn timestamp_matches_v1_format() {
        assert_eq!(timestamp(2026, 8, 7, 9, 5, 3), "2026-08-07-090503");
        assert_eq!(timestamp(2026, 12, 18, 23, 59, 59), "2026-12-18-235959");
    }

    #[test]
    fn local_timestamp_is_well_formed() {
        let t = local_timestamp();
        assert_eq!(t.len(), 17);
        assert_eq!(&t[4..5], "-");
        assert!(t.chars().filter(|c| c.is_ascii_digit()).count() == 14);
    }

    #[test]
    fn same_second_captures_get_suffixes() {
        let dir = std::env::temp_dir().join(format!(
            "commandeer-screenshot-naming-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ts = "2026-08-07-123456";
        let (p1, mut f1) = reserve_file(&dir, ts).unwrap();
        f1.write_all(b"first").unwrap();
        let (p2, mut f2) = reserve_file(&dir, ts).unwrap();
        f2.write_all(b"second").unwrap();
        let (p3, _) = reserve_file(&dir, ts).unwrap();
        drop((f1, f2));
        assert_eq!(p1.file_name().unwrap(), "Screenshot-2026-08-07-123456.png");
        assert_eq!(p2.file_name().unwrap(), "Screenshot-2026-08-07-123456-2.png");
        assert_eq!(p3.file_name().unwrap(), "Screenshot-2026-08-07-123456-3.png");
        assert_eq!(std::fs::read(&p1).unwrap(), b"first");
        assert_eq!(std::fs::read(&p2).unwrap(), b"second");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
