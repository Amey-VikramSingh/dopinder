//! The LeetCode and GitHub tools against fake servers.

use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use engine_core::{Tool, ToolContext};
use engine_tools::{github::GitHub, leetcode::LeetCode};
use serde_json::{Value, json};

fn ctx() -> ToolContext {
    ToolContext {
        data_dir: ".".into(),
    }
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

// --- LeetCode --------------------------------------------------------------

type Seen = Arc<Mutex<Vec<Value>>>;

async fn fake_leetcode(
    State(seen): State<Seen>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert!(headers.get("referer").is_some(), "LeetCode wants a Referer");
    seen.lock().unwrap().push(body.clone());
    let query = body["query"].as_str().unwrap();
    if query.contains("questionList") {
        let tags = &body["variables"]["filters"]["tags"];
        if tags == &json!(["no-such-topic"]) {
            return Json(
                json!({"data": {"problemsetQuestionList": {"total": 0, "questions": []}}}),
            );
        }
        return Json(
            json!({"data": {"problemsetQuestionList": {"total": 3, "questions": [
                {"title": "Paid One", "titleSlug": "paid-one", "difficulty": "Medium", "paidOnly": true, "acRate": 50.0, "topicTags": [{"name": "Array"}]},
                {"title": "Two Sum", "titleSlug": "two-sum", "difficulty": "Medium", "paidOnly": false, "acRate": 52.3, "topicTags": [{"name": "Array"}, {"name": "Hash Table"}]},
                {"title": "Coin Change", "titleSlug": "coin-change", "difficulty": "Medium", "paidOnly": false, "acRate": 45.1, "topicTags": [{"name": "Dynamic Programming"}]}
            ]}}}),
        );
    }
    if query.contains("question(titleSlug") {
        if body["variables"]["titleSlug"] == "missing" {
            return Json(json!({"data": {"question": null}}));
        }
        return Json(json!({"data": {"question": {
            "title": "Coin Change", "titleSlug": "coin-change", "difficulty": "Medium", "isPaidOnly": false,
            "content": "<p>Return the <strong>fewest</strong> coins.</p><pre>Input: coins = [1,2,5]</pre>",
            "topicTags": [{"name": "Dynamic Programming"}]
        }}}));
    }
    Json(json!({"data": {"activeDailyCodingChallengeQuestion": {
        "date": "2026-12-13", "link": "/problems/coin-change/",
        "question": {"title": "Coin Change", "titleSlug": "coin-change", "difficulty": "Medium", "topicTags": [{"name": "Dynamic Programming"}]}
    }}}))
}

async fn leetcode() -> (Arc<LeetCode>, Seen) {
    let seen: Seen = Arc::default();
    let base = serve(
        Router::new()
            .route("/graphql", post(fake_leetcode))
            .with_state(seen.clone()),
    )
    .await;
    (
        LeetCode::with_endpoint(reqwest::Client::new(), format!("{base}/graphql")),
        seen,
    )
}

#[tokio::test]
async fn picking_skips_premium_and_practised_problems() {
    let (lc, seen) = leetcode().await;
    let (pick, _, _) = lc.tools();
    for _ in 0..10 {
        let out = pick
            .run(json!({"difficulty": "medium", "topic": "Dynamic Programming", "exclude": ["two-sum"]}), &ctx())
            .await
            .unwrap();
        assert!(out.starts_with("Coin Change (Medium)"), "{out}");
        assert!(out.contains("https://leetcode.com/problems/coin-change/"));
    }
    let first = seen.lock().unwrap()[0].clone();
    assert_eq!(
        first["variables"]["filters"],
        json!({"difficulty": "MEDIUM", "tags": ["dynamic-programming"]})
    );

    let none = pick
        .run(json!({"topic": "no such topic"}), &ctx())
        .await
        .unwrap();
    assert!(none.contains("No LeetCode problems match"));
    assert!(
        pick.run(json!({"difficulty": "extreme"}), &ctx())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn problems_and_the_daily_challenge_read_as_text() {
    let (lc, _) = leetcode().await;
    let (_, problem, daily) = lc.tools();
    let out = problem
        .run(
            json!({"slug": "https://leetcode.com/problems/coin-change/description/"}),
            &ctx(),
        )
        .await
        .unwrap();
    assert!(out.contains("Coin Change (Medium)"));
    assert!(out.contains("Return the fewest coins."));
    assert!(out.contains("Input: coins = [1,2,5]"));
    assert!(!out.contains("<strong>"));
    let missing = problem
        .run(json!({"slug": "missing"}), &ctx())
        .await
        .unwrap();
    assert!(missing.contains("no LeetCode problem"));

    let today = daily.run(json!({}), &ctx()).await.unwrap();
    assert!(today.contains("Daily challenge for 2026-12-13: Coin Change"));
}

#[tokio::test]
async fn leetcode_errors_are_plain() {
    let base =
        serve(Router::new().route("/graphql", post(|| async { StatusCode::FORBIDDEN }))).await;
    let lc = LeetCode::with_endpoint(reqwest::Client::new(), format!("{base}/graphql"));
    let (_, _, daily) = lc.tools();
    let err = daily.run(json!({}), &ctx()).await.unwrap_err().to_string();
    assert!(
        err.contains("403") && err.contains("try again later"),
        "{err}"
    );
}

// --- GitHub ----------------------------------------------------------------

fn recent(days_ago: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::days(days_ago)).to_rfc3339()
}

async fn fake_search(
    State(base): State<Arc<Mutex<String>>>,
    Query(q): Query<Vec<(String, String)>>,
) -> Json<Value> {
    let query = &q.iter().find(|(k, _)| k == "q").unwrap().1;
    assert!(query.contains("label:\"good first issue\""), "{query}");
    assert!(query.contains("no:assignee"));
    assert!(query.contains("language:python"));
    assert!(query.contains("rag"));
    let api = base.lock().unwrap().clone();
    Json(json!({"items": [
        {"title": "Dead project issue", "html_url": "https://github.com/old/repo/issues/1", "repository_url": format!("{api}/repos/old/repo"), "comments": 0, "created_at": "2026-12-01T00:00:00Z"},
        {"title": "Add retries to the RAG loader", "html_url": "https://github.com/good/rag/issues/42", "repository_url": format!("{api}/repos/good/rag"), "comments": 2, "created_at": "2026-12-05T00:00:00Z"},
        {"title": "Busy issue", "html_url": "https://github.com/good/rag/issues/43", "repository_url": format!("{api}/repos/good/rag"), "comments": 20, "created_at": "2026-12-05T00:00:00Z"},
        {"title": "Tiny project", "html_url": "https://github.com/tiny/x/issues/2", "repository_url": format!("{api}/repos/tiny/x"), "comments": 0, "created_at": "2026-12-05T00:00:00Z"}
    ]}))
}

async fn fake_repo(Path((owner, name)): Path<(String, String)>) -> impl IntoResponse {
    let repo = match (owner.as_str(), name.as_str()) {
        ("old", "repo") => {
            json!({"full_name": "old/repo", "stargazers_count": 5000, "pushed_at": recent(400), "archived": false})
        }
        ("good", "rag") => {
            json!({"full_name": "good/rag", "description": "A RAG toolkit", "stargazers_count": 1200, "language": "Python", "pushed_at": recent(2), "archived": false})
        }
        ("tiny", "x") => {
            json!({"full_name": "tiny/x", "stargazers_count": 3, "pushed_at": recent(1), "archived": false})
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    Json(repo).into_response()
}

async fn fake_issue(Path((owner, name, number)): Path<(String, String, u64)>) -> impl IntoResponse {
    if (owner.as_str(), name.as_str(), number) != ("good", "rag", 42) {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({
        "title": "Add retries to the RAG loader", "state": "open", "comments": 1,
        "labels": [{"name": "good first issue"}, {"name": "enhancement"}],
        "assignees": [], "body": "The loader fails on flaky networks. Add retries with backoff."
    }))
    .into_response()
}

async fn fake_comments() -> Json<Value> {
    Json(json!([{"user": {"login": "maintainer"}, "body": "Happy to review a PR for this!"}]))
}

async fn fake_contents(Path((_, _, path)): Path<(String, String, String)>) -> impl IntoResponse {
    if path == "CONTRIBUTING.md" {
        Json(json!({"name": "CONTRIBUTING.md"})).into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

async fn github() -> Arc<GitHub> {
    let base = Arc::new(Mutex::new(String::new()));
    let app = Router::new()
        .route("/search/issues", get(fake_search))
        .route("/repos/{owner}/{name}", get(fake_repo))
        .route("/repos/{owner}/{name}/issues/{number}", get(fake_issue))
        .route(
            "/repos/{owner}/{name}/issues/{number}/comments",
            get(fake_comments),
        )
        .route("/repos/{owner}/{name}/contents/{*path}", get(fake_contents))
        .with_state(base.clone());
    let url = serve(app).await;
    *base.lock().unwrap() = url.clone();
    GitHub::with_base(reqwest::Client::new(), url, None)
}

#[tokio::test]
async fn only_live_established_projects_are_suggested() {
    let gh = github().await;
    let (find, _) = gh.tools();
    let out = find
        .run(json!({"keywords": "rag", "language": "python"}), &ctx())
        .await
        .unwrap();
    assert!(
        out.contains("Add retries to the RAG loader (good/rag, 1200 stars, Python)"),
        "{out}"
    );
    assert!(out.contains("https://github.com/good/rag/issues/42"));
    assert!(!out.contains("Dead project"), "no commits for 400 days");
    assert!(!out.contains("Busy issue"), "too many people already on it");
    assert!(!out.contains("Tiny project"), "below the star threshold");
}

#[tokio::test]
async fn an_issue_comes_with_what_is_needed_to_start() {
    let gh = github().await;
    let (_, issue) = gh.tools();
    let out = issue
        .run(
            json!({"url": "https://github.com/good/rag/issues/42"}),
            &ctx(),
        )
        .await
        .unwrap();
    assert!(out.contains("good/rag #42: Add retries to the RAG loader"));
    assert!(out.contains("assigned to: nobody"));
    assert!(out.contains("labels: good first issue, enhancement"));
    assert!(out.contains("A RAG toolkit | 1200 stars | Python"));
    assert!(
        out.contains("contributing guide: https://github.com/good/rag/blob/HEAD/CONTRIBUTING.md")
    );
    assert!(out.contains("maintainer: Happy to review a PR"));
    let missing = issue
        .run(
            json!({"url": "https://github.com/good/rag/issues/9"}),
            &ctx(),
        )
        .await
        .unwrap();
    assert!(missing.contains("doesn't exist"));
    assert!(
        issue
            .run(json!({"url": "not a link"}), &ctx())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn rate_limits_explain_the_token() {
    let limited = || async {
        (
            StatusCode::FORBIDDEN,
            [("x-ratelimit-remaining", "0")],
            "{}",
        )
    };
    let base = serve(Router::new().route("/search/issues", get(limited))).await;
    let gh = GitHub::with_base(reqwest::Client::new(), base, None);
    let (find, _) = gh.tools();
    let err = find.run(json!({}), &ctx()).await.unwrap_err().to_string();
    assert!(err.contains("GITHUB_TOKEN"), "{err}");
}

#[tokio::test]
async fn other_refusals_pass_on_githubs_reason() {
    let refused = || async {
        (
            StatusCode::FORBIDDEN,
            Json(json!({"message": "Resource not accessible"})),
        )
    };
    let base = serve(Router::new().route("/search/issues", get(refused))).await;
    let gh = GitHub::with_base(reqwest::Client::new(), base, None);
    let (find, _) = gh.tools();
    let err = find.run(json!({}), &ctx()).await.unwrap_err().to_string();
    assert!(
        err.contains("Resource not accessible") && !err.contains("rate limit"),
        "{err}"
    );
}
