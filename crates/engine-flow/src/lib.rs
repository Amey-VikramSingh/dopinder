//! # engine-flow
//!
//! Agents and workflows from config files: the layer for building agents
//! for clients without writing new code each time.
//!
//! - [`Project`]: a client's folder (agents, workflows, knowledge), loaded
//!   and checked for mistakes before anything runs.
//! - [`Kit`]: a project ready to run: [`Kit::ask`] an agent, or
//!   [`Kit::start`] a workflow and [`Kit::approve`] its approval steps.
//! - Agents can hand work to other agents (`ask_<name>` tools).
//! - Workflows mix fixed steps (`template`, `tool`), model steps (`extract`
//!   for JSON, `agent` for open-ended work) and `approval` steps for a
//!   person, with `when` conditions to branch.
//! - Every run is saved after each step ([`RunStore`]), so it can wait for
//!   approval and be inspected later.
//! - Built-in tools: `search_knowledge` over the project's knowledge folder,
//!   `save_record` for leads, bookings and the like, and `read_records`.
//! - Schedules (`schedules/*.toml`) say when a workflow runs by itself; the
//!   app runs them (see engine-channels).

pub mod error;
pub mod kit;
pub mod knowledge;
pub mod project;
pub mod records;
mod runtime;
pub mod store;
pub mod template;

pub use error::FlowError;
pub use kit::{BrainFactory, FlowObserver, Kit, KitBuilder};
pub use knowledge::{KnowledgeBase, SearchKnowledgeTool};
pub use project::{AgentSpec, Project, ScheduleSpec, StepKind, StepSpec, WorkflowSpec};
pub use records::{ReadRecordsTool, SaveRecordTool, append_record, read_records, records_dir};
pub use store::{RunRecord, RunStatus, RunStore, StepOutcome, StepRecord};
