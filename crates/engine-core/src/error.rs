//! Error types.
//!
//! `thiserror` generates the `Display` and `Error` impls from the
//! `#[error("...")]` attributes, so each variant reads like a sentence.

use thiserror::Error;

/// Something went wrong while talking to the language model.
#[derive(Debug, Error)]
pub enum BrainError {
    /// The model server could not be reached (not running, wrong URL, timeout).
    #[error("could not reach the model: {0}")]
    Connection(String),
    /// The server answered with an error (unknown model, bad request...).
    #[error("the model server returned an error: {0}")]
    Api(String),
    /// The server answered, but not in the shape we expected.
    #[error("could not understand the model's response: {0}")]
    InvalidResponse(String),
    /// The model declined to answer (a safety classifier stopped it).
    #[error("the model declined this request: {0}")]
    Refused(String),
    /// The brain is set up wrongly (missing or placeholder API key...),
    /// found before anything was sent.
    #[error("{0}")]
    Setup(String),
}

/// A tool could not do its job.
///
/// Tool errors are *not* fatal: the agent turns them into text and hands them
/// back to the model, which can then try something else.
#[derive(Debug, Error)]
pub enum ToolError {
    /// The model sent arguments that don't match the tool's schema.
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    /// The tool ran but failed.
    #[error("{0}")]
    Failed(String),
    /// The tool took too long.
    #[error("timed out after {0} seconds")]
    Timeout(u64),
}

impl From<std::io::Error> for ToolError {
    fn from(err: std::io::Error) -> Self {
        ToolError::Failed(err.to_string())
    }
}

/// A whole turn failed.
#[derive(Debug, Error)]
pub enum AgentError {
    #[error(transparent)]
    Brain(#[from] BrainError),
    #[error("stopped after {0} steps without a final answer")]
    MaxStepsReached(usize),
}
