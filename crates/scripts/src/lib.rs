//! User scripts directory → palette commands.
//!
//! Every `.ps1`, `.bat`, `.cmd`, `.lnk` and `.exe` in `config.scripts_dir`
//! becomes a root command (`script:<relative path>`); sub-folders become
//! folder items. Script headers may carry Raycast/Vicinae directives (see
//! [`meta`]) that set the title, icon, keywords, confirmation, arguments and
//! output mode. The format is documented in v1's `docs/scripts.md`.

pub mod exec;
pub mod items;
pub mod meta;
pub mod scan;
pub mod text;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use commandeer_core::{paths, Ctx, Item, Provider, Theme};

pub use exec::{capture, Invocation, Kind, Output};
pub use items::{item_id, root_items};
pub use meta::{parse_metadata, parse_refresh_time, Metadata, Mode};
pub use scan::{scan, Entry, Folder, Script};

/// Example written into a freshly created default scripts folder (v1's Windows starter).
pub const EXAMPLE_SCRIPT_NAME: &str = "current-time.ps1";
pub const EXAMPLE_SCRIPT: &str = "# @raycast.schemaVersion 1\n# @raycast.title Current Time\n# @raycast.description Show the current local date and time\n# @raycast.icon clock\n# @raycast.mode inline\n# @vicinae.refreshTime 1m\n# @vicinae.keywords [\"date\", \"time\", \"clock\"]\n\nGet-Date -Format 'ddd dd MMM · HH:mm'\n";

/// First run: if `dir` does not exist, create it and write the example script
/// (UTF-8 with BOM so Windows PowerShell reads the `·` correctly). Returns
/// whether anything was written. An existing folder is never touched.
pub fn seed_scripts_dir(dir: &Path) -> std::io::Result<bool> {
    if dir.exists() {
        return Ok(false);
    }
    std::fs::create_dir_all(dir)?;
    let mut bytes = b"\xEF\xBB\xBF".to_vec();
    bytes.extend_from_slice(EXAMPLE_SCRIPT.as_bytes());
    std::fs::write(dir.join(EXAMPLE_SCRIPT_NAME), bytes)?;
    Ok(true)
}

/// The configured scripts directory as a path (`/` accepted, `~`/`%VAR%` expanded).
pub fn scripts_dir(configured: &str) -> PathBuf {
    let configured = configured.trim();
    if configured.is_empty() {
        return paths::default_scripts_dir();
    }
    items::expand_path(configured, Path::new(""))
}

struct Cache {
    root: PathBuf,
    fingerprint: u64,
    /// Theme darkness the items were built for (only matters if `uses_icon_dark`).
    dark: bool,
    uses_icon_dark: bool,
    items: Vec<Item>,
}

/// The scripts provider. Scans lazily and caches: each `commands()` call only
/// lists directories (no file reads) and rebuilds when something changed.
pub struct ScriptsProvider {
    cache: Mutex<Option<Cache>>,
    seed_checked: AtomicBool,
    seed_default_dir: bool,
}

impl ScriptsProvider {
    pub fn new() -> Self {
        ScriptsProvider {
            cache: Mutex::new(None),
            seed_checked: AtomicBool::new(false),
            seed_default_dir: true,
        }
    }

    /// A provider that never creates the default scripts folder (tests, tools).
    pub fn without_seeding() -> Self {
        ScriptsProvider {
            seed_default_dir: false,
            ..ScriptsProvider::new()
        }
    }

    /// Items for `dir`, from cache when the tree is unchanged.
    pub fn items_for(&self, dir: &Path, theme: &str) -> Vec<Item> {
        let listing = scan::list(dir);
        let is_dark = || !Theme::by_name(theme).is_light;
        {
            let cache = self.cache.lock().unwrap();
            if let Some(c) = cache.as_ref() {
                if c.root == dir && c.fingerprint == listing.fingerprint && (!c.uses_icon_dark || c.dark == is_dark()) {
                    return c.items.clone();
                }
            }
        }
        let entries = scan::scan_listing(&listing);
        let uses_icon_dark = any_icon_dark(&entries);
        let dark = if uses_icon_dark { is_dark() } else { true };
        let items = items::root_items(&entries, dark);
        *self.cache.lock().unwrap() = Some(Cache {
            root: dir.to_path_buf(),
            fingerprint: listing.fingerprint,
            dark,
            uses_icon_dark,
            items: items.clone(),
        });
        items
    }
}

impl Default for ScriptsProvider {
    fn default() -> Self {
        ScriptsProvider::new()
    }
}

fn any_icon_dark(entries: &[Entry]) -> bool {
    entries.iter().any(|e| match e {
        Entry::Script(s) => s.meta.as_ref().is_some_and(|m| m.icon_dark.is_some()),
        Entry::Folder(f) => any_icon_dark(&f.children),
    })
}

impl Provider for ScriptsProvider {
    fn id(&self) -> &str {
        "scripts"
    }

    fn commands(&self, ctx: &Ctx) -> Vec<Item> {
        let cfg = ctx.config.get();
        let dir = scripts_dir(&cfg.scripts_dir);
        if self.seed_default_dir
            && !self.seed_checked.swap(true, Ordering::Relaxed)
            && dir == paths::default_scripts_dir()
        {
            if let Err(e) = seed_scripts_dir(&dir) {
                eprintln!("scripts: couldn't create {}: {e}", dir.display());
            }
        }
        self.items_for(&dir, &cfg.theme)
    }
}

/// Root provider listing the scripts in `config.scripts_dir`.
pub fn provider() -> Arc<dyn Provider> {
    Arc::new(ScriptsProvider::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_script_matches_v1_starter() {
        // Same bytes as v1's retired starter (length + FNV-1a fingerprint from v1 config.rs).
        fn fnv1a(bytes: &[u8]) -> u64 {
            bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
                (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3)
            })
        }
        assert_eq!(EXAMPLE_SCRIPT.len(), 274);
        assert_eq!(fnv1a(EXAMPLE_SCRIPT.as_bytes()), 0xcba3_1776_26b4_811c);
        let m = parse_metadata(EXAMPLE_SCRIPT).unwrap();
        assert_eq!(m.title.as_deref(), Some("Current Time"));
        assert_eq!(m.mode, Some(Mode::Inline));
        assert_eq!(m.refresh_seconds, Some(60));
        assert_eq!(m.icon.as_deref(), Some("clock"));
        assert_eq!(m.keywords, vec!["date", "time", "clock"]);
    }

    #[test]
    fn seeding_only_creates_missing_dirs() {
        let base = std::env::temp_dir().join(format!("commandeer-scripts-seed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("scripts");
        assert!(seed_scripts_dir(&dir).unwrap());
        let bytes = std::fs::read(dir.join(EXAMPLE_SCRIPT_NAME)).unwrap();
        assert!(bytes.starts_with(b"\xEF\xBB\xBF"));
        // Existing folder (even after the user deletes the example): untouched.
        std::fs::remove_file(dir.join(EXAMPLE_SCRIPT_NAME)).unwrap();
        assert!(!seed_scripts_dir(&dir).unwrap());
        assert!(!dir.join(EXAMPLE_SCRIPT_NAME).exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn scripts_dir_accepts_forward_slashes() {
        assert_eq!(
            scripts_dir("C:/dev/commandeer/commands"),
            PathBuf::from(r"C:\dev\commandeer\commands")
        );
        assert_eq!(scripts_dir("  "), paths::default_scripts_dir());
    }
}
