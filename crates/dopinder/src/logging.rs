//! Logging to a daily file in the data folder (`logs\dopinder.log.YYYY-MM-DD`).
//!
//! The terminal stays clean for the conversation; the log file has every
//! step, tool call and timing for debugging. Change the detail level with the
//! `DOPINDER_LOG` environment variable, e.g. `set DOPINDER_LOG=trace`.

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

const DEFAULT_FILTER: &str =
    "info,engine_core=debug,engine_brain=debug,engine_tools=debug,dopinder=debug";

/// Start logging. Keep the returned guard alive until the program ends, or
/// the last log lines may not be written.
pub fn init(log_dir: &Path) -> Result<WorkerGuard> {
    std::fs::create_dir_all(log_dir)
        .with_context(|| format!("could not create the log folder {}", log_dir.display()))?;
    let appender = tracing_appender::rolling::daily(log_dir, "dopinder.log");
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let filter =
        EnvFilter::try_from_env("DOPINDER_LOG").unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER));

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer)
        .with_ansi(false)
        .try_init()
        .map_err(|err| anyhow!("could not start logging: {err}"))?;
    Ok(guard)
}
