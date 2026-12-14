//! Paper -> PDFs. One Typst template makes every document; the `mode`
//! input picks which:
//!
//! - `mode=dpp`: one question paper, for one set (`dpp.pdf`, or
//!   `dpp-set-A.pdf`, `dpp-set-B.pdf`... when there are several sets)
//! - `mode=answers`: one answer key covering every set (`answer-key.pdf`)

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use engine_docs::TypstRenderer;
use serde_json::json;

use crate::paper::{Paper, PaperSet};

/// Built into the program, so the binary works from any folder.
const TEMPLATE: &str = include_str!("../templates/paper.typ");

/// One question paper file.
pub struct SetFile {
    /// "A", "B"...; `None` for a single set.
    pub label: Option<String>,
    pub path: PathBuf,
}

/// Where the files of one paper went.
pub struct Outputs {
    /// One question paper per set, in order.
    pub papers: Vec<SetFile>,
    /// The answer key for all sets.
    pub answers: PathBuf,
    /// The paper and its sets as JSON, handy for checking what was made.
    pub data: PathBuf,
}

/// The file name of a set's question paper.
pub fn paper_file_name(label: Option<&str>) -> String {
    match label {
        Some(label) => format!("dpp-set-{label}.pdf"),
        None => "dpp.pdf".to_string(),
    }
}

pub async fn render(
    renderer: &TypstRenderer,
    paper: &Paper,
    sets: &[PaperSet],
    date: &str,
    folder: &Path,
) -> Result<Outputs> {
    std::fs::create_dir_all(folder)
        .with_context(|| format!("could not create {}", folder.display()))?;
    let answers = folder.join("answer-key.pdf");
    let data = folder.join("paper.json");
    std::fs::write(
        &data,
        serde_json::to_string_pretty(&json!({ "paper": paper, "sets": sets }))?,
    )?;

    let mut papers = Vec::with_capacity(sets.len());
    for set in sets {
        // The template prints `paper.questions`, so give it this set's.
        let version = Paper {
            questions: set.questions.clone(),
            ..paper.clone()
        };
        let path = folder.join(paper_file_name(set.label.as_deref()));
        let input = json!({ "paper": version, "date": date, "set_label": set.label });
        renderer
            .render_pdf(TEMPLATE, &input, &[("mode", "dpp")], &path)
            .await
            .with_context(|| format!("making the question paper for set {:?}", set.label))?;
        papers.push(SetFile {
            label: set.label.clone(),
            path,
        });
    }

    let input = json!({ "paper": paper, "date": date, "sets": sets });
    renderer
        .render_pdf(TEMPLATE, &input, &[("mode", "answers")], &answers)
        .await
        .context("making the answer key")?;
    Ok(Outputs {
        papers,
        answers,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paper::{Question, make_sets};

    fn sample(language: &str) -> Paper {
        let question = |text: &str| Question {
            question: text.into(),
            options: vec![
                "विद्या + आलय".into(),
                "विद्य + आलय".into(),
                "विद्या + लय".into(),
                "विद् + यालय".into(),
            ],
            answer_index: 0,
            explanation: "आ + आ = आ (दीर्घ संधि)".into(),
        };
        Paper {
            title: "संधि — अभ्यास पत्र".into(),
            class_or_exam: "कक्षा 10".into(),
            subject: "हिंदी व्याकरण".into(),
            topic: "संधि".into(),
            language: language.into(),
            instructions: vec!["सभी प्रश्न अनिवार्य हैं।".into()],
            questions: vec![
                question("'विद्यालय' का सही संधि-विच्छेद क्या है?"),
                question("'हिमालय' का सही संधि-विच्छेद क्या है?"),
                question("'पुस्तकालय' का सही संधि-विच्छेद क्या है?"),
            ],
        }
    }

    #[test]
    fn set_file_names() {
        assert_eq!(paper_file_name(None), "dpp.pdf");
        assert_eq!(paper_file_name(Some("B")), "dpp-set-B.pdf");
    }

    /// Renders the real template. Needs Typst; skipped when it's missing.
    #[tokio::test]
    async fn template_makes_every_pdf_in_hindi_and_english() {
        let renderer = TypstRenderer::default();
        if renderer.version().await.is_err() {
            eprintln!("skipping: typst is not installed");
            return;
        }
        for (language, set_count) in [("hi", 1), ("en", 1), ("hi", 3)] {
            let dir = tempfile::tempdir().unwrap(); // deleted when dropped
            let paper = sample(language);
            let sets = make_sets(&paper, set_count, 1);
            let outputs = render(&renderer, &paper, &sets, "25-11-2026", dir.path())
                .await
                .unwrap();
            assert_eq!(outputs.papers.len(), set_count);
            let files = outputs
                .papers
                .iter()
                .map(|f| &f.path)
                .chain([&outputs.answers]);
            for pdf in files {
                let bytes = std::fs::read(pdf).unwrap();
                assert!(bytes.starts_with(b"%PDF"), "{} is a PDF", pdf.display());
            }
        }
    }
}
