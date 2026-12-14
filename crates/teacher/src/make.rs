//! Making one paper: request -> model -> checks -> PDFs. Shared by the
//! command line and the demo web page, so both behave exactly the same.

use std::{path::Path, time::Instant};

use anyhow::{Context, Result, bail};
use engine_core::{Brain, Message, UsageTotals, ask_structured};
use engine_docs::TypstRenderer;

use crate::{
    paper::{self, Paper, PaperSet},
    render::{self, Outputs},
};

/// Everything about a finished paper.
pub struct Made {
    /// The paper as the model wrote it (after `tidy`).
    pub paper: Paper,
    /// The printed versions: one, or sets A-D.
    pub sets: Vec<PaperSet>,
    /// What `tidy` fixed or dropped, for the teacher to see.
    pub notes: Vec<String>,
    pub outputs: Outputs,
    pub usage: UsageTotals,
    pub seconds: f64,
}

/// Make a paper in `set_count` versions (1 to [`paper::MAX_SETS`]). The
/// model is asked once; the sets are made by code, so extra sets cost nothing.
pub async fn make_paper(
    request: &str,
    set_count: usize,
    brain: &dyn Brain,
    renderer: &TypstRenderer,
    folder: &Path,
) -> Result<Made> {
    let started = Instant::now();
    let messages = [
        Message::system(paper::SYSTEM_PROMPT),
        Message::user(request),
    ];
    let reply = ask_structured::<Paper>(brain, &messages, &paper::schema())
        .await
        .context("the model could not write the paper")?;
    let mut paper = reply.value;

    let notes = paper::tidy(&mut paper);
    if paper.questions.is_empty() {
        bail!("no usable questions came back. Try again, or try a stronger model");
    }

    let now = chrono::Local::now();
    // A new seed every time, so two papers on the same topic differ in
    // question order and where their answers sit.
    let seed = now.timestamp_nanos_opt().unwrap_or_default() as u64;
    let sets = paper::make_sets(&paper, set_count, seed);

    let outputs = render::render(
        renderer,
        &paper,
        &sets,
        &now.format("%d-%m-%Y").to_string(),
        folder,
    )
    .await?;
    Ok(Made {
        paper,
        sets,
        notes,
        outputs,
        usage: reply.usage,
        seconds: started.elapsed().as_secs_f64(),
    })
}

/// "free (local model)", "$0.0123", or "not tracked" for services whose
/// prices we don't know.
pub fn describe_cost(usage: &UsageTotals) -> String {
    if usage.unpriced_calls > 0 {
        "not tracked for this service (see its dashboard)".to_string()
    } else if usage.cost_usd == 0.0 {
        "free (local model)".to_string()
    } else {
        format!("${:.4}", usage.cost_usd)
    }
}
