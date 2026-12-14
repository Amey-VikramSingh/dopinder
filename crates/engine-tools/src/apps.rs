//! `open_app`: launch an installed application by name.
//!
//! How it finds apps on Windows, in order:
//! 1. Aliases from the config (`[tools.app_aliases]`), e.g. "vs code" → path.
//! 2. Shortcuts in the Start menu and on the Desktop (`.lnk`, `.url`), which
//!    is how almost every installed app is registered. "spotify" matches
//!    "Spotify.lnk", "word" matches "Word.lnk", and so on.
//! 3. Asking Windows directly (`start <name>`), which works for apps
//!    registered under "App Paths" like `chrome`, `notepad`, `winword`, and
//!    for URI schemes like `spotify:` or `ms-settings:`.

use std::{collections::HashMap, path::PathBuf};

use async_trait::async_trait;
use engine_core::{RiskLevel, Tool, ToolContext, ToolError, parse_args};
use serde::Deserialize;
use serde_json::{Value, json};
use walkdir::WalkDir;

use crate::util::open_with_default_app;

pub struct OpenAppTool {
    /// Lower-case alias → what to launch.
    aliases: HashMap<String, String>,
}

impl OpenAppTool {
    pub fn new(aliases: HashMap<String, String>) -> Self {
        Self {
            aliases: aliases
                .into_iter()
                .map(|(name, target)| (name.trim().to_lowercase(), target))
                .collect(),
        }
    }
}

#[derive(Deserialize)]
struct Args {
    name: String,
}

#[async_trait]
impl Tool for OpenAppTool {
    fn name(&self) -> &str {
        "open_app"
    }

    fn description(&self) -> &str {
        "Open (launch) an installed application by its name, for example 'Chrome', \
         'Spotify', 'Notepad', 'VS Code' or 'Calculator'. Use open_file instead for documents."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "The app's name as the user said it, e.g. 'spotify'."
                }
            },
            "required": ["name"]
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, args: &Value) -> String {
        format!("open app '{}'", args["name"].as_str().unwrap_or("?"))
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: Args = parse_args(args)?;
        let name = args.name.trim().to_string();
        if name.is_empty() {
            return Err(ToolError::InvalidArgs("the app name is empty".into()));
        }

        if let Some(target) = self.aliases.get(&name.to_lowercase()) {
            open_with_default_app(target)?;
            return Ok(format!("Opened {name}."));
        }

        let search_name = name.clone();
        let shortcut =
            tokio::task::spawn_blocking(move || find_shortcut(&search_name, &shortcut_folders()))
                .await
                .map_err(|err| ToolError::Failed(err.to_string()))?;
        if let Some(path) = shortcut {
            open_with_default_app(&path.to_string_lossy())?;
            let label = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| name.clone());
            return Ok(format!("Opened {label}."));
        }

        open_with_default_app(&name)?;
        Ok(format!(
            "No Start menu shortcut matched '{name}', so I asked Windows to start it directly. \
             If nothing opened, the app may not be installed or may have a different name."
        ))
    }
}

/// Folders that contain app shortcuts.
pub fn shortcut_folders() -> Vec<PathBuf> {
    let mut folders = Vec::new();
    if cfg!(windows) {
        for var in ["APPDATA", "ProgramData"] {
            if let Some(base) = std::env::var_os(var) {
                folders.push(
                    PathBuf::from(base)
                        .join("Microsoft")
                        .join("Windows")
                        .join("Start Menu")
                        .join("Programs"),
                );
            }
        }
        if let Some(public) = std::env::var_os("PUBLIC") {
            folders.push(PathBuf::from(public).join("Desktop"));
        }
        if let Some(desktop) = dirs::desktop_dir() {
            folders.push(desktop);
        }
    }
    folders.retain(|folder| folder.is_dir());
    folders
}

/// Find the shortcut whose name best matches `name`.
///
/// Scores: exact name 3, starts with 2, contains 1. Ties go to the shorter
/// name, so "word" picks "Word" over "WordPad Helper".
pub fn find_shortcut(name: &str, folders: &[PathBuf]) -> Option<PathBuf> {
    let wanted = name.trim().to_lowercase();
    if wanted.is_empty() {
        return None;
    }
    let mut best: Option<(u8, usize, PathBuf)> = None;

    for folder in folders {
        for entry in WalkDir::new(folder)
            .max_depth(4)
            .into_iter()
            .filter_map(Result::ok)
        {
            let path = entry.path();
            let extension = path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(str::to_lowercase);
            if !matches!(extension.as_deref(), Some("lnk" | "url" | "appref-ms")) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            let stem_lower = stem.to_lowercase();
            if stem_lower.contains("uninstall") {
                continue;
            }
            let score = if stem_lower == wanted {
                3
            } else if stem_lower.starts_with(&wanted) {
                2
            } else if stem_lower.contains(&wanted) {
                1
            } else {
                continue;
            };
            let is_better = match &best {
                None => true,
                Some((best_score, best_len, _)) => {
                    score > *best_score || (score == *best_score && stem.len() < *best_len)
                }
            };
            if is_better {
                best = Some((score, stem.len(), path.to_path_buf()));
            }
        }
    }
    best.map(|(_, _, path)| path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn picks_the_best_matching_shortcut() {
        let dir = tempfile::tempdir().unwrap();
        let programs = dir.path().join("Programs");
        fs::create_dir_all(programs.join("Microsoft Office")).unwrap();
        for file in [
            "Spotify.lnk",
            "Uninstall Spotify.lnk",
            "Microsoft Office/Word.lnk",
            "Microsoft Office/WordPad Helper.lnk",
            "notes.txt",
        ] {
            fs::write(programs.join(file), b"").unwrap();
        }
        let folders = vec![programs.clone()];

        let spotify = find_shortcut("spotify", &folders).unwrap();
        assert_eq!(spotify.file_name().unwrap(), "Spotify.lnk");

        let word = find_shortcut("Word", &folders).unwrap();
        assert_eq!(word.file_name().unwrap(), "Word.lnk");

        assert!(find_shortcut("notes", &folders).is_none());
        assert!(find_shortcut("photoshop", &folders).is_none());
    }
}
