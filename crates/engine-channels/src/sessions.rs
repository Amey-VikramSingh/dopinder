//! Conversations that last across messages, shared by every channel.
//!
//! Each (agent, session id) pair keeps its own agent with its own history:
//! a website visitor, a Telegram chat, a WhatsApp number. Messages in one
//! session are handled one at a time; different sessions run in parallel.
//!
//! Limits protect the client's bill: a cap on message length, on messages
//! per session per window, and on how many sessions are kept in memory
//! (the least recently used one is dropped first).

use std::{
    collections::{HashMap, VecDeque},
    hash::{BuildHasher, Hasher},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use engine_core::{Agent, UsageTotals};
use engine_flow::{FlowError, Kit};
use serde::Serialize;
use thiserror::Error;
use tracing::info;

#[derive(Debug, Clone)]
pub struct SessionLimits {
    /// Longest message accepted, in characters.
    pub max_message_chars: usize,
    /// Messages one session may send per `window`.
    pub max_messages_per_window: usize,
    pub window: Duration,
    /// Sessions kept in memory at once.
    pub max_sessions: usize,
}

impl Default for SessionLimits {
    fn default() -> Self {
        Self {
            max_message_chars: 4_000,
            max_messages_per_window: 20,
            window: Duration::from_secs(10 * 60),
            max_sessions: 1_000,
        }
    }
}

#[derive(Debug, Error)]
pub enum ChatError {
    #[error("{0}")]
    BadRequest(String),
    #[error("there is no agent called '{0}'")]
    UnknownAgent(String),
    #[error("too many messages; please wait a few minutes")]
    TooMany,
    /// The agent or its model failed.
    #[error("{0}")]
    Failed(String),
}

impl From<FlowError> for ChatError {
    fn from(err: FlowError) -> Self {
        match err {
            FlowError::UnknownAgent(name) => ChatError::UnknownAgent(name),
            other => ChatError::Failed(other.to_string()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatReply {
    pub session_id: String,
    pub reply: String,
    pub model_calls: u64,
    pub cost_usd: f64,
}

struct Session {
    agent: Agent,
    /// When recent messages arrived, for the rate limit.
    recent: VecDeque<Instant>,
}

struct Slot {
    session: Arc<tokio::sync::Mutex<Session>>,
    last_used: Instant,
}

pub struct Sessions {
    kit: Kit,
    limits: SessionLimits,
    slots: Mutex<HashMap<String, Slot>>,
}

impl Sessions {
    pub fn new(kit: Kit, limits: SessionLimits) -> Self {
        Self {
            kit,
            limits,
            slots: Mutex::new(HashMap::new()),
        }
    }

    pub fn kit(&self) -> &Kit {
        &self.kit
    }

    /// One message in a conversation. `session_id` = None starts a new one
    /// (its id comes back in the reply, to send with the next message).
    pub async fn chat(
        &self,
        agent: &str,
        session_id: Option<&str>,
        message: &str,
    ) -> Result<ChatReply, ChatError> {
        let message = message.trim();
        if message.is_empty() {
            return Err(ChatError::BadRequest("the message is empty".into()));
        }
        if message.chars().count() > self.limits.max_message_chars {
            return Err(ChatError::BadRequest(format!(
                "the message is too long (at most {} characters)",
                self.limits.max_message_chars
            )));
        }
        let session_id = match session_id {
            Some(id) => {
                check_session_id(id)?;
                id.to_string()
            }
            None => new_session_id(),
        };
        let session = self.slot(agent, &session_id)?;
        let mut session = session.lock().await;

        let now = Instant::now();
        while session
            .recent
            .front()
            .is_some_and(|time| now.duration_since(*time) > self.limits.window)
        {
            session.recent.pop_front();
        }
        if session.recent.len() >= self.limits.max_messages_per_window {
            return Err(ChatError::TooMany);
        }
        session.recent.push_back(now);

        let reply = session
            .agent
            .run_turn(message)
            .await
            .map_err(|err| ChatError::Failed(err.to_string()))?;
        let usage: UsageTotals = *session.agent.last_turn_usage();
        Ok(ChatReply {
            session_id,
            reply,
            model_calls: usage.calls,
            cost_usd: usage.cost_usd,
        })
    }

    /// Put a message the agent sent first (e.g. a scheduled daily message)
    /// into a conversation, so a reply like "hint please" makes sense.
    pub async fn remember(
        &self,
        agent: &str,
        session_id: &str,
        text: &str,
    ) -> Result<(), ChatError> {
        check_session_id(session_id)?;
        let session = self.slot(agent, session_id)?;
        session
            .lock()
            .await
            .agent
            .add_exchange("(Scheduled check-in: send me today's message.)", text);
        Ok(())
    }

    /// Forget a conversation (e.g. Telegram's /reset).
    pub fn reset(&self, agent: &str, session_id: &str) {
        self.slots.lock().unwrap().remove(&key(agent, session_id));
    }

    pub fn len(&self) -> usize {
        self.slots.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The session's slot, made on first use.
    fn slot(
        &self,
        agent: &str,
        session_id: &str,
    ) -> Result<Arc<tokio::sync::Mutex<Session>>, ChatError> {
        let key = key(agent, session_id);
        let mut slots = self.slots.lock().unwrap();
        if let Some(slot) = slots.get_mut(&key) {
            slot.last_used = Instant::now();
            return Ok(slot.session.clone());
        }
        // The session id doubles as the person's id, so `per_user` agents keep
        // each person's records apart (a Telegram chat is `tg<chat id>`).
        let built = self.kit.agent_for(agent, Some(session_id))?;
        if slots.len() >= self.limits.max_sessions
            && let Some(oldest) = slots
                .iter()
                .min_by_key(|(_, slot)| slot.last_used)
                .map(|(key, _)| key.clone())
        {
            info!(session = %oldest, "dropping the least recently used session");
            slots.remove(&oldest);
        }
        let session = Arc::new(tokio::sync::Mutex::new(Session {
            agent: built,
            recent: VecDeque::new(),
        }));
        slots.insert(
            key,
            Slot {
                session: session.clone(),
                last_used: Instant::now(),
            },
        );
        Ok(session)
    }
}

fn key(agent: &str, session_id: &str) -> String {
    format!("{agent}\n{session_id}")
}

fn check_session_id(id: &str) -> Result<(), ChatError> {
    if id.is_empty()
        || id.len() > 80
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(ChatError::BadRequest(
            "session_id must be up to 80 letters, digits, - or _".into(),
        ));
    }
    Ok(())
}

/// 128 unpredictable bits as hex, so one visitor can't guess another's
/// session and read their conversation. `RandomState` is seeded from the
/// operating system's randomness.
pub fn new_session_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut parts = [0u64; 2];
    for part in &mut parts {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u64(count);
        hasher.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        );
        *part = hasher.finish();
    }
    format!("{:016x}{:016x}", parts[0], parts[1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_are_long_and_different() {
        let a = new_session_id();
        let b = new_session_id();
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
        check_session_id(&a).unwrap();
    }

    #[test]
    fn odd_session_ids_are_refused() {
        for bad in ["", "../x", "a b", &"x".repeat(81)] {
            assert!(check_session_id(bad).is_err(), "{bad}");
        }
        check_session_id("tg-12345").unwrap();
    }
}
