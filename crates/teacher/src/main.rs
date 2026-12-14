//! teacher (working name): Product 1's first slice.
//!
//! One free-form request in, PDFs out:
//!
//! ```text
//! "10th Hindi, संधि, 10 MCQs, medium"
//!    │
//!    ├─▶ model writes the paper as JSON   (engine_core::ask_structured)
//!    ├─▶ code checks it and makes sets    (paper::tidy, paper::make_sets)
//!    └─▶ Typst makes one paper per set + one answer key   (render, engine_docs)
//! ```
//!
//! Usage:
//!
//! ```text
//! cargo run -p teacher -- "10th Hindi, संधि, 10 MCQs, medium"
//! cargo run -p teacher -- "10th Hindi, संधि, 10 MCQs" --sets 4
//! cargo run -p teacher -- "..." --brain gemini:gemini-3.5-flash --out D:\papers\sandhi
//! cargo run -p teacher -- --brain gemini --list-models
//! cargo run -p teacher -- --serve          (demo web page on http://127.0.0.1:8080)
//! ```

mod brains;
mod make;
mod paper;
mod render;
mod web;

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use engine_brain::Provider;
use engine_docs::TypstRenderer;

const USAGE: &str = "\
Usage: teacher \"<request>\" [--brain <provider:model>] [--sets <1-4>] [--out <folder>]
       teacher --brain <provider> --list-models
       teacher --serve [--port 8080]

  <request>      what you want, in Hindi, English or Hinglish,
                 e.g. \"10th Hindi, संधि, 10 MCQs, medium\"
  --brain        which model writes the paper:
                   ollama:qwen2.5:7b      (default) free, on this PC
                   groq:MODEL             hosted open models   key: GROQ_API_KEY
                   gemini:MODEL           Google Gemini        key: GEMINI_API_KEY
                   openrouter:MODEL       many models          key: OPENROUTER_API_KEY
                   together:MODEL         hosted open models   key: TOGETHER_API_KEY
                   claude:MODEL           Anthropic Claude     key: ANTHROPIC_API_KEY
  --list-models  show the model names a hosted service offers your key
  --sets         versions to print, 1 to 4 (default 1). Sets B-D shuffle
                 the question order and options so neighbours can't copy;
                 one answer key covers all sets
  --out         folder for the PDFs (default: output\\<date-time>)
  --serve        run the demo web page (this PC only) instead
  --port         port for --serve (default 8080)

Save a key once with:  setx GROQ_API_KEY \"PASTE-YOUR-KEY-HERE\"
(replacing PASTE-YOUR-KEY-HERE with the real key).";

struct Args {
    request: Option<String>,
    brain: String,
    out: Option<PathBuf>,
    list_models: bool,
    serve: bool,
    port: u16,
    sets: usize,
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let args = parse_args()?;

    if args.serve {
        return web::serve(args.port).await;
    }
    if args.list_models {
        let (provider, _) = brains::split_spec(&args.brain);
        let Some(provider) = Provider::from_name(provider) else {
            bail!("--list-models works with groq, gemini, openrouter or together");
        };
        for name in brains::hosted_brain(provider, "")?.list_models().await? {
            println!("{name}");
        }
        return Ok(());
    }

    let request = args
        .request
        .with_context(|| format!("say what paper you want\n\n{USAGE}"))?;
    // Check Typst first: no point spending minutes (or money) on a paper we
    // can't print.
    let renderer = TypstRenderer::default();
    renderer.version().await?;

    let brain = brains::build_brain(&args.brain)?;
    println!("Writing the paper with {} ...", brain.name());
    let folder = args.out.unwrap_or_else(|| {
        let now = chrono::Local::now().format("%Y-%m-%d_%H%M%S").to_string();
        PathBuf::from("output").join(now)
    });
    let made = make::make_paper(&request, args.sets, brain.as_ref(), &renderer, &folder).await?;

    for note in &made.notes {
        println!("  note: {note}");
    }
    println!();
    println!(
        "{}: {} questions",
        made.paper.title,
        made.paper.questions.len()
    );
    for file in &made.outputs.papers {
        let name = match &file.label {
            Some(label) => format!("set {label} paper:"),
            None => "question paper:".to_string(),
        };
        println!("  {name:<16}{}", file.path.display());
    }
    println!("  {:<16}{}", "answer key:", made.outputs.answers.display());
    println!("  {:<16}{}", "raw data:", made.outputs.data.display());
    println!(
        "  took {:.0}s, {} model call(s), cost {}",
        made.seconds,
        made.usage.calls,
        make::describe_cost(&made.usage)
    );
    Ok(())
}

fn parse_args() -> Result<Args> {
    let mut parsed = Args {
        request: None,
        brain: brains::LOCAL_DEFAULT.to_string(),
        out: None,
        list_models: false,
        serve: false,
        port: 8080,
        sets: 1,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--brain" => parsed.brain = args.next().context("--brain needs a value")?,
            "--out" => {
                parsed.out = Some(PathBuf::from(args.next().context("--out needs a folder")?));
            }
            "--list-models" => parsed.list_models = true,
            "--serve" => parsed.serve = true,
            "--sets" => {
                let count: usize = args
                    .next()
                    .context("--sets needs a number")?
                    .parse()
                    .context("--sets must be a number from 1 to 4")?;
                if !(1..=paper::MAX_SETS).contains(&count) {
                    bail!("--sets must be from 1 to {}", paper::MAX_SETS);
                }
                parsed.sets = count;
            }
            "--port" => {
                parsed.port = args
                    .next()
                    .context("--port needs a number")?
                    .parse()
                    .context("--port must be a number like 8080")?;
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other if other.starts_with("--") => bail!("unknown option {other}\n\n{USAGE}"),
            text if !text.trim().is_empty() => parsed.request = Some(text.to_string()),
            _ => {}
        }
    }
    Ok(parsed)
}
