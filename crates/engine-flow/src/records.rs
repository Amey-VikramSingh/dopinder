//! `save_record`: lets an agent keep structured data (a lead, a booking, a
//! complaint) in an append-only JSON Lines file per collection, under the
//! `records/` folder of the data folder in use: the project's `data/`, or a
//! person's own `data/users/<id>/` for `per_user` agents. Easy to open in a spreadsheet later,
//! and nothing is ever overwritten.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

use async_trait::async_trait;
use engine_core::{RiskLevel, Tool, ToolContext, ToolError, parse_args};
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// One writer at a time across all record tools, so lines never interleave.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// The records folder inside a data folder (the project's, or one person's).
pub fn records_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("records")
}

/// Write one record; returns how many the collection now holds.
pub fn append_record(
    dir: &Path,
    collection: &str,
    fields: &Map<String, Value>,
) -> Result<usize, ToolError> {
    let name = collection_name(collection)?;
    let _guard = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    fs::create_dir_all(dir)?;
    let path = dir.join(format!("{name}.jsonl"));
    let mut record = fields.clone();
    record.insert(
        "saved_at".to_string(),
        json!(chrono::Local::now().to_rfc3339()),
    );
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    writeln!(file, "{}", Value::Object(record))?;
    let count = fs::read_to_string(&path)?.lines().count();
    Ok(count)
}

/// Every record in a collection, oldest first.
pub fn read_records(dir: &Path, collection: &str) -> Result<Vec<Value>, ToolError> {
    let name = collection_name(collection)?;
    let path = dir.join(format!("{name}.jsonl"));
    if !path.exists() {
        return Ok(Vec::new());
    }
    fs::read_to_string(path)?
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).map_err(|err| ToolError::Failed(err.to_string())))
        .collect()
}

/// `save_record`. Writes into the data folder of whoever is asking: the
/// project's, or the person's own for `per_user` agents.
#[derive(Default)]
pub struct SaveRecordTool;

impl SaveRecordTool {
    pub const NAME: &'static str = "save_record";

    pub fn new() -> Self {
        Self
    }
}

/// Collection names become file names, so keep them plain.
fn collection_name(name: &str) -> Result<String, ToolError> {
    let name = name.trim().to_lowercase().replace([' ', '-'], "_");
    if name.is_empty()
        || name.len() > 40
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(ToolError::InvalidArgs(format!(
            "collection must be a short plain name like 'leads', not '{name}'"
        )));
    }
    Ok(name)
}

#[derive(Deserialize)]
struct SaveArgs {
    collection: String,
    fields: Map<String, Value>,
}

#[async_trait]
impl Tool for SaveRecordTool {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn description(&self) -> &str {
        "Save a record for the business to follow up on, e.g. a lead \
         (collection 'leads': name, phone, interest), a booking or a complaint. \
         Only save details the customer actually gave."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "collection": { "type": "string", "description": "e.g. leads, bookings, complaints" },
                "fields": { "type": "object", "description": "The details, as name/value pairs" }
            },
            "required": ["collection", "fields"]
        })
    }

    /// Appending to the business's own list can't hurt anything.
    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, args: &Value) -> String {
        format!("save to {}", args["collection"].as_str().unwrap_or("?"))
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<String, ToolError> {
        let args: SaveArgs = parse_args(args)?;
        if args.fields.is_empty() {
            return Err(ToolError::InvalidArgs(
                "fields is empty: nothing to save".into(),
            ));
        }
        let count = append_record(&records_dir(&ctx.data_dir), &args.collection, &args.fields)?;
        Ok(format!(
            "Saved to {} (record #{count}).",
            collection_name(&args.collection)?
        ))
    }
}

/// `read_records`: the recent records of a collection, so an agent can see
/// history it saved earlier (practice log, leads...).
#[derive(Default)]
pub struct ReadRecordsTool;

impl ReadRecordsTool {
    pub const NAME: &'static str = "read_records";

    pub fn new() -> Self {
        Self
    }
}

#[derive(Deserialize)]
struct ReadArgs {
    collection: String,
    last: Option<usize>,
}

#[async_trait]
impl Tool for ReadRecordsTool {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn description(&self) -> &str {
        "Read the most recent records saved in a collection (newest last), e.g. \
         the practice log or leads."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "collection": { "type": "string", "description": "e.g. practice, leads" },
                "last": { "type": "integer", "description": "How many of the newest records (default 20, at most 100)" }
            },
            "required": ["collection"]
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, args: &Value) -> String {
        format!("read {}", args["collection"].as_str().unwrap_or("?"))
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<String, ToolError> {
        let args: ReadArgs = parse_args(args)?;
        let all = read_records(&records_dir(&ctx.data_dir), &args.collection)?;
        if all.is_empty() {
            return Ok(format!(
                "No records in {} yet.",
                collection_name(&args.collection)?
            ));
        }
        let last = args.last.unwrap_or(20).clamp(1, 100);
        let start = all.len().saturating_sub(last);
        let lines: Vec<String> = all[start..].iter().map(Value::to_string).collect();
        Ok(format!(
            "{} of {} records in {} (oldest first):\n{}",
            lines.len(),
            all.len(),
            collection_name(&args.collection)?,
            lines.join("\n")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn records_are_appended_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SaveRecordTool::new();
        let ctx = ToolContext {
            data_dir: dir.path().into(),
        };
        let first = tool
            .run(
                json!({"collection": "Leads", "fields": {"name": "Riya"}}),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(first, "Saved to leads (record #1).");
        tool.run(
            json!({"collection": "leads", "fields": {"name": "Aman"}}),
            &ctx,
        )
        .await
        .unwrap();
        let all = read_records(&dir.path().join("records"), "leads").unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0]["name"], "Riya");
        assert!(all[1]["saved_at"].is_string());
    }

    #[tokio::test]
    async fn odd_collection_names_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let tool = SaveRecordTool::new();
        let ctx = ToolContext {
            data_dir: dir.path().into(),
        };
        for bad in ["../secrets", "", "a/b"] {
            assert!(
                tool.run(json!({"collection": bad, "fields": {"x": 1}}), &ctx)
                    .await
                    .is_err(),
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn recent_records_can_be_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let save = SaveRecordTool::new();
        let read = ReadRecordsTool::new();
        let ctx = ToolContext {
            data_dir: dir.path().into(),
        };
        assert!(
            read.run(json!({"collection": "practice"}), &ctx)
                .await
                .unwrap()
                .contains("No records")
        );
        for slug in ["two-sum", "coin-change", "lru-cache"] {
            save.run(
                json!({"collection": "practice", "fields": {"slug": slug}}),
                &ctx,
            )
            .await
            .unwrap();
        }
        let out = read
            .run(json!({"collection": "practice", "last": 2}), &ctx)
            .await
            .unwrap();
        assert!(out.starts_with("2 of 3 records in practice"));
        assert!(
            !out.contains("two-sum") && out.contains("coin-change") && out.contains("lru-cache")
        );
    }
}
