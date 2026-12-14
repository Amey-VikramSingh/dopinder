//! Structured output: ask a model for JSON in a fixed shape and get back a
//! normal Rust value.
//!
//! Products need data, not prose. A DPP generator wants a list of questions
//! with options and answers, which code then turns into a PDF. So instead of
//! parsing free text, we:
//!
//! 1. send a JSON Schema with the request (the brain hands it to the
//!    provider, which then only writes matching JSON),
//! 2. parse the reply into the caller's type `T` with serde, which also
//!    checks everything the schema couldn't (types, required fields),
//! 3. if that fails, show the model the error and ask again, once.
//!
//! ```ignore
//! #[derive(Deserialize)]
//! struct Quiz { questions: Vec<String> }
//!
//! let schema = json!({
//!     "type": "object",
//!     "properties": { "questions": { "type": "array", "items": { "type": "string" } } },
//!     "required": ["questions"]
//! });
//! let reply: StructuredReply<Quiz> =
//!     ask_structured(&brain, &[Message::user("3 questions about संधि")], &schema).await?;
//! ```

use serde::de::DeserializeOwned;
use serde_json::Value;
use tracing::warn;

use crate::{
    brain::{Brain, ChatRequest, UsageTotals},
    error::BrainError,
    message::Message,
    text::truncate_chars,
};

/// How many times we ask before giving up (the first try plus one retry).
const MAX_ATTEMPTS: usize = 2;

/// A parsed reply plus what it cost to get it (all attempts together).
#[derive(Debug, Clone)]
pub struct StructuredReply<T> {
    pub value: T,
    pub usage: UsageTotals,
}

/// Ask `brain` to answer `messages` with JSON matching `schema`, and parse it
/// into `T`. Tools are not offered: this is for producing data, not actions.
pub async fn ask_structured<T: DeserializeOwned>(
    brain: &dyn Brain,
    messages: &[Message],
    schema: &Value,
) -> Result<StructuredReply<T>, BrainError> {
    let mut conversation = messages.to_vec();
    let mut usage = UsageTotals::default();
    let mut last_error = String::new();

    for attempt in 1..=MAX_ATTEMPTS {
        let response = brain
            .chat(ChatRequest {
                messages: &conversation,
                tools: &[],
                output_schema: Some(schema),
            })
            .await?;
        usage.add(response.usage.as_ref());

        let reply = response.message;
        match serde_json::from_str::<T>(extract_json(&reply.content)) {
            Ok(value) => return Ok(StructuredReply { value, usage }),
            Err(err) => {
                last_error = err.to_string();
                warn!(attempt, error = %last_error, "structured reply didn't match; asking again");
                // Keep the bad reply in the conversation and say what's
                // wrong: a model fixes a mistake it can see far more often
                // than it avoids it on a blind retry.
                conversation.push(reply);
                conversation.push(Message::user(format!(
                    "That reply could not be used: {last_error}. Reply again with only the \
                     JSON object, following the schema exactly."
                )));
            }
        }
    }

    Err(BrainError::InvalidResponse(format!(
        "no usable JSON after {MAX_ATTEMPTS} tries (last problem: {})",
        truncate_chars(&last_error, 200)
    )))
}

/// The JSON part of a reply. Providers that honour the schema return bare
/// JSON, but small local models sometimes wrap it in a ```json fence or add a
/// sentence around it, so we cut out the outermost `{...}` or `[...]`.
fn extract_json(text: &str) -> &str {
    let text = text.trim();
    let start = text.find(['{', '[']);
    let end = text.rfind(['}', ']']);
    match (start, end) {
        (Some(start), Some(end)) if start < end => &text[start..=end],
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::json;

    use super::*;
    use crate::{message::Role, testing::ScriptedBrain};

    #[derive(Debug, Deserialize, PartialEq)]
    struct Quiz {
        questions: Vec<String>,
    }

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {"questions": {"type": "array", "items": {"type": "string"}}},
            "required": ["questions"]
        })
    }

    #[tokio::test]
    async fn parses_a_clean_reply_and_sends_the_schema() {
        let brain = ScriptedBrain::new(vec![Message::assistant(r#"{"questions": ["a", "b"]}"#)]);
        let reply: StructuredReply<Quiz> =
            ask_structured(&brain, &[Message::user("go")], &schema())
                .await
                .unwrap();
        assert_eq!(reply.value.questions, vec!["a", "b"]);
        assert_eq!(reply.usage.calls, 1);
        assert_eq!(brain.output_schemas(), vec![Some(schema())]);
    }

    #[tokio::test]
    async fn tolerates_fences_and_chatter_around_the_json() {
        let brain = ScriptedBrain::new(vec![Message::assistant(
            "Sure! Here you go:\n```json\n{\"questions\": [\"x\"]}\n```",
        )]);
        let reply: StructuredReply<Quiz> =
            ask_structured(&brain, &[Message::user("go")], &schema())
                .await
                .unwrap();
        assert_eq!(reply.value.questions, vec!["x"]);
    }

    #[tokio::test]
    async fn retries_once_and_tells_the_model_what_was_wrong() {
        let brain = ScriptedBrain::new(vec![
            Message::assistant(r#"{"qs": ["wrong field"]}"#),
            Message::assistant(r#"{"questions": ["fixed"]}"#),
        ]);
        let reply: StructuredReply<Quiz> =
            ask_structured(&brain, &[Message::user("go")], &schema())
                .await
                .unwrap();
        assert_eq!(reply.value.questions, vec!["fixed"]);
        assert_eq!(reply.usage.calls, 2);

        let second = &brain.requests()[1];
        let feedback = second.last().unwrap();
        assert_eq!(feedback.role, Role::User);
        assert!(
            feedback.content.contains("questions"),
            "names the missing field"
        );
        assert_eq!(
            second[1].role,
            Role::Assistant,
            "the bad reply is shown back"
        );
    }

    #[tokio::test]
    async fn gives_up_after_two_bad_replies() {
        let brain = ScriptedBrain::new(vec![
            Message::assistant("not json at all"),
            Message::assistant("still not json"),
        ]);
        let result: Result<StructuredReply<Quiz>, _> =
            ask_structured(&brain, &[Message::user("go")], &schema()).await;
        match result {
            Err(BrainError::InvalidResponse(message)) => assert!(message.contains("2 tries")),
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[test]
    fn extracts_the_outermost_json() {
        assert_eq!(extract_json("  {\"a\": 1} "), "{\"a\": 1}");
        assert_eq!(extract_json("text [1, 2] more"), "[1, 2]");
        assert_eq!(extract_json("no json"), "no json");
    }
}
