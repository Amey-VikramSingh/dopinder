//! Notes: a small personal notebook saved as JSON in the data folder.
//!
//! Phase 1 keeps it simple: one `notes.json` file. Phase 2 moves memory to
//! SQLite with search; these tools keep the same names so the model won't
//! notice the change.

use std::{
    fs, io,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
};

use async_trait::async_trait;
use chrono::Local;
use engine_core::{RiskLevel, Tool, ToolContext, ToolError, parse_args};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::util::lenient_u64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub id: u64,
    pub text: String,
    pub created_at: String,
}

impl Note {
    fn line(&self) -> String {
        format!("#{} ({}): {}", self.id, self.created_at, self.text)
    }
}

/// Loads notes once and writes the whole file on every change. Fine for
/// thousands of notes.
pub struct NoteStore {
    path: PathBuf,
    notes: Mutex<Vec<Note>>,
}

impl NoteStore {
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let notes = match fs::read_to_string(&path) {
            Ok(text) if text.trim().is_empty() => Vec::new(),
            Ok(text) => serde_json::from_str(&text).map_err(|err| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{} is not valid notes JSON: {err}", path.display()),
                )
            })?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(err) => return Err(err),
        };
        Ok(Self {
            path,
            notes: Mutex::new(notes),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Note>> {
        self.notes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Write to a temporary file, then rename it over the real one, so a
    /// crash mid-write can never leave a half-written notes file.
    fn save(&self, notes: &[Note]) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temp = self.path.with_extension("json.tmp");
        fs::write(&temp, serde_json::to_string_pretty(notes)?)?;
        fs::rename(&temp, &self.path)
    }

    pub fn add(&self, text: &str) -> io::Result<Note> {
        let mut notes = self.lock();
        let note = Note {
            id: notes.iter().map(|note| note.id).max().unwrap_or(0) + 1,
            text: text.trim().to_string(),
            created_at: Local::now().format("%Y-%m-%d %H:%M").to_string(),
        };
        notes.push(note.clone());
        if let Err(err) = self.save(&notes) {
            notes.pop();
            return Err(err);
        }
        Ok(note)
    }

    pub fn list(&self) -> Vec<Note> {
        self.lock().clone()
    }

    pub fn get(&self, id: u64) -> Option<Note> {
        self.lock().iter().find(|note| note.id == id).cloned()
    }

    /// Notes containing every word of `query` (case-insensitive).
    pub fn search(&self, query: &str) -> Vec<Note> {
        let words: Vec<String> = query
            .to_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();
        self.lock()
            .iter()
            .filter(|note| {
                let text = note.text.to_lowercase();
                words.iter().all(|word| text.contains(word.as_str()))
            })
            .cloned()
            .collect()
    }

    pub fn delete(&self, id: u64) -> io::Result<Option<Note>> {
        let mut notes = self.lock();
        let Some(position) = notes.iter().position(|note| note.id == id) else {
            return Ok(None);
        };
        let removed = notes.remove(position);
        if let Err(err) = self.save(&notes) {
            notes.insert(position, removed);
            return Err(err);
        }
        Ok(Some(removed))
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub struct AddNoteTool(pub Arc<NoteStore>);
pub struct ListNotesTool(pub Arc<NoteStore>);
pub struct SearchNotesTool(pub Arc<NoteStore>);
pub struct DeleteNoteTool(pub Arc<NoteStore>);

#[derive(Deserialize)]
struct TextArgs {
    text: String,
}

#[derive(Deserialize)]
struct QueryArgs {
    query: String,
}

#[derive(Deserialize)]
struct ListArgs {
    #[serde(default, deserialize_with = "lenient_u64")]
    limit: Option<u64>,
}

#[derive(Deserialize)]
struct IdArgs {
    #[serde(default, deserialize_with = "lenient_u64")]
    id: Option<u64>,
}

#[async_trait]
impl Tool for AddNoteTool {
    fn name(&self) -> &str {
        "add_note"
    }

    fn description(&self) -> &str {
        "Save a note for the user (a thought, a to-do, something to remember). \
         Use when the user says 'note', 'note down', 'remember that' or 'write down'."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": { "type": "string", "description": "The note, in the user's words." }
            },
            "required": ["text"]
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, args: &Value) -> String {
        format!("add note: {}", args["text"].as_str().unwrap_or("?"))
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: TextArgs = parse_args(args)?;
        if args.text.trim().is_empty() {
            return Err(ToolError::InvalidArgs("the note is empty".into()));
        }
        let note = self.0.add(&args.text)?;
        Ok(format!("Saved note {}", note.line()))
    }
}

#[async_trait]
impl Tool for ListNotesTool {
    fn name(&self) -> &str {
        "list_notes"
    }

    fn description(&self) -> &str {
        "List the user's saved notes, newest first."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "limit": { "type": "integer", "description": "How many notes to show (default 20)." }
            }
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: ListArgs = parse_args(args)?;
        let limit = args.limit.unwrap_or(20).clamp(1, 200) as usize;
        let notes = self.0.list();
        if notes.is_empty() {
            return Ok("There are no notes yet.".into());
        }
        let mut lines = vec![format!("{} note(s), newest first:", notes.len())];
        lines.extend(notes.iter().rev().take(limit).map(Note::line));
        Ok(lines.join("\n"))
    }
}

#[async_trait]
impl Tool for SearchNotesTool {
    fn name(&self) -> &str {
        "search_notes"
    }

    fn description(&self) -> &str {
        "Find the user's notes that contain certain words."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Words to look for." }
            },
            "required": ["query"]
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: QueryArgs = parse_args(args)?;
        let found = self.0.search(&args.query);
        if found.is_empty() {
            return Ok(format!("No notes contain '{}'.", args.query));
        }
        let mut lines = vec![format!("{} matching note(s):", found.len())];
        lines.extend(found.iter().rev().map(Note::line));
        Ok(lines.join("\n"))
    }
}

#[async_trait]
impl Tool for DeleteNoteTool {
    fn name(&self) -> &str {
        "delete_note"
    }

    fn description(&self) -> &str {
        "Delete one note by its number (the #id shown by list_notes or search_notes)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer", "description": "The note's number." }
            },
            "required": ["id"]
        })
    }

    /// Deleting can't be undone.
    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Dangerous
    }

    fn describe_call(&self, args: &Value) -> String {
        let id = args["id"].as_u64().or_else(|| {
            args["id"]
                .as_str()
                .and_then(|text| text.trim().parse().ok())
        });
        match id.and_then(|id| self.0.get(id)) {
            Some(note) => format!("delete note {}", note.line()),
            None => format!("delete note {}", args["id"]),
        }
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: IdArgs = parse_args(args)?;
        let id = args
            .id
            .ok_or_else(|| ToolError::InvalidArgs("missing note id".into()))?;
        match self.0.delete(id)? {
            Some(note) => Ok(format!("Deleted note {}", note.line())),
            None => Ok(format!("There is no note #{id}.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.json");

        let store = NoteStore::open(&path).unwrap();
        store.add("buy milk").unwrap();
        store.add("call Rahul about the robotics fest").unwrap();
        drop(store);

        let reopened = NoteStore::open(&path).unwrap();
        assert_eq!(reopened.list().len(), 2);
        assert_eq!(reopened.search("RAHUL robotics").len(), 1);
        assert_eq!(reopened.search("eggs").len(), 0);
    }

    #[test]
    fn delete_removes_only_that_note() {
        let dir = tempfile::tempdir().unwrap();
        let store = NoteStore::open(dir.path().join("notes.json")).unwrap();
        let first = store.add("one").unwrap();
        store.add("two").unwrap();

        assert_eq!(store.delete(first.id).unwrap().unwrap().text, "one");
        assert!(store.delete(first.id).unwrap().is_none());
        assert_eq!(store.list().len(), 1);
    }

    #[tokio::test]
    async fn tools_work_together() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(NoteStore::open(dir.path().join("notes.json")).unwrap());
        let ctx = ToolContext {
            data_dir: dir.path().to_path_buf(),
        };

        AddNoteTool(store.clone())
            .run(json!({"text": "buy milk"}), &ctx)
            .await
            .unwrap();
        let listed = ListNotesTool(store.clone())
            .run(json!({}), &ctx)
            .await
            .unwrap();
        assert!(listed.contains("buy milk"));

        let delete = DeleteNoteTool(store.clone());
        assert!(delete.describe_call(&json!({"id": 1})).contains("buy milk"));
        assert_eq!(delete.risk(&json!({"id": 1})), RiskLevel::Dangerous);
        delete.run(json!({"id": "1"}), &ctx).await.unwrap();
        assert!(store.list().is_empty());
    }
}
