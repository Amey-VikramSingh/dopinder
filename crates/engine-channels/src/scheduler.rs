//! Runs a project's schedules (`schedules/*.toml`): each workflow at its
//! time of day, on its days, and sends the result through a [`Notifier`]
//! (Telegram, or the terminal).
//!
//! If the computer was off or asleep at the scheduled time, the run happens
//! as soon as the server is running again the same day. Missed days are not
//! made up. The last run date of each schedule is kept in
//! `data/schedules.json`, so a restart doesn't run anything twice.

use std::{collections::BTreeMap, fs, path::PathBuf, sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime};
use engine_flow::{Kit, RunStatus, ScheduleSpec};
use tracing::{info, warn};

/// Where scheduled results go.
#[async_trait]
pub trait Notifier: Send + Sync {
    /// Send to everyone this notifier reaches.
    async fn notify(&self, text: &str);

    /// The people it can reach one by one (session ids, e.g. `tg123`), for
    /// `per_user` schedules. Empty = it can only send to everyone.
    fn users(&self) -> Vec<String> {
        Vec::new()
    }

    /// Send to one person from [`Notifier::users`].
    async fn notify_user(&self, _user: &str, text: &str) {
        self.notify(text).await;
    }
}

/// Prints scheduled results in the terminal (when no chat app is set up).
pub struct PrintNotifier;

#[async_trait]
impl Notifier for PrintNotifier {
    async fn notify(&self, text: &str) {
        println!("\n--- scheduled message ---\n{text}\n-------------------------\n");
    }
}

/// Should `schedule` run now? Pure, so it's easy to test.
pub fn is_due(schedule: &ScheduleSpec, now: NaiveDateTime, last_run: Option<NaiveDate>) -> bool {
    let Some((hour, minute)) = schedule.time() else {
        return false;
    };
    let Some(days) = schedule.weekdays() else {
        return false;
    };
    let today = now.date();
    if last_run == Some(today) {
        return false;
    }
    if !days.is_empty() && !days.contains(&today.weekday()) {
        return false;
    }
    let at = NaiveTime::from_hms_opt(hour, minute, 0).expect("checked by time()");
    now.time() >= at
}

pub struct Scheduler {
    kit: Kit,
    notifier: Arc<dyn Notifier>,
    state_path: PathBuf,
}

impl Scheduler {
    pub fn new(kit: Kit, notifier: Arc<dyn Notifier>) -> Self {
        let state_path = kit.project().data_dir().join("schedules.json");
        Self {
            kit,
            notifier,
            state_path,
        }
    }

    /// Check every 30 seconds, forever.
    pub async fn run(self) {
        let names: Vec<&str> = self
            .kit
            .project()
            .schedules
            .keys()
            .map(String::as_str)
            .collect();
        info!(schedules = ?names, "scheduler running");
        loop {
            self.tick(chrono::Local::now().naive_local()).await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    }

    /// Run whatever is due at `now`. Returns the names that ran.
    pub async fn tick(&self, now: NaiveDateTime) -> Vec<String> {
        let mut state = self.load_state();
        let mut ran = Vec::new();
        for schedule in self.kit.project().schedules.values() {
            if !is_due(schedule, now, state.get(&schedule.name).copied()) {
                continue;
            }
            // Mark first, so a crash mid-run can't make it run twice.
            state.insert(schedule.name.clone(), now.date());
            self.save_state(&state);
            info!(schedule = %schedule.name, workflow = %schedule.workflow, "scheduled run");
            let users = if schedule.per_user {
                self.notifier.users()
            } else {
                Vec::new()
            };
            if users.is_empty() {
                let message = self.run_once(schedule, None).await;
                if !message.trim().is_empty() {
                    self.notifier.notify(&message).await;
                }
            } else {
                // Each person gets a run with their own data and their own message.
                for user in &users {
                    let message = self.run_once(schedule, Some(user)).await;
                    if !message.trim().is_empty() {
                        self.notifier.notify_user(user, &message).await;
                    }
                }
            }
            ran.push(schedule.name.clone());
        }
        ran
    }

    /// Last run date per schedule, stored as "YYYY-MM-DD".
    /// Run the schedule's workflow once; the text to send.
    async fn run_once(&self, schedule: &ScheduleSpec, user: Option<&str>) -> String {
        match self
            .kit
            .start_for(&schedule.workflow, schedule.inputs.clone(), user)
            .await
        {
            Ok(run) => match run.status {
                RunStatus::Done => run.output.unwrap_or_default(),
                RunStatus::WaitingApproval { message, .. } => {
                    format!(
                        "{message}\n\n(waiting for approval: agentkit approve {})",
                        run.id
                    )
                }
                RunStatus::Failed { error, .. } => {
                    format!(
                        "The scheduled '{}' didn't work this time: {error}",
                        schedule.name
                    )
                }
                other => format!("The scheduled '{}' ended: {}", schedule.name, other.label()),
            },
            Err(err) => format!("The scheduled '{}' couldn't start: {err}", schedule.name),
        }
    }

    fn load_state(&self) -> BTreeMap<String, NaiveDate> {
        let saved: BTreeMap<String, String> = fs::read_to_string(&self.state_path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        saved
            .into_iter()
            .filter_map(|(name, date)| {
                Some((name, NaiveDate::parse_from_str(&date, "%Y-%m-%d").ok()?))
            })
            .collect()
    }

    fn save_state(&self, state: &BTreeMap<String, NaiveDate>) {
        let saved: BTreeMap<&String, String> = state
            .iter()
            .map(|(name, date)| (name, date.format("%Y-%m-%d").to_string()))
            .collect();
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.state_path.parent() {
                fs::create_dir_all(dir)?;
            }
            fs::write(&self.state_path, serde_json::to_string_pretty(&saved)?)
        };
        if let Err(err) = write() {
            warn!(%err, "could not save the schedule state");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schedule(at: &str, days: &[&str]) -> ScheduleSpec {
        ScheduleSpec {
            name: "s".into(),
            description: String::new(),
            workflow: "w".into(),
            at: at.into(),
            days: days.iter().map(|d| d.to_string()).collect(),
            inputs: Default::default(),
            per_user: false,
        }
    }

    fn at(date: &str, time: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(&format!("{date} {time}"), "%Y-%m-%d %H:%M").unwrap()
    }

    #[test]
    fn due_once_a_day_after_its_time() {
        let daily = schedule("08:00", &[]);
        assert!(!is_due(&daily, at("2026-12-14", "07:59"), None));
        assert!(is_due(&daily, at("2026-12-14", "08:00"), None));
        assert!(
            is_due(&daily, at("2026-12-14", "21:30"), None),
            "catches up later the same day"
        );
        let ran_today = NaiveDate::from_ymd_opt(2026, 12, 14);
        assert!(!is_due(&daily, at("2026-12-14", "09:00"), ran_today));
        assert!(is_due(&daily, at("2026-12-15", "08:01"), ran_today));
    }

    #[test]
    fn only_on_its_days() {
        // 2026-12-14 is a Monday.
        let twice_a_week = schedule("18:00", &["mon", "thu"]);
        assert!(is_due(&twice_a_week, at("2026-12-14", "18:00"), None));
        assert!(!is_due(&twice_a_week, at("2026-12-15", "18:00"), None));
        assert!(is_due(&twice_a_week, at("2026-12-17", "19:00"), None));
        assert!(!is_due(
            &schedule("8 o'clock", &[]),
            at("2026-12-14", "12:00"),
            None
        ));
    }
}
