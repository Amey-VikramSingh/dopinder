//! File tools: find, read, open, move and copy files.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::SystemTime,
};

use async_trait::async_trait;
use engine_core::{RiskLevel, Tool, ToolContext, ToolError, parse_args};
use serde::Deserialize;
use serde_json::{Value, json};
use walkdir::{DirEntry, WalkDir};

use crate::util::{human_size, lenient_u64, open_with_default_app, resolve_path, truncate_chars};

/// The user's usual folders: Desktop, Documents, Downloads, Pictures, Music, Videos.
pub fn default_search_roots() -> Vec<PathBuf> {
    [
        dirs::desktop_dir(),
        dirs::document_dir(),
        dirs::download_dir(),
        dirs::picture_dir(),
        dirs::audio_dir(),
        dirs::video_dir(),
    ]
    .into_iter()
    .flatten()
    .filter(|dir| dir.is_dir())
    .collect()
}

// ---------------------------------------------------------------------------
// find_files
// ---------------------------------------------------------------------------

/// Stop after looking at this many entries, so a search never takes minutes.
const MAX_SCANNED: usize = 300_000;
/// Folders that are never worth searching (code dependencies, caches...).
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "__pycache__",
    "venv",
    "site-packages",
    "appdata",
    "$recycle.bin",
    "system volume information",
];

pub struct FindFilesTool {
    roots: Vec<PathBuf>,
}

impl FindFilesTool {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self { roots }
    }
}

#[derive(Deserialize)]
struct FindArgs {
    #[serde(default)]
    query: String,
    #[serde(default)]
    extension: Option<String>,
    #[serde(default)]
    folder: Option<String>,
    #[serde(default, deserialize_with = "lenient_u64")]
    max_results: Option<u64>,
}

struct Query {
    words: Vec<String>,
    extension: Option<String>,
}

struct FileMatch {
    path: PathBuf,
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
}

struct SearchOutcome {
    matches: Vec<FileMatch>,
    stopped_early: bool,
}

#[async_trait]
impl Tool for FindFilesTool {
    fn name(&self) -> &str {
        "find_files"
    }

    fn description(&self) -> &str {
        "Search the user's folders for files or folders by name and/or extension. \
         Returns full paths, newest first. Use this before read_file or open_file \
         when you don't know the exact path."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Words that should appear in the name, e.g. 'resume' or 'tax 2025'. Can be empty if extension is given."
                },
                "extension": {
                    "type": "string",
                    "description": "Only files with this extension, e.g. 'pdf', 'docx', 'mp3'."
                },
                "folder": {
                    "type": "string",
                    "description": "Search only inside this folder (full path). Leave out to search Desktop, Documents, Downloads, Pictures, Music and Videos."
                },
                "max_results": {
                    "type": "integer",
                    "description": "How many results to return (default 15, max 50)."
                }
            }
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, args: &Value) -> String {
        let query = args["query"].as_str().unwrap_or("");
        match args["extension"].as_str() {
            Some(ext) if !ext.is_empty() => format!("find files '{query}' (.{ext})"),
            _ => format!("find files '{query}'"),
        }
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: FindArgs = parse_args(args)?;
        let words: Vec<String> = args
            .query
            .to_lowercase()
            .split_whitespace()
            .map(str::to_string)
            .collect();
        let extension = args
            .extension
            .map(|ext| ext.trim().trim_start_matches('.').to_lowercase())
            .filter(|ext| !ext.is_empty());
        if words.is_empty() && extension.is_none() {
            return Err(ToolError::InvalidArgs(
                "give a query, an extension, or both".into(),
            ));
        }

        let roots = match args.folder.as_deref().map(str::trim) {
            Some(folder) if !folder.is_empty() => {
                let path = resolve_path(folder);
                if !path.is_dir() {
                    return Err(ToolError::Failed(format!(
                        "folder not found: {}",
                        path.display()
                    )));
                }
                vec![path]
            }
            _ => self.roots.clone(),
        };
        if roots.is_empty() {
            return Err(ToolError::Failed(
                "no folders to search; set tools.search_roots in the config".into(),
            ));
        }
        let limit = args.max_results.unwrap_or(15).clamp(1, 50) as usize;

        let query = Query {
            words: words.clone(),
            extension: extension.clone(),
        };
        let search_roots = roots.clone();
        let outcome = tokio::task::spawn_blocking(move || search(&search_roots, &query))
            .await
            .map_err(|err| ToolError::Failed(err.to_string()))?;

        Ok(format_matches(
            outcome,
            limit,
            &words,
            extension.as_deref(),
            &roots,
        ))
    }
}

fn should_skip(entry: &DirEntry) -> bool {
    if entry.depth() == 0 {
        return false; // never skip the folder we were asked to search
    }
    let name = entry.file_name().to_string_lossy().to_lowercase();
    name.starts_with('.') || (entry.file_type().is_dir() && SKIP_DIRS.contains(&name.as_str()))
}

fn search(roots: &[PathBuf], query: &Query) -> SearchOutcome {
    let mut matches = Vec::new();
    let mut scanned = 0usize;
    let mut stopped_early = false;

    'roots: for root in roots {
        let walker = WalkDir::new(root)
            .max_depth(12)
            .into_iter()
            .filter_entry(|entry| !should_skip(entry));
        for entry in walker.filter_map(Result::ok) {
            scanned += 1;
            if scanned > MAX_SCANNED {
                stopped_early = true;
                break 'roots;
            }
            if entry.depth() == 0 {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if !query.words.iter().all(|word| name.contains(word.as_str())) {
                continue;
            }
            let is_dir = entry.file_type().is_dir();
            if let Some(wanted) = &query.extension {
                let extension = entry
                    .path()
                    .extension()
                    .map(|ext| ext.to_string_lossy().to_lowercase());
                if is_dir || extension.as_deref() != Some(wanted.as_str()) {
                    continue;
                }
            }
            let metadata = entry.metadata().ok();
            matches.push(FileMatch {
                path: entry.into_path(),
                is_dir,
                size: metadata.as_ref().map(|m| m.len()).unwrap_or(0),
                modified: metadata.as_ref().and_then(|m| m.modified().ok()),
            });
        }
    }

    // Newest first: the file you want is usually the one you touched recently.
    matches.sort_by_key(|m| std::cmp::Reverse(m.modified));
    SearchOutcome {
        matches,
        stopped_early,
    }
}

fn format_matches(
    outcome: SearchOutcome,
    limit: usize,
    words: &[String],
    extension: Option<&str>,
    roots: &[PathBuf],
) -> String {
    let searched = roots
        .iter()
        .map(|root| root.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    if outcome.matches.is_empty() {
        let what = match extension {
            Some(ext) => format!("'{}' (.{ext})", words.join(" ")),
            None => format!("'{}'", words.join(" ")),
        };
        return format!(
            "Nothing matched {what}. Searched: {searched}. Try other words, or give a folder."
        );
    }

    let total = outcome.matches.len();
    let mut lines = vec![format!(
        "Found {total} match{} (showing up to {limit}, newest first):",
        if total == 1 { "" } else { "es" }
    )];
    for (index, item) in outcome.matches.iter().take(limit).enumerate() {
        let modified = item
            .modified
            .map(|time| {
                let local: chrono::DateTime<chrono::Local> = time.into();
                local.format("%Y-%m-%d %H:%M").to_string()
            })
            .unwrap_or_else(|| "unknown date".into());
        if item.is_dir {
            lines.push(format!(
                "{}. [folder] {} (modified {modified})",
                index + 1,
                item.path.display()
            ));
        } else {
            lines.push(format!(
                "{}. {} ({}, modified {modified})",
                index + 1,
                item.path.display(),
                human_size(item.size)
            ));
        }
    }
    if outcome.stopped_early {
        lines.push(format!(
            "(Stopped after checking {MAX_SCANNED} items; give a folder to search deeper.)"
        ));
    }
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// read_file
// ---------------------------------------------------------------------------

/// Formats that need a special reader (planned for later phases).
const NOT_TEXT: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "zip", "rar", "7z", "exe", "dll", "msi",
    "iso", "png", "jpg", "jpeg", "gif", "bmp", "webp", "mp3", "wav", "flac", "mp4", "mkv", "avi",
    "mov",
];
const MAX_READ_BYTES: u64 = 4 * 1024 * 1024;

pub struct ReadFileTool;

#[derive(Deserialize)]
struct ReadArgs {
    path: String,
    #[serde(default, deserialize_with = "lenient_u64")]
    max_chars: Option<u64>,
}

#[async_trait]
impl Tool for ReadFileTool {
    fn name(&self) -> &str {
        "read_file"
    }

    fn description(&self) -> &str {
        "Read the text content of a file (txt, md, csv, json, code, logs...). \
         Needs the full path; use find_files first if you don't know it."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Full path of the file." },
                "max_chars": { "type": "integer", "description": "How many characters to return (default 8000)." }
            },
            "required": ["path"]
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, args: &Value) -> String {
        format!("read {}", args["path"].as_str().unwrap_or("?"))
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: ReadArgs = parse_args(args)?;
        let path = resolve_path(&args.path);
        let max_chars = args.max_chars.unwrap_or(8000).clamp(200, 50_000) as usize;

        let metadata = fs::metadata(&path)
            .map_err(|err| ToolError::Failed(format!("can't open {}: {err}", path.display())))?;
        if metadata.is_dir() {
            return Err(ToolError::Failed(format!(
                "{} is a folder; use find_files to see what's inside",
                path.display()
            )));
        }
        let extension = path
            .extension()
            .map(|ext| ext.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if NOT_TEXT.contains(&extension.as_str()) {
            return Err(ToolError::Failed(format!(
                ".{extension} files can't be read as text yet. Use open_file to open it instead."
            )));
        }

        let read_path = path.clone();
        let bytes = tokio::task::spawn_blocking(move || read_start(&read_path))
            .await
            .map_err(|err| ToolError::Failed(err.to_string()))??;
        let text = decode_text(&bytes).ok_or_else(|| {
            ToolError::Failed(format!("{} looks like a binary file", path.display()))
        })?;

        let total = text.chars().count();
        let mut output = format!("Contents of {}:\n\n", path.display());
        output.push_str(&truncate_chars(&text, max_chars));
        if total > max_chars || metadata.len() > MAX_READ_BYTES {
            output.push_str(&format!(
                "\n\n[Showing the first {max_chars} characters; the file is longer.]"
            ));
        }
        Ok(output)
    }
}

fn read_start(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_READ_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// UTF-8 (with or without BOM) or UTF-16 (Notepad's "Unicode"). Returns
/// `None` for binary data.
fn decode_text(bytes: &[u8]) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return Some(String::from_utf16_lossy(&units));
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let sample = &bytes[..bytes.len().min(8192)];
    if sample.contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(bytes).into_owned())
}

// ---------------------------------------------------------------------------
// open_file
// ---------------------------------------------------------------------------

pub struct OpenFileTool;

#[derive(Deserialize)]
struct PathArgs {
    path: String,
}

#[async_trait]
impl Tool for OpenFileTool {
    fn name(&self) -> &str {
        "open_file"
    }

    fn description(&self) -> &str {
        "Open a file or folder with its default app (a PDF in the PDF viewer, a folder \
         in File Explorer...). Needs the full path; use find_files first if you don't know it."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Full path of the file or folder." }
            },
            "required": ["path"]
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, args: &Value) -> String {
        format!("open {}", args["path"].as_str().unwrap_or("?"))
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: PathArgs = parse_args(args)?;
        let path = resolve_path(&args.path);
        if !path.exists() {
            return Err(ToolError::Failed(format!(
                "{} does not exist; use find_files to locate it",
                path.display()
            )));
        }
        open_with_default_app(&path.to_string_lossy())?;
        Ok(format!("Opened {}.", path.display()))
    }
}

// ---------------------------------------------------------------------------
// move_file and copy_file
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct FromToArgs {
    from: String,
    to: String,
}

const FROM_TO_SCHEMA_NOTE: &str =
    "If 'to' is an existing folder, the item keeps its name inside that folder.";

/// Work out the final destination and refuse to overwrite anything.
fn destination(from: &Path, to_input: &str) -> Result<PathBuf, ToolError> {
    if !from.exists() {
        return Err(ToolError::Failed(format!(
            "{} does not exist",
            from.display()
        )));
    }
    let mut to = resolve_path(to_input);
    if to.is_dir() {
        let name = from
            .file_name()
            .ok_or_else(|| ToolError::Failed("the source has no file name".into()))?;
        to = to.join(name);
    }
    if to.exists() {
        return Err(ToolError::Failed(format!(
            "{} already exists; I won't overwrite it. Choose another name.",
            to.display()
        )));
    }
    match to.parent() {
        Some(parent) if !parent.as_os_str().is_empty() && !parent.is_dir() => Err(
            ToolError::Failed(format!("the folder {} does not exist", parent.display())),
        ),
        _ => Ok(to),
    }
}

fn from_to_summary(verb: &str, args: &Value) -> String {
    format!(
        "{verb} {} -> {}",
        args["from"].as_str().unwrap_or("?"),
        args["to"].as_str().unwrap_or("?")
    )
}

pub struct MoveFileTool;

#[async_trait]
impl Tool for MoveFileTool {
    fn name(&self) -> &str {
        "move_file"
    }

    fn description(&self) -> &str {
        "Move or rename a file or folder. Never overwrites an existing file."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "from": { "type": "string", "description": "Full path of the file or folder to move." },
                "to": { "type": "string", "description": format!("New full path, or a folder to move it into. {FROM_TO_SCHEMA_NOTE}") }
            },
            "required": ["from", "to"]
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Moderate
    }

    fn describe_call(&self, args: &Value) -> String {
        from_to_summary("move", args)
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: FromToArgs = parse_args(args)?;
        let from = resolve_path(&args.from);
        let to = destination(&from, &args.to)?;

        if let Err(rename_err) = fs::rename(&from, &to) {
            // Renaming across drives (C: → D:) fails, so copy then delete.
            if from.is_file() {
                fs::copy(&from, &to)?;
                fs::remove_file(&from)?;
            } else {
                return Err(ToolError::Failed(format!("could not move: {rename_err}")));
            }
        }
        Ok(format!("Moved {} to {}.", from.display(), to.display()))
    }
}

pub struct CopyFileTool;

#[async_trait]
impl Tool for CopyFileTool {
    fn name(&self) -> &str {
        "copy_file"
    }

    fn description(&self) -> &str {
        "Copy a file to a new location. Never overwrites an existing file."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "from": { "type": "string", "description": "Full path of the file to copy." },
                "to": { "type": "string", "description": format!("Full path of the copy, or a folder to copy it into. {FROM_TO_SCHEMA_NOTE}") }
            },
            "required": ["from", "to"]
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Moderate
    }

    fn describe_call(&self, args: &Value) -> String {
        from_to_summary("copy", args)
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: FromToArgs = parse_args(args)?;
        let from = resolve_path(&args.from);
        if from.is_dir() {
            return Err(ToolError::Failed(
                "copying whole folders isn't supported yet".into(),
            ));
        }
        let to = destination(&from, &args.to)?;
        fs::copy(&from, &to)?;
        Ok(format!("Copied {} to {}.", from.display(), to.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            data_dir: dir.to_path_buf(),
        }
    }

    fn touch(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    #[tokio::test]
    async fn finds_files_by_words_and_extension() {
        let dir = tempfile::tempdir().unwrap();
        touch(&dir.path().join("Docs/My Resume 2026.pdf"), "x");
        touch(&dir.path().join("Docs/resume-notes.txt"), "x");
        touch(&dir.path().join("node_modules/resume.pdf"), "x");
        touch(&dir.path().join("Photos/holiday.jpg"), "x");
        let tool = FindFilesTool::new(vec![dir.path().to_path_buf()]);

        let output = tool
            .run(
                json!({"query": "resume", "extension": "pdf"}),
                &ctx(dir.path()),
            )
            .await
            .unwrap();

        assert!(output.contains("My Resume 2026.pdf"), "{output}");
        assert!(!output.contains("resume-notes.txt"), "{output}");
        assert!(!output.contains("node_modules"), "{output}");
    }

    #[tokio::test]
    async fn reports_when_nothing_matches() {
        let dir = tempfile::tempdir().unwrap();
        let tool = FindFilesTool::new(vec![dir.path().to_path_buf()]);
        let output = tool
            .run(json!({"query": "unicorn"}), &ctx(dir.path()))
            .await
            .unwrap();
        assert!(output.starts_with("Nothing matched"));
    }

    #[tokio::test]
    async fn reads_text_and_refuses_binary_formats() {
        let dir = tempfile::tempdir().unwrap();
        let text_file = dir.path().join("todo.txt");
        touch(&text_file, "buy milk");
        let output = ReadFileTool
            .run(
                json!({"path": text_file.to_string_lossy()}),
                &ctx(dir.path()),
            )
            .await
            .unwrap();
        assert!(output.contains("buy milk"));

        let pdf = dir.path().join("report.pdf");
        touch(&pdf, "%PDF");
        let err = ReadFileTool
            .run(json!({"path": pdf.to_string_lossy()}), &ctx(dir.path()))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("open_file"));
    }

    #[test]
    fn decodes_utf16_and_detects_binary() {
        let utf16: Vec<u8> = [0xFF, 0xFE, b'h', 0, b'i', 0].to_vec();
        assert_eq!(decode_text(&utf16).as_deref(), Some("hi"));
        assert_eq!(
            decode_text(&[0xEF, 0xBB, 0xBF, b'o', b'k']).as_deref(),
            Some("ok")
        );
        assert!(decode_text(&[1, 0, 2, 3]).is_none());
    }

    #[tokio::test]
    async fn moves_into_a_folder_but_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.txt");
        let target_dir = dir.path().join("Archive");
        touch(&source, "1");
        fs::create_dir_all(&target_dir).unwrap();

        MoveFileTool
            .run(
                json!({"from": source.to_string_lossy(), "to": target_dir.to_string_lossy()}),
                &ctx(dir.path()),
            )
            .await
            .unwrap();
        assert!(target_dir.join("a.txt").exists());
        assert!(!source.exists());

        touch(&source, "2");
        let err = MoveFileTool
            .run(
                json!({"from": source.to_string_lossy(), "to": target_dir.to_string_lossy()}),
                &ctx(dir.path()),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("already exists"));
    }

    #[test]
    fn moving_is_moderate_risk() {
        assert_eq!(MoveFileTool.risk(&json!({})), RiskLevel::Moderate);
        assert_eq!(CopyFileTool.risk(&json!({})), RiskLevel::Moderate);
    }
}
