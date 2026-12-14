//! A business's own information (prices, timings, FAQs, policies) as plain
//! `.md` / `.txt` files, searchable by agents through `search_knowledge`.
//!
//! This is keyword search, not embeddings: no extra model or database, and
//! it works for small knowledge folders (a few hundred pages). Vector search
//! (pgvector) comes in E4 behind the same tool.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
    sync::Arc,
};

use async_trait::async_trait;
use engine_core::{RiskLevel, Tool, ToolContext, ToolError, parse_args};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::FlowError;

/// Sections longer than this are split at blank lines.
const MAX_CHUNK_CHARS: usize = 1_500;

/// One searchable piece: a section of a file.
#[derive(Debug, Clone)]
pub struct Chunk {
    /// File name relative to the knowledge folder.
    pub source: String,
    /// The nearest markdown heading above it ("" if none).
    pub heading: String,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct KnowledgeBase {
    chunks: Vec<Chunk>,
    /// Lowercase words of each chunk (heading words counted twice).
    words: Vec<Vec<String>>,
}

impl KnowledgeBase {
    /// Load every `.md` and `.txt` file under `dir`. A missing folder is an
    /// empty knowledge base, not an error.
    pub fn load(dir: &Path) -> Result<Self, FlowError> {
        let mut files = Vec::new();
        if dir.is_dir() {
            collect_files(dir, &mut files).map_err(|err| FlowError::load(dir, err))?;
        }
        files.sort();
        let mut chunks = Vec::new();
        for path in files {
            let text = fs::read_to_string(&path).map_err(|err| FlowError::load(&path, err))?;
            let source = path
                .strip_prefix(dir)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            chunks.extend(split_into_chunks(&source, &text));
        }
        Ok(Self::from_chunks(chunks))
    }

    pub fn from_chunks(chunks: Vec<Chunk>) -> Self {
        let words = chunks
            .iter()
            .map(|chunk| {
                let mut words = tokenize(&chunk.heading);
                words.extend(tokenize(&chunk.heading));
                words.extend(tokenize(&chunk.text));
                words
            })
            .collect();
        Self { chunks, words }
    }

    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    /// The source files, without repeats.
    pub fn sources(&self) -> Vec<&str> {
        let mut seen = HashSet::new();
        self.chunks
            .iter()
            .map(|chunk| chunk.source.as_str())
            .filter(|source| seen.insert(*source))
            .collect()
    }

    /// The best `limit` chunks for `query`, best first. Rare words count
    /// more than common ones (a simple TF-IDF).
    pub fn search(&self, query: &str, limit: usize) -> Vec<&Chunk> {
        let terms: HashSet<String> = tokenize(query).into_iter().collect();
        if terms.is_empty() || self.chunks.is_empty() {
            return Vec::new();
        }
        let total = self.chunks.len() as f64;
        let mut document_frequency: HashMap<&str, usize> = HashMap::new();
        for words in &self.words {
            let unique: HashSet<&str> = words.iter().map(String::as_str).collect();
            for term in &terms {
                if unique.contains(term.as_str()) {
                    *document_frequency.entry(term.as_str()).or_default() += 1;
                }
            }
        }
        let mut scored: Vec<(f64, usize)> = self
            .words
            .iter()
            .enumerate()
            .filter_map(|(index, words)| {
                let score: f64 = terms
                    .iter()
                    .map(|term| {
                        let count = words.iter().filter(|word| *word == term).count() as f64;
                        if count == 0.0 {
                            return 0.0;
                        }
                        let df = document_frequency.get(term.as_str()).copied().unwrap_or(1) as f64;
                        // Diminishing returns for repeats; rarer terms weigh more.
                        (1.0 + count.ln()) * (1.0 + total / df).ln()
                    })
                    .sum();
                (score > 0.0).then_some((score, index))
            })
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        scored
            .into_iter()
            .take(limit)
            .map(|(_, index)| &self.chunks[index])
            .collect()
    }
}

fn collect_files(dir: &Path, files: &mut Vec<std::path::PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_files(&path, files)?;
        } else if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "md" | "txt"))
        {
            files.push(path);
        }
    }
    Ok(())
}

/// Split at markdown headings, then split long sections at blank lines.
pub fn split_into_chunks(source: &str, text: &str) -> Vec<Chunk> {
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut heading = String::new();
    let mut body = String::new();
    for line in text.lines() {
        if line.trim_start().starts_with('#') {
            if !body.trim().is_empty() {
                sections.push((heading.clone(), std::mem::take(&mut body)));
            }
            body.clear();
            heading = line.trim_start().trim_start_matches('#').trim().to_string();
        } else {
            body.push_str(line);
            body.push('\n');
        }
    }
    if !body.trim().is_empty() {
        sections.push((heading, body));
    }

    let mut chunks = Vec::new();
    for (heading, body) in sections {
        let mut current = String::new();
        for paragraph in body.split("\n\n") {
            let paragraph = paragraph.trim();
            if paragraph.is_empty() {
                continue;
            }
            if !current.is_empty()
                && current.chars().count() + paragraph.chars().count() > MAX_CHUNK_CHARS
            {
                chunks.push(Chunk {
                    source: source.to_string(),
                    heading: heading.clone(),
                    text: std::mem::take(&mut current),
                });
            }
            if !current.is_empty() {
                current.push_str("\n\n");
            }
            current.push_str(paragraph);
        }
        if !current.is_empty() {
            chunks.push(Chunk {
                source: source.to_string(),
                heading: heading.clone(),
                text: current,
            });
        }
    }
    chunks
}

/// Lowercase words, any script (so Hindi works too), minus filler words.
fn tokenize(text: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "a", "an", "the", "is", "are", "was", "of", "to", "in", "on", "for", "and", "or", "do",
        "does", "what", "when", "where", "how", "which", "who", "i", "you", "we", "my", "your",
        "it", "this", "that", "be", "can", "with", "at", "by", "from", "me", "about", "there",
        "any", "have", "has", "will", "much", "many",
    ];
    text.split(|c: char| !c.is_alphanumeric() && !is_combining_mark(c))
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .filter(|word| !STOP.contains(&word.as_str()))
        .collect()
}

/// Vowel signs and other marks in Indic scripts aren't "alphanumeric", but
/// they are part of the word (e.g. the ि in हिंदी).
fn is_combining_mark(c: char) -> bool {
    matches!(c as u32, 0x0900..=0x0DFF) // Devanagari to Sinhala blocks
}

/// `search_knowledge`: the agent's way into the knowledge folder.
pub struct SearchKnowledgeTool {
    knowledge: Arc<KnowledgeBase>,
}

impl SearchKnowledgeTool {
    pub const NAME: &'static str = "search_knowledge";

    pub fn new(knowledge: Arc<KnowledgeBase>) -> Self {
        Self { knowledge }
    }
}

#[derive(Deserialize)]
struct SearchArgs {
    query: String,
}

#[async_trait]
impl Tool for SearchKnowledgeTool {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn description(&self) -> &str {
        "Search this business's own information (prices, fees, timings, courses, \
         policies, FAQs). Use it before answering any question about the business, \
         and answer only from what it returns."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Key words to look for, e.g. 'NEET batch fees'" }
            },
            "required": ["query"]
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, args: &Value) -> String {
        format!(
            "search knowledge for \"{}\"",
            args["query"].as_str().unwrap_or("")
        )
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: SearchArgs = parse_args(args)?;
        let hits = self.knowledge.search(&args.query, 4);
        if hits.is_empty() {
            return Ok(format!(
                "Nothing in the knowledge base matches \"{}\". Do not guess: say you \
                 don't have that information and offer to have someone get back.",
                args.query
            ));
        }
        Ok(hits
            .iter()
            .map(|chunk| {
                if chunk.heading.is_empty() {
                    format!("[{}]\n{}", chunk.source, chunk.text)
                } else {
                    format!("[{} › {}]\n{}", chunk.source, chunk.heading, chunk.text)
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n---\n\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAQ: &str = "# Fees\nNEET batch: Rs 45,000 per year.\nJEE batch: Rs 50,000.\n\n\
                       # Timings\nMorning batch 7am to 10am. Evening batch 5pm to 8pm.\n\n\
                       # हिंदी कक्षा\nहिंदी व्याकरण की कक्षा शनिवार को होती है।\n";

    fn base() -> KnowledgeBase {
        KnowledgeBase::from_chunks(split_into_chunks("faq.md", FAQ))
    }

    #[test]
    fn files_split_at_headings() {
        let chunks = split_into_chunks("faq.md", FAQ);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].heading, "Fees");
        assert!(chunks[1].text.contains("Evening"));
    }

    #[test]
    fn long_sections_split_at_paragraphs() {
        let long = format!("# Big\n{}\n\n{}", "a ".repeat(900), "b ".repeat(900));
        assert_eq!(split_into_chunks("x.md", &long).len(), 2);
    }

    #[test]
    fn search_finds_the_right_section() {
        let kb = base();
        assert_eq!(kb.search("what are the NEET fees?", 1)[0].heading, "Fees");
        assert_eq!(kb.search("evening timings", 1)[0].heading, "Timings");
        assert!(
            kb.search("the of and", 3).is_empty(),
            "filler words alone match nothing"
        );
        assert!(kb.search("swimming pool", 3).is_empty());
    }

    #[test]
    fn hindi_words_are_searchable() {
        let kb = base();
        let hits = kb.search("हिंदी व्याकरण", 1);
        assert_eq!(hits[0].heading, "हिंदी कक्षा");
    }

    #[test]
    fn a_missing_folder_is_empty() {
        let kb = KnowledgeBase::load(Path::new("/definitely/not/here")).unwrap();
        assert!(kb.is_empty());
    }

    #[tokio::test]
    async fn the_tool_cites_sources_and_admits_gaps() {
        let tool = SearchKnowledgeTool::new(Arc::new(base()));
        let ctx = ToolContext {
            data_dir: ".".into(),
        };
        let found = tool.run(json!({"query": "JEE fees"}), &ctx).await.unwrap();
        assert!(found.contains("[faq.md › Fees]"));
        let missing = tool.run(json!({"query": "hostel"}), &ctx).await.unwrap();
        assert!(missing.contains("Do not guess"));
    }
}
