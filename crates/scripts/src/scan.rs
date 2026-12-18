//! Discovering scripts on disk.
//!
//! [`list`] walks the directory tree reading only directory listings (names,
//! sizes, modification times — no file is opened) and yields a fingerprint;
//! [`scan_listing`] then reads script headers to build the [`Entry`] tree. The
//! provider re-runs the cheap listing on every palette open and only rescans
//! when the fingerprint changed.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::exec::Kind;
use crate::meta::{self, Metadata};

/// Sub-folder nesting limit (guards against junction loops).
pub const MAX_DEPTH: usize = 8;
/// Directory entries visited at most (guards against pointing the scripts dir at `C:\`).
pub const MAX_ENTRIES: usize = 20_000;

/// One raw directory entry.
#[derive(Clone, Debug)]
pub struct RawEntry {
    pub name: String,
    pub is_dir: bool,
    pub len: u64,
    pub modified: Option<SystemTime>,
    /// Contents, for directories.
    pub children: Vec<RawEntry>,
}

/// Result of the cheap walk.
#[derive(Clone, Debug)]
pub struct Listing {
    pub root: PathBuf,
    pub entries: Vec<RawEntry>,
    pub fingerprint: u64,
}

/// Walk `root` (names + metadata only) and fingerprint the tree.
pub fn list(root: &Path) -> Listing {
    let mut budget = MAX_ENTRIES;
    let entries = list_dir(root, 0, &mut budget);
    let mut h = DefaultHasher::new();
    root.hash(&mut h);
    hash_entries(&entries, &mut h);
    Listing {
        root: root.to_path_buf(),
        entries,
        fingerprint: h.finish(),
    }
}

fn list_dir(dir: &Path, depth: usize, budget: &mut usize) -> Vec<RawEntry> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let name = e.file_name().to_string_lossy().into_owned();
        // On Windows `DirEntry::metadata` comes from the directory listing itself (no extra open).
        let Ok(md) = e.metadata() else { continue };
        let is_dir = md.is_dir() || (md.file_type().is_symlink() && e.path().is_dir());
        let children = if is_dir {
            if depth + 1 >= MAX_DEPTH || name.starts_with('.') {
                continue;
            }
            list_dir(&e.path(), depth + 1, budget)
        } else {
            Vec::new()
        };
        out.push(RawEntry {
            name,
            is_dir,
            len: md.len(),
            modified: md.modified().ok(),
            children,
        });
    }
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.name.cmp(&b.name))
    });
    out
}

fn hash_entries(entries: &[RawEntry], h: &mut DefaultHasher) {
    entries.len().hash(h);
    for e in entries {
        e.name.hash(h);
        e.is_dir.hash(h);
        if !e.is_dir {
            e.len.hash(h);
        }
        // Directory mtimes are not hashed: adds/removes show up in `children`
        // and NTFS bumps them on unrelated changes inside.
        if !e.is_dir {
            e.modified.hash(h);
        }
        hash_entries(&e.children, h);
    }
}

/// A runnable script.
#[derive(Clone, Debug)]
pub struct Script {
    /// Path relative to the scripts dir, `/`-separated (`Games/Arena.bat`). Basis of the item id.
    pub rel: String,
    pub path: PathBuf,
    /// File stem (`Arena`), used when there is no `title` directive.
    pub name: String,
    pub kind: Kind,
    /// Sibling `<stem>.png`, if any.
    pub png: Option<PathBuf>,
    /// Header directives (never read for `.lnk` / `.exe`).
    pub meta: Option<Metadata>,
}

/// A sub-folder that contains at least one script (at any depth).
#[derive(Clone, Debug)]
pub struct Folder {
    pub rel: String,
    pub path: PathBuf,
    pub name: String,
    /// `<FolderName>.png` next to the folder, if any.
    pub png: Option<PathBuf>,
    pub children: Vec<Entry>,
}

// Few entries, built once per change: boxing would only add noise.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum Entry {
    Script(Script),
    Folder(Folder),
}

impl Entry {
    pub fn rel(&self) -> &str {
        match self {
            Entry::Script(s) => &s.rel,
            Entry::Folder(f) => &f.rel,
        }
    }
}

/// Scan `dir`: scripts first, then folders (as v1), each sorted by name.
pub fn scan(dir: &Path) -> Vec<Entry> {
    scan_listing(&list(dir))
}

/// Build the entry tree from a [`Listing`], reading script headers.
pub fn scan_listing(listing: &Listing) -> Vec<Entry> {
    build(&listing.root, "", &listing.entries)
}

fn build(dir: &Path, rel_prefix: &str, entries: &[RawEntry]) -> Vec<Entry> {
    let has_png = |stem: &str| -> Option<PathBuf> {
        let want = format!("{stem}.png");
        entries
            .iter()
            .find(|e| !e.is_dir && e.name.eq_ignore_ascii_case(&want))
            .map(|e| dir.join(&e.name))
    };
    let mut scripts = Vec::new();
    let mut folders = Vec::new();
    for e in entries {
        let path = dir.join(&e.name);
        let rel = format!("{rel_prefix}{}", e.name);
        if e.is_dir {
            let children = build(&path, &format!("{rel}/"), &e.children);
            if children.is_empty() {
                continue;
            }
            folders.push(Entry::Folder(Folder {
                rel,
                png: has_png(&e.name),
                name: e.name.clone(),
                path,
                children,
            }));
            continue;
        }
        let Some(kind) = Kind::from_path(&path) else { continue };
        let name = Path::new(&e.name)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| e.name.clone());
        let meta = if kind == Kind::Shell {
            None
        } else {
            meta::read_metadata(&path)
        };
        scripts.push(Entry::Script(Script {
            rel,
            png: has_png(&name),
            name,
            path,
            kind,
            meta,
        }));
    }
    scripts.extend(folders);
    scripts
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "commandeer-scripts-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn scans_tree_with_icons_and_metadata() {
        let d = temp_dir("scan");
        std::fs::write(d.join("b.ps1"), "# @raycast.title Bee\n").unwrap();
        std::fs::write(d.join("A.bat"), "@echo off\n").unwrap();
        std::fs::write(d.join("A.png"), b"png").unwrap();
        std::fs::write(d.join("notes.txt"), "ignored").unwrap();
        std::fs::create_dir_all(d.join("Games/Deep")).unwrap();
        std::fs::write(d.join("Games.png"), b"png").unwrap();
        std::fs::write(d.join("Games/run.cmd"), "").unwrap();
        std::fs::write(d.join("Games/Deep/x.exe"), "").unwrap();
        std::fs::create_dir_all(d.join("empty/also-empty")).unwrap();
        std::fs::create_dir_all(d.join(".git")).unwrap();
        std::fs::write(d.join(".git/hook.ps1"), "").unwrap();

        let entries = scan(&d);
        let rels: Vec<&str> = entries.iter().map(Entry::rel).collect();
        assert_eq!(rels, vec!["A.bat", "b.ps1", "Games"]);
        let Entry::Script(a) = &entries[0] else { panic!() };
        assert_eq!(a.name, "A");
        assert_eq!(a.kind, Kind::Batch);
        assert_eq!(a.png.as_deref(), Some(d.join("A.png").as_path()));
        assert!(a.meta.is_none());
        let Entry::Script(b) = &entries[1] else { panic!() };
        assert_eq!(b.meta.as_ref().unwrap().title.as_deref(), Some("Bee"));
        let Entry::Folder(g) = &entries[2] else { panic!() };
        assert_eq!(g.png.as_deref(), Some(d.join("Games.png").as_path()));
        let rels: Vec<&str> = g.children.iter().map(Entry::rel).collect();
        assert_eq!(rels, vec!["Games/run.cmd", "Games/Deep"]);
        let Entry::Folder(deep) = &g.children[1] else { panic!() };
        assert_eq!(deep.children[0].rel(), "Games/Deep/x.exe");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn fingerprint_tracks_changes() {
        let d = temp_dir("fp");
        std::fs::write(d.join("a.ps1"), "one").unwrap();
        let f1 = list(&d).fingerprint;
        assert_eq!(f1, list(&d).fingerprint, "stable without changes");
        // Content change (size differs).
        std::fs::write(d.join("a.ps1"), "one two").unwrap();
        let f2 = list(&d).fingerprint;
        assert_ne!(f1, f2);
        // New file in a sub-folder.
        std::fs::create_dir(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/b.bat"), "").unwrap();
        let f3 = list(&d).fingerprint;
        assert_ne!(f2, f3);
        // Rename.
        std::fs::rename(d.join("sub/b.bat"), d.join("sub/c.bat")).unwrap();
        assert_ne!(f3, list(&d).fingerprint);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn missing_dir_is_empty() {
        let d = std::env::temp_dir().join("commandeer-scripts-definitely-missing-dir");
        assert!(scan(&d).is_empty());
    }
}
