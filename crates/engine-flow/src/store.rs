//! Workflow runs on disk, one JSON file each, saved after every step.
//!
//! Because each step is saved, a run can stop for a human approval (minutes
//! or days) and carry on later from the next step, even after a restart,
//! and every run can be inspected afterwards: what went in, what each step
//! produced, what it cost.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::FlowError;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    /// Paused at an approval step until someone answers.
    WaitingApproval {
        step: String,
        message: String,
    },
    Done,
    /// Someone said no at an approval step.
    Rejected {
        step: String,
        note: String,
    },
    Failed {
        step: Option<String>,
        error: String,
    },
}

impl RunStatus {
    pub fn label(&self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::WaitingApproval { .. } => "waiting for approval",
            RunStatus::Done => "done",
            RunStatus::Rejected { .. } => "rejected",
            RunStatus::Failed { .. } => "failed",
        }
    }

    pub fn is_finished(&self) -> bool {
        matches!(
            self,
            RunStatus::Done | RunStatus::Rejected { .. } | RunStatus::Failed { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepOutcome {
    Done,
    /// Its `when` was false.
    Skipped,
    Approved,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepRecord {
    pub id: String,
    pub outcome: StepOutcome,
    /// Text or JSON; `null` when skipped.
    pub output: Value,
    pub seconds: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    pub id: String,
    pub workflow: String,
    pub inputs: Map<String, Value>,
    pub status: RunStatus,
    /// One per step reached, in workflow order.
    pub steps: Vec<StepRecord>,
    /// The finished result (set when `Done`).
    pub output: Option<String>,
    pub brain_calls: u64,
    pub cost_usd: f64,
    /// The person this run was for (per-user schedules); `None` = shared.
    #[serde(default)]
    pub user: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl RunRecord {
    pub fn new(workflow: &str, inputs: Map<String, Value>) -> Self {
        let now = chrono::Local::now().to_rfc3339();
        Self {
            id: new_run_id(),
            workflow: workflow.to_string(),
            inputs,
            status: RunStatus::Running,
            steps: Vec::new(),
            output: None,
            brain_calls: 0,
            cost_usd: 0.0,
            user: None,
            created_at: now.clone(),
            updated_at: now,
        }
    }

    /// What templates see: `{"input": {...}, "steps": {"id": output}}`.
    pub fn context(&self) -> Value {
        let steps: Map<String, Value> = self
            .steps
            .iter()
            .map(|step| (step.id.clone(), step.output.clone()))
            .collect();
        json!({ "input": self.inputs, "steps": steps })
    }
}

/// `20261207-153012-0001`: sortable by time, unique within a process.
fn new_run_id() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed) % 10_000;
    let now = chrono::Local::now();
    format!(
        "{}-{:04}{:04}",
        now.format("%Y%m%d-%H%M%S"),
        now.timestamp_subsec_millis() % 10_000,
        count
    )
}

/// The folder of run files.
#[derive(Debug, Clone)]
pub struct RunStore {
    dir: PathBuf,
}

impl RunStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Write the run, replacing the file whole (write a temp file, then
    /// rename) so a crash never leaves half a record.
    pub fn save(&self, run: &mut RunRecord) -> Result<(), FlowError> {
        run.updated_at = chrono::Local::now().to_rfc3339();
        fs::create_dir_all(&self.dir).map_err(store_error)?;
        let path = self.path(&run.id)?;
        let temp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(run).map_err(store_error)?;
        fs::write(&temp, text).map_err(store_error)?;
        fs::rename(&temp, &path).map_err(store_error)
    }

    pub fn load(&self, id: &str) -> Result<RunRecord, FlowError> {
        let path = self.path(id)?;
        if !path.exists() {
            return Err(FlowError::UnknownRun(id.to_string()));
        }
        let text = fs::read_to_string(path).map_err(store_error)?;
        serde_json::from_str(&text).map_err(store_error)
    }

    /// Every run, newest first.
    pub fn list(&self) -> Result<Vec<RunRecord>, FlowError> {
        if !self.dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut runs = Vec::new();
        for entry in fs::read_dir(&self.dir).map_err(store_error)? {
            let path = entry.map_err(store_error)?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let text = fs::read_to_string(&path).map_err(store_error)?;
            match serde_json::from_str::<RunRecord>(&text) {
                Ok(run) => runs.push(run),
                Err(err) => tracing::warn!(path = %path.display(), %err, "skipping unreadable run"),
            }
        }
        runs.sort_by(|a, b| b.id.cmp(&a.id));
        Ok(runs)
    }

    /// Run ids come from outside (CLI, HTTP), so they must not reach out of
    /// the folder.
    fn path(&self, id: &str) -> Result<PathBuf, FlowError> {
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(FlowError::UnknownRun(id.to_string()));
        }
        Ok(self.dir.join(format!("{id}.json")))
    }
}

fn store_error(err: impl ToString) -> FlowError {
    FlowError::Store(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_round_trip_and_list_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        let mut first = RunRecord::new("enquiry", Map::new());
        store.save(&mut first).unwrap();
        let mut second = RunRecord::new("enquiry", Map::new());
        second.status = RunStatus::WaitingApproval {
            step: "send".into(),
            message: "ok?".into(),
        };
        store.save(&mut second).unwrap();
        assert_ne!(first.id, second.id);

        assert_eq!(store.load(&second.id).unwrap(), second);
        let ids: Vec<String> = store.list().unwrap().into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![second.id.clone(), first.id.clone()]);
    }

    #[test]
    fn ids_cannot_escape_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let store = RunStore::new(dir.path());
        assert!(matches!(store.load("../x"), Err(FlowError::UnknownRun(_))));
        assert!(matches!(store.load("nope"), Err(FlowError::UnknownRun(_))));
    }

    #[test]
    fn the_context_holds_inputs_and_outputs() {
        let mut inputs = Map::new();
        inputs.insert("q".into(), json!("hi"));
        let mut run = RunRecord::new("w", inputs);
        run.steps.push(StepRecord {
            id: "a".into(),
            outcome: StepOutcome::Done,
            output: json!({"x": 1}),
            seconds: 0.0,
        });
        assert_eq!(
            run.context(),
            json!({"input": {"q": "hi"}, "steps": {"a": {"x": 1}}})
        );
    }
}
