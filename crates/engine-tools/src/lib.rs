//! # engine-tools
//!
//! The Phase 1 tool set. Each module is one area:
//!
//! | module      | tools                                                        |
//! |-------------|--------------------------------------------------------------|
//! | `system`    | `system_time`                                                |
//! | `apps`      | `open_app`                                                   |
//! | `files`     | `find_files`, `read_file`, `open_file`, `move_file`, `copy_file` |
//! | `web`       | `web_search`, `read_webpage`                                 |
//! | `notes`     | `add_note`, `list_notes`, `search_notes`, `delete_note`      |
//! | `reminders` | `set_reminder`, `list_reminders`, `cancel_reminder`          |
//! | `leetcode`  | `leetcode_pick_problem`, `leetcode_problem`, `leetcode_daily` (read-only) |
//! | `github`    | `github_find_issues`, `github_issue` (read-only)             |
//!
//! [`register_all`] adds the desktop tools to a registry in one call; the
//! LeetCode and GitHub tools are added by the apps that want them.

pub mod apps;
pub mod files;
pub mod github;
pub mod leetcode;
pub mod notes;
pub mod reminders;
pub mod system;
pub mod util;
pub mod web;

use std::{collections::HashMap, io, path::PathBuf, sync::Arc};

use engine_core::ToolRegistry;

/// Everything the tools need to be created.
pub struct ToolSetup {
    /// Where notes and other tool data are stored.
    pub data_dir: PathBuf,
    /// Folders `find_files` searches. Empty = the user's usual folders.
    pub search_roots: Vec<PathBuf>,
    pub search_provider: web::SearchProvider,
    /// Extra names for `open_app`, e.g. "vs code" → a path to Code.exe.
    pub app_aliases: HashMap<String, String>,
}

/// Things the app needs back after the tools are registered.
pub struct ToolHandles {
    /// Fires when a reminder is due. The interface shows it to the user.
    pub reminders: reminders::ReminderReceiver,
    pub reminder_service: Arc<reminders::ReminderService>,
}

/// Register every Phase 1 tool. Must be called inside a Tokio runtime.
pub fn register_all(registry: &mut ToolRegistry, setup: ToolSetup) -> io::Result<ToolHandles> {
    let http = web::http_client().map_err(io::Error::other)?;

    registry.register(system::SystemTimeTool);
    registry.register(apps::OpenAppTool::new(setup.app_aliases));

    let roots = if setup.search_roots.is_empty() {
        files::default_search_roots()
    } else {
        setup.search_roots
    };
    registry.register(files::FindFilesTool::new(roots));
    registry.register(files::ReadFileTool);
    registry.register(files::OpenFileTool);
    registry.register(files::MoveFileTool);
    registry.register(files::CopyFileTool);

    registry.register(web::WebSearchTool::new(http.clone(), setup.search_provider));
    registry.register(web::ReadWebpageTool::new(http));

    let notes = Arc::new(notes::NoteStore::open(setup.data_dir.join("notes.json"))?);
    registry.register(notes::AddNoteTool(notes.clone()));
    registry.register(notes::ListNotesTool(notes.clone()));
    registry.register(notes::SearchNotesTool(notes.clone()));
    registry.register(notes::DeleteNoteTool(notes));

    let (reminder_service, reminder_rx) = reminders::ReminderService::new();
    registry.register(reminders::SetReminderTool(reminder_service.clone()));
    registry.register(reminders::ListRemindersTool(reminder_service.clone()));
    registry.register(reminders::CancelReminderTool(reminder_service.clone()));

    Ok(ToolHandles {
        reminders: reminder_rx,
        reminder_service,
    })
}
