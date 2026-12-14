//! Try the GitHub and LeetCode tools against the real sites:
//! `cargo run -p engine-tools --example devsites_live`
//! (GitHub works without a token; GITHUB_TOKEN raises the rate limit.)

use engine_core::{Tool, ToolContext};
use engine_tools::{github::GitHub, leetcode::LeetCode, web::http_client};
use serde_json::json;

#[tokio::main]
async fn main() {
    let http = http_client().expect("http client");
    let ctx = ToolContext {
        data_dir: ".".into(),
    };

    let github = GitHub::new(http.clone(), std::env::var("GITHUB_TOKEN").ok());
    let (find, issue) = github.tools();
    println!("== GitHub: good first issues, python, 'llm' ==");
    match find
        .run(
            json!({"keywords": "llm", "language": "python", "limit": 3}),
            &ctx,
        )
        .await
    {
        Ok(out) => {
            println!("{out}");
            if let Some(url) = out.lines().find_map(|l| {
                l.trim()
                    .strip_prefix("https://github.com/")
                    .map(|r| format!("https://github.com/{r}"))
            }) {
                println!("\n== GitHub: first issue ==");
                match issue.run(json!({"url": url}), &ctx).await {
                    Ok(text) => println!("{}", text.chars().take(1200).collect::<String>()),
                    Err(err) => println!("error: {err}"),
                }
            }
        }
        Err(err) => println!("error: {err}"),
    }

    let leetcode = LeetCode::new(http);
    let (pick, _, daily) = leetcode.tools();
    println!("\n== LeetCode: daily ==");
    match daily.run(json!({}), &ctx).await {
        Ok(out) => println!("{out}"),
        Err(err) => println!("error: {err}"),
    }
    println!("\n== LeetCode: a medium dynamic programming problem ==");
    match pick
        .run(
            json!({"difficulty": "medium", "topic": "dynamic programming"}),
            &ctx,
        )
        .await
    {
        Ok(out) => println!("{out}"),
        Err(err) => println!("error: {err}"),
    }
}
