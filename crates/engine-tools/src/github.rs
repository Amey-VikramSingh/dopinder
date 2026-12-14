//! GitHub tools, read-only: find beginner-friendly issues on active
//! projects, and read one issue with what's needed to start on it. They
//! never comment, fork or open pull requests: the person does that.
//!
//! Works without a token (GitHub allows about 10 searches a minute and 60
//! other requests an hour); a `GITHUB_TOKEN` (read-only, public repos) raises
//! that a lot.

use std::{collections::HashMap, sync::Arc};

use async_trait::async_trait;
use engine_core::{RiskLevel, Tool, ToolContext, ToolError, parse_args};
use serde::Deserialize;
use serde_json::{Value, json};

const API: &str = "https://api.github.com";
const MAX_BODY_CHARS: usize = 4_000;

pub struct GitHub {
    http: reqwest::Client,
    api_base: String,
    token: Option<String>,
}

impl GitHub {
    pub fn new(http: reqwest::Client, token: Option<String>) -> Arc<Self> {
        Self::with_base(http, API, token)
    }

    /// For tests: a fake server instead of api.github.com.
    pub fn with_base(
        http: reqwest::Client,
        api_base: impl Into<String>,
        token: Option<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            http,
            api_base: api_base.into(),
            token: token.filter(|t| !t.trim().is_empty()),
        })
    }

    pub fn tools(self: &Arc<Self>) -> (GitHubFindIssuesTool, GitHubIssueTool) {
        (
            GitHubFindIssuesTool(self.clone()),
            GitHubIssueTool(self.clone()),
        )
    }

    /// GET a path; `Ok(None)` for 404.
    async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Option<Value>, ToolError> {
        let mut request = self
            .http
            .get(format!("{}{path}", self.api_base))
            .query(query)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.map_err(|err| {
            ToolError::Failed(format!("could not reach GitHub: {}", err.without_url()))
        })?;
        let status = response.status().as_u16();
        let out_of_quota = response
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            == Some("0");
        match status {
            200 => Ok(Some(response.json().await.map_err(|_| {
                ToolError::Failed("GitHub sent something unexpected".into())
            })?)),
            404 => Ok(None),
            429 => Err(rate_limited()),
            403 if out_of_quota => Err(rate_limited()),
            401 => Err(ToolError::Failed(
                "GITHUB_TOKEN was refused; check it hasn't expired".into(),
            )),
            403 => {
                let message = response
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v["message"].as_str().map(|m| clip(m, 200)))
                    .unwrap_or_default();
                Err(ToolError::Failed(format!(
                    "GitHub refused the request: {message}"
                )))
            }
            other => Err(ToolError::Failed(format!("GitHub answered {other}"))),
        }
    }
}

fn rate_limited() -> ToolError {
    ToolError::Failed(
        "GitHub's rate limit was reached. Wait a few minutes, or save a read-only \
         GITHUB_TOKEN to allow more requests"
            .into(),
    )
}

#[derive(Debug, Clone, Deserialize)]
struct Repo {
    full_name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    stargazers_count: u64,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    pushed_at: Option<String>,
    #[serde(default)]
    archived: bool,
}

/// Days since an RFC 3339 time, if it parses.
fn days_since(time: &str) -> Option<i64> {
    let then = chrono::DateTime::parse_from_rfc3339(time).ok()?;
    Some((chrono::Utc::now() - then.with_timezone(&chrono::Utc)).num_days())
}

/// `https://api.github.com/repos/owner/name` -> `owner/name`.
fn repo_from_url(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("/repos/")?;
    let mut parts = rest.split('/');
    Some(format!("{}/{}", parts.next()?, parts.next()?))
}

/// `github_find_issues`
pub struct GitHubFindIssuesTool(Arc<GitHub>);

#[derive(Deserialize)]
struct FindArgs {
    keywords: Option<String>,
    language: Option<String>,
    label: Option<String>,
    min_stars: Option<u64>,
    limit: Option<usize>,
}

#[async_trait]
impl Tool for GitHubFindIssuesTool {
    fn name(&self) -> &str {
        "github_find_issues"
    }

    fn description(&self) -> &str {
        "Find open, unassigned, beginner-friendly GitHub issues on active projects. \
         Filter by keywords (e.g. 'rag', 'llm', 'api server'), programming language \
         and label (default 'good first issue'). Only projects with recent commits \
         and enough stars are returned."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "keywords": { "type": "string", "description": "Words to search for, e.g. 'vector database'" },
                "language": { "type": "string", "description": "e.g. python, typescript, rust" },
                "label": { "type": "string", "description": "Default: good first issue. Others: 'help wanted', 'documentation'" },
                "min_stars": { "type": "integer", "description": "Default 50" },
                "limit": { "type": "integer", "description": "How many to return, 1-10 (default 5)" }
            }
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, args: &Value) -> String {
        format!(
            "search GitHub issues{}{}",
            args["keywords"]
                .as_str()
                .map(|k| format!(" for '{k}'"))
                .unwrap_or_default(),
            args["language"]
                .as_str()
                .map(|l| format!(" in {l}"))
                .unwrap_or_default()
        )
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: FindArgs = parse_args(args)?;
        let limit = args.limit.unwrap_or(5).clamp(1, 10);
        let min_stars = args.min_stars.unwrap_or(50);
        let label = args
            .label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .unwrap_or("good first issue")
            .replace('"', "");
        let since = (chrono::Utc::now() - chrono::Duration::days(30)).format("%Y-%m-%d");
        let mut query = format!(
            "is:issue is:open no:assignee archived:false label:\"{label}\" updated:>{since}"
        );
        if let Some(language) = args.language.as_deref().filter(|l| !l.trim().is_empty()) {
            query.push_str(&format!(" language:{}", language.trim().replace(' ', "-")));
        }
        if let Some(keywords) = args.keywords.as_deref().filter(|k| !k.trim().is_empty()) {
            query.push(' ');
            query.push_str(keywords.trim());
        }
        let found = self
            .0
            .get(
                "/search/issues",
                &[
                    ("q", query),
                    ("per_page", "30".into()),
                    ("sort", "updated".into()),
                ],
            )
            .await?
            .unwrap_or(Value::Null);
        let items = found["items"].as_array().cloned().unwrap_or_default();
        if items.is_empty() {
            return Ok(
                "No matching open issues found. Try fewer keywords or another label.".into(),
            );
        }

        // Check each project is alive and established (a few lookups at most).
        let mut repos: HashMap<String, Option<Repo>> = HashMap::new();
        let mut picked = Vec::new();
        for item in &items {
            if picked.len() >= limit {
                break;
            }
            let Some(name) = item["repository_url"].as_str().and_then(repo_from_url) else {
                continue;
            };
            if !repos.contains_key(&name) {
                if repos.len() >= 12 {
                    continue;
                }
                let repo = self
                    .0
                    .get(&format!("/repos/{name}"), &[])
                    .await?
                    .and_then(|v| serde_json::from_value::<Repo>(v).ok());
                repos.insert(name.clone(), repo);
            }
            let Some(repo) = repos[&name].as_ref() else {
                continue;
            };
            let active = repo
                .pushed_at
                .as_deref()
                .and_then(days_since)
                .is_some_and(|days| days <= 60);
            if repo.archived || !active || repo.stargazers_count < min_stars {
                continue;
            }
            // Skip issues where several people already asked to work on it.
            if item["comments"].as_u64().unwrap_or(0) > 8 {
                continue;
            }
            picked.push(format!(
                "- {} ({}, {} stars, {})\n  {}\n  {} comments, opened {}",
                item["title"].as_str().unwrap_or("?"),
                repo.full_name,
                repo.stargazers_count,
                repo.language.as_deref().unwrap_or("?"),
                item["html_url"].as_str().unwrap_or("?"),
                item["comments"].as_u64().unwrap_or(0),
                item["created_at"]
                    .as_str()
                    .unwrap_or("?")
                    .get(..10)
                    .unwrap_or("?"),
            ));
        }
        if picked.is_empty() {
            return Ok(format!(
                "Found issues, but none on projects with at least {min_stars} stars and commits in the last 60 days. Try lowering min_stars or other keywords."
            ));
        }
        Ok(picked.join("\n"))
    }
}

/// `github_issue`
pub struct GitHubIssueTool(Arc<GitHub>);

#[derive(Deserialize)]
struct IssueArgs {
    url: String,
}

/// `https://github.com/o/r/issues/12` -> (`o/r`, 12).
fn parse_issue_url(url: &str) -> Option<(String, u64)> {
    let url = url.trim().split(['#', '?']).next()?;
    let path = url.split("github.com/").nth(1)?;
    let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    match parts.as_slice() {
        [owner, repo, "issues", number, ..] => {
            Some((format!("{owner}/{repo}"), number.parse().ok()?))
        }
        _ => None,
    }
}

#[async_trait]
impl Tool for GitHubIssueTool {
    fn name(&self) -> &str {
        "github_issue"
    }

    fn description(&self) -> &str {
        "Read a GitHub issue by its link: the description, labels, whether \
         someone is assigned or has asked to take it, recent comments, and the \
         project's details (stars, language, last commit, contributing guide)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "url": { "type": "string", "description": "e.g. https://github.com/owner/repo/issues/123" } },
            "required": ["url"]
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, args: &Value) -> String {
        format!("read GitHub issue {}", args["url"].as_str().unwrap_or("?"))
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: IssueArgs = parse_args(args)?;
        let (repo_name, number) = parse_issue_url(&args.url).ok_or_else(|| {
            ToolError::InvalidArgs(
                "give the issue's link, like https://github.com/owner/repo/issues/123".into(),
            )
        })?;
        let Some(issue) = self
            .0
            .get(&format!("/repos/{repo_name}/issues/{number}"), &[])
            .await?
        else {
            return Ok(format!(
                "Issue #{number} in {repo_name} doesn't exist or isn't public."
            ));
        };
        let repo = self
            .0
            .get(&format!("/repos/{repo_name}"), &[])
            .await?
            .and_then(|v| serde_json::from_value::<Repo>(v).ok());
        let contributing = [
            "CONTRIBUTING.md",
            ".github/CONTRIBUTING.md",
            "docs/CONTRIBUTING.md",
        ];
        let mut guide = None;
        for path in contributing {
            if self
                .0
                .get(&format!("/repos/{repo_name}/contents/{path}"), &[])
                .await?
                .is_some()
            {
                guide = Some(format!("https://github.com/{repo_name}/blob/HEAD/{path}"));
                break;
            }
        }
        let comments = if issue["comments"].as_u64().unwrap_or(0) > 0 {
            self.0
                .get(
                    &format!("/repos/{repo_name}/issues/{number}/comments"),
                    &[("per_page", "10".into())],
                )
                .await?
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let labels: Vec<&str> = issue["labels"]
            .as_array()
            .map(|labels| labels.iter().filter_map(|l| l["name"].as_str()).collect())
            .unwrap_or_default();
        let assignees: Vec<&str> = issue["assignees"]
            .as_array()
            .map(|a| a.iter().filter_map(|u| u["login"].as_str()).collect())
            .unwrap_or_default();
        let mut out = format!(
            "{} #{number}: {}\nstate: {}\nlabels: {}\nassigned to: {}\nlink: https://github.com/{repo_name}/issues/{number}\n",
            repo_name,
            issue["title"].as_str().unwrap_or("?"),
            issue["state"].as_str().unwrap_or("?"),
            if labels.is_empty() {
                "none".to_string()
            } else {
                labels.join(", ")
            },
            if assignees.is_empty() {
                "nobody".to_string()
            } else {
                assignees.join(", ")
            },
        );
        if issue.get("pull_request").is_some() {
            out.push_str("note: this is a pull request, not an issue\n");
        }
        if let Some(repo) = &repo {
            out.push_str(&format!(
                "project: {} | {} stars | {} | last commit {} days ago{}\n",
                repo.description.as_deref().unwrap_or("no description"),
                repo.stargazers_count,
                repo.language.as_deref().unwrap_or("?"),
                repo.pushed_at
                    .as_deref()
                    .and_then(days_since)
                    .map(|d| d.to_string())
                    .unwrap_or("?".into()),
                if repo.archived { " | ARCHIVED" } else { "" }
            ));
        }
        out.push_str(&format!(
            "contributing guide: {}\n\n",
            guide.as_deref().unwrap_or("none found")
        ));
        out.push_str("description:\n");
        out.push_str(&clip(
            issue["body"].as_str().unwrap_or("(empty)"),
            MAX_BODY_CHARS,
        ));
        if !comments.is_empty() {
            out.push_str("\n\nrecent comments:\n");
            for comment in comments.iter().rev().take(5).rev() {
                out.push_str(&format!(
                    "- {}: {}\n",
                    comment["user"]["login"].as_str().unwrap_or("?"),
                    clip(comment["body"].as_str().unwrap_or(""), 400).replace('\n', " ")
                ));
            }
        }
        Ok(out)
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    format!("{} [...]", text.chars().take(max).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_links_are_parsed() {
        assert_eq!(
            parse_issue_url("https://github.com/rust-lang/rust/issues/123"),
            Some(("rust-lang/rust".into(), 123))
        );
        assert_eq!(
            parse_issue_url("github.com/a/b/issues/7#issuecomment-1"),
            Some(("a/b".into(), 7))
        );
        assert_eq!(parse_issue_url("https://github.com/a/b/pull/7"), None);
        assert_eq!(parse_issue_url("nonsense"), None);
    }

    #[test]
    fn repo_names_come_from_api_links() {
        assert_eq!(
            repo_from_url("https://api.github.com/repos/owner/name"),
            Some("owner/name".into())
        );
    }
}
