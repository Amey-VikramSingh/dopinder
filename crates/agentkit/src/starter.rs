//! Project templates, built into the program so `agentkit new` works
//! anywhere.
//!
//! - `front-desk` (default): a coaching-institute front desk; the starter
//!   for client agents.
//! - `coding-coach`: daily LeetCode practice and open-source issues on
//!   Telegram (Amey's own coach).

use std::{fs, path::Path};

use anyhow::{Context, Result, bail};

pub const DEFAULT_TEMPLATE: &str = "front-desk";

type Files = &'static [(&'static str, &'static str)];

const FRONT_DESK: Files = &[
    ("project.toml", include_str!("../starter/project.toml")),
    (
        "agents/desk.toml",
        include_str!("../starter/agents/desk.toml"),
    ),
    (
        "agents/counsellor.toml",
        include_str!("../starter/agents/counsellor.toml"),
    ),
    (
        "workflows/enquiry.toml",
        include_str!("../starter/workflows/enquiry.toml"),
    ),
    (
        "knowledge/institute.md",
        include_str!("../starter/knowledge/institute.md"),
    ),
];

const CODING_COACH: Files = &[
    (
        "project.toml",
        include_str!("../templates/coding-coach/project.toml"),
    ),
    (
        "agents/coach.toml",
        include_str!("../templates/coding-coach/agents/coach.toml"),
    ),
    (
        "workflows/daily_problem.toml",
        include_str!("../templates/coding-coach/workflows/daily_problem.toml"),
    ),
    (
        "workflows/oss_issues.toml",
        include_str!("../templates/coding-coach/workflows/oss_issues.toml"),
    ),
    (
        "workflows/weekly_review.toml",
        include_str!("../templates/coding-coach/workflows/weekly_review.toml"),
    ),
    (
        "schedules/daily_problem.toml",
        include_str!("../templates/coding-coach/schedules/daily_problem.toml"),
    ),
    (
        "schedules/oss_issues.toml",
        include_str!("../templates/coding-coach/schedules/oss_issues.toml"),
    ),
    (
        "schedules/weekly_review.toml",
        include_str!("../templates/coding-coach/schedules/weekly_review.toml"),
    ),
    (
        "knowledge/practice-plan.md",
        include_str!("../templates/coding-coach/knowledge/practice-plan.md"),
    ),
];

const TEMPLATES: &[(&str, Files)] = &[
    (DEFAULT_TEMPLATE, FRONT_DESK),
    ("coding-coach", CODING_COACH),
];

/// Copy a template into `folder`, which must not exist yet (so nothing of
/// the user's is ever overwritten).
pub fn write(template: &str, folder: &Path) -> Result<()> {
    let Some((_, files)) = TEMPLATES.iter().find(|(name, _)| *name == template) else {
        let names: Vec<&str> = TEMPLATES.iter().map(|(name, _)| *name).collect();
        bail!(
            "no template called '{template}' (there are: {})",
            names.join(", ")
        );
    };
    if folder.exists() {
        bail!(
            "'{}' already exists; pick a new folder name",
            folder.display()
        );
    }
    for (name, text) in *files {
        let path = folder.join(name);
        fs::create_dir_all(path.parent().unwrap())
            .with_context(|| format!("could not create {}", path.display()))?;
        fs::write(&path, text).with_context(|| format!("could not write {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use engine_core::{Brain, testing::ScriptedBrain};
    use engine_flow::{Kit, Project};

    use super::*;

    /// A kit with the same tools the real program offers.
    fn kit(folder: &Path) -> Kit {
        let http = reqwest_client();
        let leetcode = engine_tools::leetcode::LeetCode::new(http.clone());
        let (pick, problem, daily) = leetcode.tools();
        let github = engine_tools::github::GitHub::new(http.clone(), None);
        let (find, issue) = github.tools();
        Kit::builder(Project::load(folder).unwrap())
            .brains(|_| Ok(Box::new(ScriptedBrain::default()) as Box<dyn Brain>))
            .tool(engine_tools::web::ReadWebpageTool::new(http))
            .tool(pick)
            .tool(problem)
            .tool(daily)
            .tool(find)
            .tool(issue)
            .build()
    }

    fn reqwest_client() -> reqwest::Client {
        engine_tools::web::http_client().unwrap()
    }

    #[test]
    fn the_front_desk_is_valid() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("client");
        write(DEFAULT_TEMPLATE, &folder).unwrap();
        let kit = kit(&folder);
        assert_eq!(kit.check(), Vec::<String>::new());
        assert_eq!(kit.project().agents.len(), 2);
        assert!(kit.project().knowledge.search("NEET fees", 1)[0].heading == "Fees");
        assert!(
            write(DEFAULT_TEMPLATE, &folder).is_err(),
            "never overwrites"
        );
    }

    #[test]
    fn the_coding_coach_is_valid() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("coach");
        write("coding-coach", &folder).unwrap();
        let kit = kit(&folder);
        assert_eq!(kit.check(), Vec::<String>::new());
        let project = kit.project();
        assert_eq!(project.workflows.len(), 3);
        assert_eq!(project.schedules.len(), 3);
        assert!(project.schedules["oss_issues"].days.is_empty(), "every day");
        let coach = kit.agent("coach").unwrap();
        let mut tools: Vec<&str> = coach.tools().names().collect();
        tools.sort();
        assert_eq!(
            tools,
            [
                "github_find_issues",
                "github_issue",
                "leetcode_daily",
                "leetcode_pick_problem",
                "leetcode_problem",
                "read_records",
                "read_webpage",
                "save_record",
                "search_knowledge"
            ]
        );
    }

    #[test]
    fn unknown_templates_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let err = write("pizza", &dir.path().join("x"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("front-desk, coding-coach"), "{err}");
    }

    #[tokio::test]
    async fn the_morning_workflow_sends_and_logs_the_daily_challenge() {
        use axum::{Json, Router, routing::post};
        use engine_core::{Message, testing::tool_call};
        use serde_json::{Value, json};

        // A fake LeetCode whose daily challenge is Coin Change.
        async fn fake(Json(body): Json<Value>) -> Json<Value> {
            assert!(
                body["query"]
                    .as_str()
                    .unwrap()
                    .contains("activeDailyCodingChallengeQuestion")
            );
            Json(json!({"data": {"activeDailyCodingChallengeQuestion": {
                "date": "2026-12-14", "link": "/problems/coin-change/",
                "question": {"title": "Coin Change", "titleSlug": "coin-change", "difficulty": "Medium",
                             "topicTags": [{"name": "Dynamic Programming"}]}
            }}}))
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, Router::new().route("/graphql", post(fake)))
                .await
                .unwrap()
        });

        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("coach");
        write("coding-coach", &folder).unwrap();
        let brain = ScriptedBrain::new(vec![
            Message::assistant_with_tools("", vec![tool_call("leetcode_daily", json!({}))]),
            Message::assistant_with_tools(
                "",
                vec![tool_call(
                    "save_record",
                    json!({"collection": "practice", "fields": {"slug": "coin-change", "title": "Coin Change", "difficulty": "Medium", "topics": "Dynamic Programming", "status": "assigned", "source": "daily"}}),
                )],
            ),
            Message::assistant(
                "Today's LeetCode Daily Challenge: Coin Change (Medium) https://leetcode.com/problems/coin-change/ Aim for 40 min. Send me your code when you're done, or ask for a hint.",
            ),
        ]);
        let leetcode = engine_tools::leetcode::LeetCode::with_endpoint(
            reqwest_client(),
            format!("http://{address}/graphql"),
        );
        let (pick, problem, daily) = leetcode.tools();
        let (find, issue) = engine_tools::github::GitHub::new(reqwest_client(), None).tools();
        let scripted = brain.clone();
        let kit = Kit::builder(Project::load(&folder).unwrap())
            .brains(move |_| Ok(Box::new(scripted.clone()) as Box<dyn Brain>))
            .tool(pick)
            .tool(problem)
            .tool(daily)
            .tool(find)
            .tool(issue)
            .tool(engine_tools::web::ReadWebpageTool::new(reqwest_client()))
            .build();

        let run = kit
            .start("daily_problem", Default::default())
            .await
            .unwrap();
        assert_eq!(run.status, engine_flow::RunStatus::Done, "{run:#?}");
        assert!(
            run.output
                .as_deref()
                .unwrap()
                .starts_with("Today's LeetCode Daily Challenge: Coin Change")
        );

        // The model saw the empty log first, then the picked problem.
        let requests = brain.requests();
        assert!(
            requests[0]
                .iter()
                .any(|m| m.content.contains("No records in practice yet."))
        );
        assert!(requests[1].iter().any(|m| {
            m.content
                .contains("Daily challenge for 2026-12-14: Coin Change")
        }));
        // And it's in the practice log for tomorrow.
        let log = std::fs::read_to_string(folder.join("data/records/practice.jsonl")).unwrap();
        assert!(log.contains("\"status\":\"assigned\"") && log.contains("coin-change"));
    }
}
