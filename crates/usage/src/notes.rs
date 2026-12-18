//! Notes: add, remove (with confirmation) and copy text notes.
//! Port of v1 `src/providers/notes.ts`; storage is `<data>\notes.json` with
//! v1's JSON shape (`[{"id","title","content"}]`, newest first).

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use commandeer_core::{Confirm, Ctx, FieldKind, FormField, FormValues, Item, Provider, Step, StepKind, StepResult};
use serde::{Deserialize, Serialize};

use crate::poll::write_atomic;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Note {
    pub id: String,
    pub title: String,
    pub content: String,
}

/// File-backed note storage (a path, so tests can use a temp dir).
#[derive(Clone)]
pub struct NoteStore {
    path: PathBuf,
}

/// Serialises read-modify-write cycles across worker threads.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

impl NoteStore {
    pub fn new(path: PathBuf) -> Self {
        NoteStore { path }
    }

    /// `%APPDATA%\Commandeer\notes.json`.
    pub fn default_store() -> Self {
        NoteStore::new(commandeer_core::paths::data_dir().join("notes.json"))
    }

    /// Missing file = no notes. A corrupt file is an error (so it is never overwritten).
    pub fn load(&self) -> Result<Vec<Note>, String> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("notes.json is invalid: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(format!("read notes: {e}")),
        }
    }

    pub fn save(&self, notes: &[Note]) -> Result<(), String> {
        write_atomic(&self.path, &notes).map_err(|e| format!("save notes: {e}"))
    }

    pub fn add(&self, title: &str, content: &str) -> Result<Note, String> {
        let _g = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.load()?;
        let note = Note {
            id: new_id(),
            title: title.to_string(),
            content: content.to_string(),
        };
        all.insert(0, note.clone());
        self.save(&all)?;
        Ok(note)
    }

    /// Returns the removed note, if it existed.
    pub fn remove(&self, id: &str) -> Result<Option<Note>, String> {
        let _g = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.load()?;
        let Some(pos) = all.iter().position(|n| n.id == id) else {
            return Ok(None);
        };
        let note = all.remove(pos);
        self.save(&all)?;
        Ok(Some(note))
    }

    /// One-time import: if this store has no file yet and a v1 `notes.json`
    /// exists, copy it over (validated). Returns how many notes were imported.
    pub fn import_v1_once(&self, candidates: &[PathBuf]) -> usize {
        let _g = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if self.path.exists() {
            return 0;
        }
        for src in candidates {
            let Ok(bytes) = std::fs::read(src) else { continue };
            let Ok(notes) = serde_json::from_slice::<Vec<Note>>(&bytes) else {
                continue;
            };
            if self.save(&notes).is_ok() {
                return notes.len();
            }
        }
        0
    }
}

/// v1's app data dirs: identifier `dev.commandeer` (current) and the older
/// `dev.commandeer.app` it migrated from.
pub fn v1_note_paths() -> Vec<PathBuf> {
    let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) else {
        return Vec::new();
    };
    ["dev.commandeer", "dev.commandeer.app"]
        .iter()
        .map(|d| appdata.join(d).join("notes.json"))
        .collect()
}

/// Random v4-style UUID (v1 used `crypto.randomUUID()`).
fn new_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let rand = |salt: u64| {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(salt);
        h.write_i64(crate::time::now_ms());
        h.finish()
    };
    let (a, b) = (rand(1), rand(2));
    let a = (a & 0xffff_ffff_ffff_0fff) | 0x4000; // version 4
    let b = (b & 0x3fff_ffff_ffff_ffff) | 0x8000_0000_0000_0000; // variant
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        a >> 32,
        (a >> 16) & 0xffff,
        a & 0xffff,
        b >> 48,
        b & 0xffff_ffff_ffff
    )
}

/// One-line plain-text preview: first 80 chars, newlines as spaces.
pub fn preview(content: &str) -> String {
    content
        .chars()
        .take(80)
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect()
}

const SECTION: &str = "Notes";

fn note_item(note: &Note) -> Item {
    let content = note.content.clone();
    let mut item = Item::new(format!("note:{}", note.id), note.title.clone())
        .sublabel(preview(&note.content))
        .named_icon("note")
        .section(SECTION)
        .search_only()
        .keywords([note.title.clone(), note.content.clone()])
        .action_label("Copy to clipboard")
        .action(move |ctx| match commandeer_core::shell::set_clipboard_text(&content) {
            Ok(()) => {
                ctx.success("Note copied");
                StepResult::Close
            }
            Err(e) => {
                ctx.error(format!("Copy failed: {e}"));
                StepResult::Stay
            }
        });
    // Notes are often markdown: the detail pane shows the full body.
    item.detail = Some(note.content.clone());
    item
}

fn add_note_step(store: NoteStore) -> Step {
    let field = |id: &str, label: &str, kind: FieldKind, placeholder: &str| FormField {
        id: id.into(),
        label: label.into(),
        kind,
        placeholder: placeholder.into(),
        description: None,
        default: String::new(),
        required: true,
    };
    Step::new(
        "note:add",
        "Add Note",
        StepKind::Form {
            fields: vec![
                field("title", "Title", FieldKind::Text, "Title..."),
                field(
                    "content",
                    "Note Text",
                    FieldKind::TextArea,
                    "Paste or type the note text...",
                ),
            ],
            submit_label: "Save Note".into(),
            on_submit: Arc::new(move |ctx: &Ctx, values: &FormValues| {
                let get = |k: &str| values.get(k).map(|s| s.trim().to_string()).unwrap_or_default();
                let (title, content) = (get("title"), get("content"));
                if title.is_empty() || content.is_empty() {
                    ctx.error(if title.is_empty() {
                        "Title is required"
                    } else {
                        "Note text is required"
                    });
                    return StepResult::Stay;
                }
                match store.add(&title, &content) {
                    Ok(_) => {
                        ctx.success("Note saved");
                        ctx.ui.reload();
                        StepResult::Pop
                    }
                    Err(e) => {
                        ctx.error(e);
                        StepResult::Stay
                    }
                }
            }),
        },
    )
    .icon(commandeer_core::Icon::named("plus"))
}

fn remove_note_step(store: NoteStore) -> Step {
    let loader = store.clone();
    Step::list(
        "note:remove",
        "Remove Note",
        Arc::new(move |_ctx: &Ctx| {
            let notes = loader.load()?;
            Ok(notes
                .iter()
                .map(|n| {
                    let store = loader.clone();
                    let id = n.id.clone();
                    Item::new(format!("note:remove:{}", n.id), n.title.clone())
                        .sublabel(preview(&n.content))
                        .named_icon("trash")
                        .action_label("Remove Note")
                        .confirm(Confirm {
                            title: format!("Delete \"{}\"?", n.title),
                            message: "This note cannot be recovered.".into(),
                            confirm_label: "Delete".into(),
                            destructive: true,
                        })
                        .action(move |ctx| match store.remove(&id) {
                            Ok(Some(_)) => {
                                ctx.success("Note deleted");
                                StepResult::Reload
                            }
                            Ok(None) => StepResult::Reload,
                            Err(e) => {
                                ctx.error(e);
                                StepResult::Stay
                            }
                        })
                })
                .collect())
        }),
    )
    .placeholder("Select a note to remove...")
    .icon(commandeer_core::Icon::named("trash"))
}

/// Root items: "Add Note", "Remove Note" (only when notes exist), one item per note.
pub fn note_commands(store: &NoteStore) -> Vec<Item> {
    let notes = store.load().unwrap_or_else(|e| {
        eprintln!("notes: {e}");
        Vec::new()
    });
    let mut items = Vec::with_capacity(notes.len() + 2);
    let add_store = store.clone();
    items.push(
        Item::new("note:add", "Add Note")
            .sublabel("Save a new text note")
            .named_icon("plus")
            .section(SECTION)
            .search_only()
            .keywords(["note", "add", "memo"])
            .action_label("Add Note")
            .opens(move |_| add_note_step(add_store.clone())),
    );
    if !notes.is_empty() {
        let rm_store = store.clone();
        items.push(
            Item::new("note:remove", "Remove Note")
                .sublabel("Delete a saved note")
                .named_icon("trash")
                .section(SECTION)
                .search_only()
                .keywords(["note", "remove", "delete"])
                .action_label("Open")
                .opens(move |_| remove_note_step(rm_store.clone())),
        );
    }
    items.extend(notes.iter().map(note_item));
    items
}

pub struct NotesProvider {
    store: NoteStore,
    import: OnceLock<()>,
}

impl Default for NotesProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl NotesProvider {
    pub fn new() -> Self {
        NotesProvider {
            store: NoteStore::default_store(),
            import: OnceLock::new(),
        }
    }
}

impl Provider for NotesProvider {
    fn id(&self) -> &str {
        "notes"
    }
    fn commands(&self, _ctx: &Ctx) -> Vec<Item> {
        self.import.get_or_init(|| {
            let n = self.store.import_v1_once(&v1_note_paths());
            if n > 0 {
                eprintln!("notes: imported {n} note(s) from Commandeer v1");
            }
        });
        note_commands(&self.store)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("commandeer-notes-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn storage_round_trip() {
        let dir = temp_dir("roundtrip");
        let store = NoteStore::new(dir.join("notes.json"));
        assert!(store.load().unwrap().is_empty());
        let a = store.add("First", "hello\nworld").unwrap();
        let b = store.add("Second", "# md").unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(a.id.len(), 36);
        let all = store.load().unwrap();
        assert_eq!(
            all.iter().map(|n| n.title.as_str()).collect::<Vec<_>>(),
            ["Second", "First"],
            "newest first"
        );
        // v1 JSON shape.
        let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("notes.json")).unwrap()).unwrap();
        assert_eq!(raw[0]["title"], "Second");
        assert_eq!(raw[1]["content"], "hello\nworld");
        assert!(raw[0]["id"].is_string());
        assert_eq!(store.remove(&a.id).unwrap().unwrap().title, "First");
        assert_eq!(store.remove(&a.id).unwrap(), None);
        assert_eq!(store.load().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_is_not_overwritten() {
        let dir = temp_dir("corrupt");
        std::fs::write(dir.join("notes.json"), b"{oops").unwrap();
        let store = NoteStore::new(dir.join("notes.json"));
        assert!(store.load().is_err());
        assert!(store.add("x", "y").is_err());
        assert_eq!(std::fs::read(dir.join("notes.json")).unwrap(), b"{oops");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn imports_v1_notes_once() {
        let dir = temp_dir("import");
        let v1 = dir.join("v1-notes.json");
        std::fs::write(&v1, r#"[{"id":"abc","title":"Old","content":"from v1"}]"#).unwrap();
        let store = NoteStore::new(dir.join("v2").join("notes.json"));
        assert_eq!(store.import_v1_once(&[dir.join("missing.json"), v1.clone()]), 1);
        assert_eq!(store.load().unwrap()[0].id, "abc");
        // Deleting everything must not trigger a re-import.
        store.remove("abc").unwrap();
        assert_eq!(store.import_v1_once(&[v1]), 0);
        assert!(store.load().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn items_match_v1() {
        let dir = temp_dir("items");
        let store = NoteStore::new(dir.join("notes.json"));
        let items = note_commands(&store);
        assert_eq!(items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["note:add"]);
        let n = store.add("Wifi", "line one\nline two").unwrap();
        let items = note_commands(&store);
        let ids: Vec<_> = items.iter().map(|i| i.id.clone()).collect();
        assert_eq!(
            ids,
            ["note:add".to_string(), "note:remove".into(), format!("note:{}", n.id)]
        );
        let note = &items[2];
        assert_eq!(note.sublabel.as_deref(), Some("line one line two"));
        assert_eq!(note.detail.as_deref(), Some("line one\nline two"));
        assert!(items
            .iter()
            .all(|i| i.search_only && i.section.as_deref() == Some("Notes")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
