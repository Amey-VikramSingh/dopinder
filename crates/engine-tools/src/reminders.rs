//! Reminders that fire while the agent is running.
//!
//! Each reminder is a Tokio task that sleeps until it's due, then sends a
//! [`FiredReminder`] down a channel. The interface (CLI now, notifications
//! later) listens on that channel and shows it.
//!
//! Phase 1 limit: reminders live in memory, so they are lost if Dopinder is
//! closed. Phase 5 makes them survive restarts.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, Local, NaiveDateTime, NaiveTime, TimeZone};
use engine_core::{RiskLevel, Tool, ToolContext, ToolError, parse_args};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{sync::mpsc, task::JoinHandle};

use crate::util::{lenient_f64, lenient_u64};

/// Longest a reminder can be set ahead.
const MAX_DAYS_AHEAD: i64 = 30;

#[derive(Debug, Clone)]
pub struct FiredReminder {
    pub id: u64,
    pub message: String,
    pub due: DateTime<Local>,
}

pub type ReminderReceiver = mpsc::UnboundedReceiver<FiredReminder>;

struct Pending {
    message: String,
    due: DateTime<Local>,
    handle: JoinHandle<()>,
}

pub struct ReminderService {
    next_id: AtomicU64,
    pending: Arc<Mutex<BTreeMap<u64, Pending>>>,
    sender: mpsc::UnboundedSender<FiredReminder>,
}

impl ReminderService {
    pub fn new() -> (Arc<Self>, ReminderReceiver) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let service = Arc::new(Self {
            next_id: AtomicU64::new(1),
            pending: Arc::new(Mutex::new(BTreeMap::new())),
            sender,
        });
        (service, receiver)
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<u64, Pending>> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Schedule a reminder and return its id.
    pub fn schedule(&self, message: String, due: DateTime<Local>) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let wait = (due - Local::now()).to_std().unwrap_or(Duration::ZERO);
        let pending = Arc::clone(&self.pending);
        let sender = self.sender.clone();
        let fired = FiredReminder {
            id,
            message: message.clone(),
            due,
        };

        // Hold the lock while spawning, so even a reminder due "now" is
        // inserted before its task can try to remove it.
        let mut map = self.lock();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&id);
            // If nobody is listening any more, there's no one to remind.
            let _ = sender.send(fired);
        });
        map.insert(
            id,
            Pending {
                message,
                due,
                handle,
            },
        );
        id
    }

    /// Upcoming reminders, soonest first.
    pub fn upcoming(&self) -> Vec<(u64, String, DateTime<Local>)> {
        let mut list: Vec<_> = self
            .lock()
            .iter()
            .map(|(id, pending)| (*id, pending.message.clone(), pending.due))
            .collect();
        list.sort_by_key(|(_, _, due)| *due);
        list
    }

    /// Cancel a reminder. Returns its message if it existed.
    pub fn cancel(&self, id: u64) -> Option<String> {
        let pending = self.lock().remove(&id)?;
        pending.handle.abort();
        Some(pending.message)
    }
}

/// Work out when a reminder is due.
///
/// - `in_minutes`: from now, e.g. `20` or `1.5`
/// - `at`: `"18:30"`, `"6:30 pm"`, `"7pm"` (today, or tomorrow if that time
///   has passed) or `"2026-12-01 09:00"`
pub fn parse_due(
    in_minutes: Option<f64>,
    at: Option<&str>,
    now: DateTime<Local>,
) -> Result<DateTime<Local>, String> {
    let due = if let Some(minutes) = in_minutes {
        if !minutes.is_finite() || minutes <= 0.0 {
            return Err("in_minutes must be more than 0".into());
        }
        if minutes > (MAX_DAYS_AHEAD * 24 * 60) as f64 {
            return Err(format!(
                "reminders can be at most {MAX_DAYS_AHEAD} days ahead"
            ));
        }
        now + chrono::Duration::milliseconds((minutes * 60_000.0).round() as i64)
    } else if let Some(at) = at.map(str::trim).filter(|at| !at.is_empty()) {
        parse_at(at, now)?
    } else {
        return Err("give either in_minutes or at".into());
    };

    if due - now > chrono::Duration::days(MAX_DAYS_AHEAD) {
        return Err(format!(
            "reminders can be at most {MAX_DAYS_AHEAD} days ahead"
        ));
    }
    Ok(due)
}

fn parse_at(at: &str, now: DateTime<Local>) -> Result<DateTime<Local>, String> {
    // A full date and time.
    for format in ["%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(at, format) {
            let due = to_local(naive)?;
            if due <= now {
                return Err(format!("{at} is in the past"));
            }
            return Ok(due);
        }
    }

    // Just a time: today, or tomorrow if it has already passed.
    let time = parse_time_of_day(at).ok_or_else(|| {
        format!("couldn't understand the time '{at}'; use a format like 18:30 or 6:30 pm")
    })?;
    let mut due = to_local(now.date_naive().and_time(time))?;
    if due <= now {
        due = to_local((now.date_naive() + chrono::Duration::days(1)).and_time(time))?;
    }
    Ok(due)
}

fn parse_time_of_day(input: &str) -> Option<NaiveTime> {
    // "6:30 PM" → "6:30pm", "7 pm" → "7:00pm"
    let mut text: String = input.to_lowercase().split_whitespace().collect();
    if text.ends_with("am") || text.ends_with("pm") {
        if !text.contains(':') {
            text.insert_str(text.len() - 2, ":00");
        }
        return NaiveTime::parse_from_str(&text, "%I:%M%p").ok();
    }
    NaiveTime::parse_from_str(&text, "%H:%M")
        .or_else(|_| NaiveTime::parse_from_str(&text, "%H:%M:%S"))
        .ok()
}

fn to_local(naive: NaiveDateTime) -> Result<DateTime<Local>, String> {
    Local
        .from_local_datetime(&naive)
        .earliest()
        .ok_or_else(|| format!("{naive} doesn't exist in the local time zone"))
}

/// "in 25 min", "in 2 h 5 min", "in 3 days".
fn friendly_wait(due: DateTime<Local>, now: DateTime<Local>) -> String {
    let minutes = ((due - now).num_seconds() as f64 / 60.0).round() as i64;
    match minutes {
        m if m < 1 => "in less than a minute".into(),
        m if m < 60 => format!("in {m} min"),
        m if m < 24 * 60 => format!("in {} h {} min", m / 60, m % 60),
        m => format!("in {} days", m / (24 * 60)),
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub struct SetReminderTool(pub Arc<ReminderService>);
pub struct ListRemindersTool(pub Arc<ReminderService>);
pub struct CancelReminderTool(pub Arc<ReminderService>);

#[derive(Deserialize)]
struct SetArgs {
    message: String,
    #[serde(default, deserialize_with = "lenient_f64")]
    in_minutes: Option<f64>,
    #[serde(default)]
    at: Option<String>,
}

#[derive(Deserialize)]
struct CancelArgs {
    #[serde(default, deserialize_with = "lenient_u64")]
    id: Option<u64>,
}

#[async_trait]
impl Tool for SetReminderTool {
    fn name(&self) -> &str {
        "set_reminder"
    }

    fn description(&self) -> &str {
        "Set a reminder. Give EITHER in_minutes (e.g. 'in 20 minutes' → 20, 'in 2 hours' → 120) \
         OR at (a clock time like '18:30' or '6:30 pm', or '2026-12-01 09:00'). \
         Reminders only go off while Dopinder is running."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "message": { "type": "string", "description": "What to remind the user about." },
                "in_minutes": { "type": "number", "description": "Minutes from now." },
                "at": { "type": "string", "description": "Clock time today/tomorrow, or 'YYYY-MM-DD HH:MM'." }
            },
            "required": ["message"]
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, args: &Value) -> String {
        format!("set reminder: {}", args["message"].as_str().unwrap_or("?"))
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: SetArgs = parse_args(args)?;
        let message = args.message.trim().to_string();
        if message.is_empty() {
            return Err(ToolError::InvalidArgs(
                "the reminder message is empty".into(),
            ));
        }
        let now = Local::now();
        let due =
            parse_due(args.in_minutes, args.at.as_deref(), now).map_err(ToolError::InvalidArgs)?;
        let id = self.0.schedule(message.clone(), due);
        Ok(format!(
            "Reminder #{id} set for {} ({}): {message}. It will go off only if Dopinder is still running then.",
            due.format("%a %d %b, %H:%M"),
            friendly_wait(due, now)
        ))
    }
}

#[async_trait]
impl Tool for ListRemindersTool {
    fn name(&self) -> &str {
        "list_reminders"
    }

    fn description(&self) -> &str {
        "List the reminders that haven't gone off yet."
    }

    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    async fn run(&self, _args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let upcoming = self.0.upcoming();
        if upcoming.is_empty() {
            return Ok("No reminders are set.".into());
        }
        let now = Local::now();
        let mut lines = vec![format!("{} upcoming reminder(s):", upcoming.len())];
        for (id, message, due) in upcoming {
            lines.push(format!(
                "#{id} at {} ({}): {message}",
                due.format("%a %d %b, %H:%M"),
                friendly_wait(due, now)
            ));
        }
        Ok(lines.join("\n"))
    }
}

#[async_trait]
impl Tool for CancelReminderTool {
    fn name(&self) -> &str {
        "cancel_reminder"
    }

    fn description(&self) -> &str {
        "Cancel a reminder by its number (from list_reminders)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer", "description": "The reminder's number." }
            },
            "required": ["id"]
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Moderate
    }

    fn describe_call(&self, args: &Value) -> String {
        format!("cancel reminder #{}", args["id"])
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: CancelArgs = parse_args(args)?;
        let id = args
            .id
            .ok_or_else(|| ToolError::InvalidArgs("missing reminder id".into()))?;
        match self.0.cancel(id) {
            Some(message) => Ok(format!("Cancelled reminder #{id}: {message}")),
            None => Ok(format!("There is no upcoming reminder #{id}.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Timelike;

    fn at(hour: u32, minute: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 11, 23, hour, minute, 0)
            .earliest()
            .unwrap()
    }

    #[test]
    fn minutes_from_now() {
        let now = at(10, 0);
        assert_eq!(parse_due(Some(20.0), None, now).unwrap(), at(10, 20));
        assert!(parse_due(Some(0.0), None, now).is_err());
        assert!(parse_due(None, None, now).is_err());
    }

    #[test]
    fn clock_times_today_or_tomorrow() {
        let now = at(10, 0);
        let later_today = parse_due(None, Some("18:30"), now).unwrap();
        assert_eq!((later_today.hour(), later_today.minute()), (18, 30));
        assert_eq!(later_today.date_naive(), now.date_naive());

        let tomorrow = parse_due(None, Some("9:00"), now).unwrap();
        assert_eq!(tomorrow.date_naive(), now.date_naive().succ_opt().unwrap());

        let pm = parse_due(None, Some("6:30 PM"), now).unwrap();
        assert_eq!((pm.hour(), pm.minute()), (18, 30));

        let short = parse_due(None, Some("7pm"), now).unwrap();
        assert_eq!(short.hour(), 19);

        assert!(parse_due(None, Some("teatime"), now).is_err());
    }

    #[test]
    fn full_dates() {
        let now = at(10, 0);
        let due = parse_due(None, Some("2026-11-25 09:15"), now).unwrap();
        assert_eq!((due.hour(), due.minute()), (9, 15));
        assert!(parse_due(None, Some("2026-01-01 09:00"), now).is_err());
        assert!(parse_due(None, Some("2027-06-01 09:00"), now).is_err());
    }

    #[tokio::test]
    async fn reminders_fire_and_can_be_cancelled() {
        let (service, mut fired) = ReminderService::new();

        let keep = service.schedule("drink water".into(), Local::now());
        let cancel = service.schedule("never".into(), Local::now() + chrono::Duration::hours(1));
        assert_eq!(service.upcoming().len(), 2);
        assert_eq!(service.cancel(cancel).as_deref(), Some("never"));

        let reminder = tokio::time::timeout(Duration::from_secs(2), fired.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reminder.id, keep);
        assert_eq!(reminder.message, "drink water");
        assert!(service.upcoming().is_empty());
    }
}
