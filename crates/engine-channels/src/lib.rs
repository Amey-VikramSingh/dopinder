//! # engine-channels
//!
//! Ways for people and systems to reach a project's agents:
//!
//! - [`sessions`]: conversations that last across messages, with limits.
//!   Every channel goes through this.
//! - [`http`]: a JSON API (agents, workflows, runs, approvals) and a small
//!   chat page for demos.
//! - [`telegram`]: a Telegram bot in front of one agent, optionally private,
//!   that can also message first.
//! - [`scheduler`]: runs the project's schedules and sends the results
//!   through a [`Notifier`] (Telegram or the terminal).
//!
//! WhatsApp comes next, on the same sessions.

pub mod http;
pub mod scheduler;
pub mod sessions;
pub mod telegram;

pub use http::ServeOptions;
pub use scheduler::{Notifier, PrintNotifier, Scheduler};
pub use sessions::{ChatError, ChatReply, SessionLimits, Sessions};
pub use telegram::{TelegramConfig, TelegramNotifier};
