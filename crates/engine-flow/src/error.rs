//! Errors from loading projects and running workflows.
//!
//! A step that fails is *not* one of these: it is recorded in the run as
//! `Failed`, so the run can be inspected later. These are for problems
//! around a run (bad config, unknown names, missing inputs, disk errors).

use std::path::PathBuf;

use engine_core::{AgentError, BrainError};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum FlowError {
    /// A config file could not be read or understood.
    #[error("{path}: {message}")]
    Load { path: PathBuf, message: String },
    #[error("there is no agent called '{0}'")]
    UnknownAgent(String),
    #[error("there is no workflow called '{0}'")]
    UnknownWorkflow(String),
    #[error("there is no run called '{0}'")]
    UnknownRun(String),
    /// The inputs given to a workflow don't match what it asks for.
    #[error("{0}")]
    Input(String),
    /// Approving a run that isn't waiting for approval.
    #[error("run '{0}' is not waiting for approval")]
    NotWaiting(String),
    /// Saving or reading run records failed.
    #[error("run storage: {0}")]
    Store(String),
    #[error(transparent)]
    Agent(#[from] AgentError),
    #[error(transparent)]
    Brain(#[from] BrainError),
}

impl FlowError {
    pub(crate) fn load(path: impl Into<PathBuf>, message: impl ToString) -> Self {
        FlowError::Load {
            path: path.into(),
            message: message.to_string(),
        }
    }
}
