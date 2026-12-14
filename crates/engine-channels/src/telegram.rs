//! A Telegram bot in front of one agent. Uses long polling, so it works
//! from any computer with internet: no public address, no webhook setup.
//!
//! Create a bot with @BotFather in Telegram, save its token in
//! `TELEGRAM_BOT_TOKEN`, and run `agentkit serve --telegram desk`.
//!
//! Each Telegram chat is its own conversation (`tg<chat id>`).
//! `/start` greets, `/reset` starts the conversation over, `/id` tells the
//! chat its id. With `allowed_chats` set (TELEGRAM_ALLOWED_CHATS), the bot
//! only talks to those chats: everyone else gets a polite "private bot".
//!
//! [`TelegramNotifier`] lets the bot message first (scheduled messages): it
//! writes to the allowed chats, or else to every chat that has used the bot.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;

use serde::Deserialize;
use serde_json::{Value, json};
use tracing::{info, warn};

use crate::{
    scheduler::Notifier,
    sessions::{ChatError, Sessions},
};

/// Telegram refuses messages longer than this.
const MAX_TELEGRAM_CHARS: usize = 4_096;

#[derive(Debug, Clone)]
pub struct TelegramConfig {
    pub token: String,
    /// The agent that answers every chat.
    pub agent: String,
    /// `https://api.telegram.org` (tests point it at a fake server).
    pub api_base: String,
    /// How long one `getUpdates` call waits for new messages.
    pub poll_seconds: u64,
    /// Only these chats may use the bot. Empty = anyone.
    pub allowed_chats: Vec<i64>,
    /// Where chats that used the bot are remembered (for scheduled
    /// messages when `allowed_chats` is empty).
    pub subscribers_file: Option<PathBuf>,
}

impl TelegramConfig {
    pub fn new(token: impl Into<String>, agent: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            agent: agent.into(),
            api_base: "https://api.telegram.org".to_string(),
            poll_seconds: 30,
            allowed_chats: Vec::new(),
            subscribers_file: None,
        }
    }

    fn allows(&self, chat_id: i64) -> bool {
        self.allowed_chats.is_empty() || self.allowed_chats.contains(&chat_id)
    }
}

/// `"123, -456"` -> `[123, -456]`; anything else is an error.
pub fn parse_chat_ids(text: &str) -> Result<Vec<i64>, String> {
    text.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.parse::<i64>()
                .map_err(|_| format!("'{part}' is not a Telegram chat id"))
        })
        .collect()
}

/// One writer at a time for the subscribers file.
static SUBSCRIBERS: Mutex<()> = Mutex::new(());

fn read_subscribers(path: &Path) -> Vec<i64> {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn add_subscriber(path: &Path, chat_id: i64) {
    let _guard = SUBSCRIBERS.lock().unwrap_or_else(|p| p.into_inner());
    let mut chats = read_subscribers(path);
    if chats.contains(&chat_id) {
        return;
    }
    chats.push(chat_id);
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(path, serde_json::to_string(&chats)?)
    };
    if let Err(err) = write() {
        warn!(%err, "could not save the Telegram chat list");
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TelegramError {
    #[error("Telegram: {0}")]
    Api(String),
}

#[derive(Clone)]
struct Bot {
    http: reqwest::Client,
    config: Arc<TelegramConfig>,
}

impl Bot {
    /// The token stays out of logs: errors mention the method, not the URL.
    async fn call(&self, method: &str, body: Value) -> Result<Value, TelegramError> {
        let url = format!("{}/bot{}/{method}", self.config.api_base, self.config.token);
        let response = self
            .http
            .post(url)
            .json(&body)
            .send()
            .await
            .map_err(|err| TelegramError::Api(format!("{method}: {}", err.without_url())))?;
        let value: Value = response
            .json()
            .await
            .map_err(|err| TelegramError::Api(format!("{method}: {}", err.without_url())))?;
        if value["ok"] != json!(true) {
            let description = value["description"].as_str().unwrap_or("unknown error");
            return Err(TelegramError::Api(format!("{method}: {description}")));
        }
        Ok(value["result"].clone())
    }

    async fn send(&self, chat_id: i64, text: &str) {
        for part in split_message(text, MAX_TELEGRAM_CHARS) {
            if let Err(err) = self
                .call("sendMessage", json!({ "chat_id": chat_id, "text": part }))
                .await
            {
                warn!(%err, chat_id, "could not send a Telegram message");
                return;
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct Update {
    update_id: i64,
    message: Option<IncomingMessage>,
}

#[derive(Debug, Deserialize)]
struct IncomingMessage {
    chat: Chat,
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Chat {
    id: i64,
}

fn new_bot(config: TelegramConfig) -> Result<Bot, TelegramError> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(config.poll_seconds + 30))
        .build()
        .map_err(|err| TelegramError::Api(err.to_string()))?;
    Ok(Bot {
        http,
        config: Arc::new(config),
    })
}

/// Check the token, then answer messages until the process stops.
/// Returns early only if the token is wrong.
pub async fn run(sessions: Arc<Sessions>, config: TelegramConfig) -> Result<(), TelegramError> {
    let bot = new_bot(config)?;
    let me = bot.call("getMe", json!({})).await?;
    info!(
        bot = me["username"].as_str().unwrap_or("?"),
        agent = %bot.config.agent,
        "Telegram bot running"
    );

    let mut offset: i64 = 0;
    loop {
        let updates = match bot
            .call(
                "getUpdates",
                json!({ "offset": offset, "timeout": bot.config.poll_seconds, "allowed_updates": ["message"] }),
            )
            .await
        {
            Ok(updates) => updates,
            Err(err) => {
                warn!(%err, "Telegram polling failed; retrying in 5 seconds");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };
        let updates: Vec<Update> = serde_json::from_value(updates).unwrap_or_default();
        for update in updates {
            offset = offset.max(update.update_id + 1);
            let Some(message) = update.message else {
                continue;
            };
            let chat_id = message.chat.id;
            let command = message
                .text
                .as_deref()
                .and_then(|t| t.split_whitespace().next())
                .unwrap_or("");
            if command == "/id" || !bot.config.allows(chat_id) {
                let reply = if command == "/id" {
                    format!("This chat's id is {chat_id}.")
                } else {
                    format!(
                        "Sorry, this is a private bot. (This chat's id is {chat_id}; the \
                         owner can add it to TELEGRAM_ALLOWED_CHATS.)"
                    )
                };
                let bot = bot.clone();
                tokio::spawn(async move { bot.send(chat_id, &reply).await });
                continue;
            }
            if let Some(path) = &bot.config.subscribers_file {
                add_subscriber(path, chat_id);
            }
            let Some(text) = message.text else {
                let bot = bot.clone();
                tokio::spawn(async move {
                    bot.send(
                        message.chat.id,
                        "Sorry, I can only read text messages for now.",
                    )
                    .await;
                });
                continue;
            };
            // Chats run in parallel; one chat's messages run in order
            // (the session lock queues them).
            let bot = bot.clone();
            let sessions = sessions.clone();
            tokio::spawn(async move {
                handle(&bot, &sessions, message.chat.id, &text).await;
            });
        }
    }
}

async fn handle(bot: &Bot, sessions: &Sessions, chat_id: i64, text: &str) {
    let session = format!("tg{chat_id}");
    let agent = &bot.config.agent;
    let command = text.split_whitespace().next().unwrap_or("");
    let text = match command {
        "/reset" => {
            sessions.reset(agent, &session);
            bot.send(chat_id, "Okay, starting a fresh conversation.")
                .await;
            return;
        }
        // Let the agent greet in its own voice.
        "/start" => "Hello!",
        _ => text,
    };
    let _ = bot
        .call(
            "sendChatAction",
            json!({ "chat_id": chat_id, "action": "typing" }),
        )
        .await;
    let reply = match sessions.chat(agent, Some(&session), text).await {
        Ok(reply) => reply.reply,
        Err(ChatError::TooMany) => {
            "You've sent a lot of messages. Please wait a few minutes.".into()
        }
        Err(ChatError::BadRequest(reason)) => format!("Sorry, {reason}."),
        Err(err) => {
            warn!(%err, chat_id, "agent failed on a Telegram message");
            "Sorry, something went wrong on our side. Please try again in a minute.".into()
        }
    };
    bot.send(chat_id, &reply).await;
}

/// Lets the bot write first: scheduled messages go to the allowed chats,
/// or to every chat that has used the bot. Each message is also added to
/// that chat's conversation, so replies to it make sense to the agent.
pub struct TelegramNotifier {
    bot: Bot,
    sessions: Arc<Sessions>,
}

impl TelegramNotifier {
    pub fn new(sessions: Arc<Sessions>, config: TelegramConfig) -> Result<Self, TelegramError> {
        Ok(Self {
            bot: new_bot(config)?,
            sessions,
        })
    }

    fn targets(&self) -> Vec<i64> {
        let config = &self.bot.config;
        if !config.allowed_chats.is_empty() {
            return config.allowed_chats.clone();
        }
        config
            .subscribers_file
            .as_deref()
            .map(read_subscribers)
            .unwrap_or_default()
    }
}

#[async_trait]
impl Notifier for TelegramNotifier {
    async fn notify(&self, text: &str) {
        let targets = self.targets();
        if targets.is_empty() {
            warn!(
                "a scheduled message is ready, but no Telegram chat has used the bot yet; send it /start"
            );
            return;
        }
        for chat_id in targets {
            self.send_to(chat_id, text).await;
        }
    }

    fn users(&self) -> Vec<String> {
        self.targets()
            .into_iter()
            .map(|id| format!("tg{id}"))
            .collect()
    }

    async fn notify_user(&self, user: &str, text: &str) {
        match user
            .strip_prefix("tg")
            .and_then(|id| id.parse::<i64>().ok())
        {
            Some(chat_id) => self.send_to(chat_id, text).await,
            None => warn!(user, "not a Telegram chat; message not sent"),
        }
    }
}

impl TelegramNotifier {
    /// Send, and add the message to that chat's conversation.
    async fn send_to(&self, chat_id: i64, text: &str) {
        self.bot.send(chat_id, text).await;
        if let Err(err) = self
            .sessions
            .remember(&self.bot.config.agent, &format!("tg{chat_id}"), text)
            .await
        {
            warn!(%err, chat_id, "could not add the scheduled message to the chat");
        }
    }
}

/// Cut long text into pieces Telegram accepts, at line breaks where possible.
fn split_message(text: &str, max: usize) -> Vec<String> {
    let text = if text.trim().is_empty() { "…" } else { text };
    let mut parts = Vec::new();
    let mut current = String::new();
    for line in text.split_inclusive('\n') {
        if current.chars().count() + line.chars().count() > max && !current.is_empty() {
            parts.push(std::mem::take(&mut current));
        }
        if line.chars().count() > max {
            let chars: Vec<char> = line.chars().collect();
            for piece in chars.chunks(max) {
                parts.push(piece.iter().collect());
            }
        } else {
            current.push_str(line);
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_id_lists_parse() {
        assert_eq!(parse_chat_ids("123, -456,").unwrap(), vec![123, -456]);
        assert!(parse_chat_ids("12a").is_err());
        assert!(parse_chat_ids("").unwrap().is_empty());
    }

    #[test]
    fn subscribers_are_kept_once_each() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data/telegram_chats.json");
        add_subscriber(&path, 5);
        add_subscriber(&path, 7);
        add_subscriber(&path, 5);
        assert_eq!(read_subscribers(&path), vec![5, 7]);
    }

    #[test]
    fn long_messages_are_split_at_lines() {
        assert_eq!(split_message("hi", 10), vec!["hi"]);
        assert_eq!(
            split_message("aaaa\nbbbb\ncc", 10),
            vec!["aaaa\nbbbb\n", "cc"]
        );
        let parts = split_message(&"x".repeat(25), 10);
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            [10, 10, 5]
        );
        assert_eq!(split_message("  ", 10), vec!["…"]);
    }
}
