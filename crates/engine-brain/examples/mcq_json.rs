//! Ask the local model for Hindi MCQs as structured JSON.
//!
//! A first taste of Product 1: the model writes *data* (questions, options,
//! answers), and code would turn that data into a PDF.
//!
//! Run it (Ollama must be running, with qwen2.5:7b downloaded):
//!
//! ```text
//! cargo run -p engine-brain --example mcq_json
//! cargo run -p engine-brain --example mcq_json -- "12th Physics: Ohm's law"
//! ```

use engine_brain::{OllamaBrain, OllamaConfig};
use engine_core::{Message, ask_structured};
use serde::Deserialize;
use serde_json::json;

/// The shape we want. serde checks the model's JSON against it.
#[derive(Debug, Deserialize)]
struct Paper {
    questions: Vec<Question>,
}

#[derive(Debug, Deserialize)]
struct Question {
    question: String,
    options: Vec<String>,
    /// Index into `options` (0 = first).
    answer_index: usize,
    explanation: String,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let topic = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "कक्षा 10 हिंदी व्याकरण: संधि".to_string());

    // The same shape as a JSON Schema, which goes to the model.
    let schema = json!({
        "type": "object",
        "properties": {
            "questions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "question": {"type": "string"},
                        "options": {"type": "array", "items": {"type": "string"}},
                        "answer_index": {"type": "integer"},
                        "explanation": {"type": "string"}
                    },
                    "required": ["question", "options", "answer_index", "explanation"]
                }
            }
        },
        "required": ["questions"]
    });

    let messages = [
        Message::system(
            "You write multiple-choice questions for Indian school and exam teachers. \
             Each question has exactly 4 options and one correct answer. \
             Write in the language of the topic. Reply only with JSON.",
        ),
        Message::user(format!(
            "Topic: {topic}\nWrite 3 questions of medium difficulty."
        )),
    ];

    let brain = OllamaBrain::new(OllamaConfig {
        temperature: 0.2,
        ..OllamaConfig::default()
    })?;
    let reply = ask_structured::<Paper>(&brain, &messages, &schema).await?;

    for (number, q) in reply.value.questions.iter().enumerate() {
        println!("{}. {}", number + 1, q.question);
        for (index, option) in q.options.iter().enumerate() {
            let mark = if index == q.answer_index { "*" } else { " " };
            println!("   {mark} ({}) {option}", (b'a' + index as u8) as char);
        }
        println!("     why: {}\n", q.explanation);
    }
    println!(
        "{} call(s), {} tokens in, {} out",
        reply.usage.calls, reply.usage.input_tokens, reply.usage.output_tokens
    );
    Ok(())
}
