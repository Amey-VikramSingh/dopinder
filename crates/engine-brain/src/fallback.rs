//! A brain that tries several brains in order.
//!
//! Hosted models get overloaded (HTTP 503), rate-limited, or retired, and a
//! demo or a teacher shouldn't fail because of it. `FallbackBrain` asks the
//! first brain; if that fails, it asks the next one with the very same
//! request, and so on. The first answer wins.
//!
//! ```text
//!   gemini-3.5-flash ── 503 overloaded ──▶ gemini-3.5-flash-lite ── answer ✓
//! ```
//!
//! Setup problems (missing or placeholder API key) are *not* passed on: the
//! next brain would only hide a mistake the user needs to fix.

use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use engine_core::{Brain, BrainError, ChatRequest, ChatResponse};
use tracing::warn;

pub struct FallbackBrain {
    brains: Vec<Box<dyn Brain>>,
    /// Which brain answered last, so `name()` can say who actually answered.
    last_used: AtomicUsize,
}

impl FallbackBrain {
    /// `None` if `brains` is empty.
    pub fn new(brains: Vec<Box<dyn Brain>>) -> Option<Self> {
        (!brains.is_empty()).then(|| Self {
            brains,
            last_used: AtomicUsize::new(0),
        })
    }
}

/// Is this error worth trying the next brain for?
fn should_fall_back(error: &BrainError) -> bool {
    !matches!(error, BrainError::Setup(_))
}

#[async_trait]
impl Brain for FallbackBrain {
    /// The brain that answered most recently (the first one before any call).
    fn name(&self) -> String {
        self.brains[self.last_used.load(Ordering::Relaxed)].name()
    }

    async fn chat(&self, request: ChatRequest<'_>) -> Result<ChatResponse, BrainError> {
        let mut last_error = None;
        for (index, brain) in self.brains.iter().enumerate() {
            match brain.chat(request).await {
                Ok(response) => {
                    self.last_used.store(index, Ordering::Relaxed);
                    return Ok(response);
                }
                Err(error) if should_fall_back(&error) => {
                    if index + 1 < self.brains.len() {
                        warn!(brain = %brain.name(), %error, "brain failed; trying the next one");
                    }
                    last_error = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        // Every brain failed: report the last error (the list is never empty).
        Err(last_error.expect("FallbackBrain always has at least one brain"))
    }
}

#[cfg(test)]
mod tests {
    use engine_core::{Message, testing::ScriptedBrain};

    use super::*;

    /// A brain that always fails with the given error.
    struct Failing(fn() -> BrainError);

    #[async_trait]
    impl Brain for Failing {
        fn name(&self) -> String {
            "failing".into()
        }
        async fn chat(&self, _: ChatRequest<'_>) -> Result<ChatResponse, BrainError> {
            Err((self.0)())
        }
    }

    fn overloaded() -> BrainError {
        BrainError::Api("HTTP 503 Service Unavailable".into())
    }

    fn ask() -> Vec<Message> {
        vec![Message::user("hi")]
    }

    fn request(messages: &[Message]) -> ChatRequest<'_> {
        ChatRequest {
            messages,
            tools: &[],
            output_schema: None,
        }
    }

    #[tokio::test]
    async fn the_next_brain_answers_when_the_first_is_overloaded() {
        let backup = ScriptedBrain::new(vec![Message::assistant("from the backup")]);
        let brain =
            FallbackBrain::new(vec![Box::new(Failing(overloaded)), Box::new(backup)]).unwrap();
        assert_eq!(brain.name(), "failing", "before any call: the first brain");

        let messages = ask();
        let reply = brain.chat(request(&messages)).await.unwrap();
        assert_eq!(reply.message.content, "from the backup");
        assert_eq!(brain.name(), "scripted", "names the brain that answered");
    }

    #[tokio::test]
    async fn setup_mistakes_are_not_hidden_by_a_fallback() {
        let backup = ScriptedBrain::new(vec![Message::assistant("should not be used")]);
        let brain = FallbackBrain::new(vec![
            Box::new(Failing(|| BrainError::Setup("placeholder key".into()))),
            Box::new(backup.clone()),
        ])
        .unwrap();
        let messages = ask();
        let error = brain.chat(request(&messages)).await.unwrap_err();
        assert!(matches!(error, BrainError::Setup(_)));
        assert!(backup.requests().is_empty(), "the backup was never asked");
    }

    #[tokio::test]
    async fn when_all_fail_the_last_error_is_reported() {
        let brain = FallbackBrain::new(vec![
            Box::new(Failing(overloaded)),
            Box::new(Failing(|| BrainError::Connection("offline".into()))),
        ])
        .unwrap();
        let messages = ask();
        let error = brain.chat(request(&messages)).await.unwrap_err();
        assert!(error.to_string().contains("offline"));
    }

    #[test]
    fn an_empty_list_is_rejected() {
        assert!(FallbackBrain::new(Vec::new()).is_none());
    }
}
