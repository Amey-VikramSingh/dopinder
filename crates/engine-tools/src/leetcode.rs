//! LeetCode tools, read-only: pick a practice problem, read a problem, get
//! the daily challenge. They never log in or submit anything: the person
//! solves the problem themselves.
//!
//! Uses LeetCode's public GraphQL endpoint (the one its own website uses).
//! It isn't an official API, so it may change; errors say so plainly.

use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher, Hasher},
    sync::Arc,
};

use async_trait::async_trait;
use engine_core::{RiskLevel, Tool, ToolContext, ToolError, parse_args};
use serde::Deserialize;
use serde_json::{Value, json};

const ENDPOINT: &str = "https://leetcode.com/graphql";
/// Longest problem statement passed to the model.
const MAX_STATEMENT_CHARS: usize = 6_000;

/// Shared by the LeetCode tools.
pub struct LeetCode {
    http: reqwest::Client,
    endpoint: String,
}

impl LeetCode {
    pub fn new(http: reqwest::Client) -> Arc<Self> {
        Self::with_endpoint(http, ENDPOINT)
    }

    /// For tests: a fake server instead of leetcode.com.
    pub fn with_endpoint(http: reqwest::Client, endpoint: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            http,
            endpoint: endpoint.into(),
        })
    }

    async fn query(&self, query: &str, variables: Value) -> Result<Value, ToolError> {
        let response = self
            .http
            .post(&self.endpoint)
            .header("Referer", "https://leetcode.com/problemset/")
            .json(&json!({ "query": query, "variables": variables }))
            .send()
            .await
            .map_err(|err| {
                ToolError::Failed(format!("could not reach LeetCode: {}", err.without_url()))
            })?;
        let status = response.status();
        if !status.is_success() {
            return Err(ToolError::Failed(format!(
                "LeetCode answered {status}; it may be blocking automated requests right now, try again later"
            )));
        }
        let body: Value = response
            .json()
            .await
            .map_err(|_| ToolError::Failed("LeetCode sent something unexpected".into()))?;
        if let Some(errors) = body.get("errors") {
            return Err(ToolError::Failed(format!("LeetCode: {errors}")));
        }
        Ok(body["data"].clone())
    }

    /// The `Arc`-wrapped tools, ready to register.
    pub fn tools(self: &Arc<Self>) -> (LeetCodePickTool, LeetCodeProblemTool, LeetCodeDailyTool) {
        (
            LeetCodePickTool(self.clone()),
            LeetCodeProblemTool(self.clone()),
            LeetCodeDailyTool(self.clone()),
        )
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListedProblem {
    title: String,
    title_slug: String,
    difficulty: String,
    #[serde(default)]
    paid_only: bool,
    #[serde(default)]
    ac_rate: f64,
    #[serde(default)]
    topic_tags: Vec<Tag>,
}

#[derive(Debug, Clone, Deserialize)]
struct Tag {
    name: String,
}

fn tag_list(tags: &[Tag]) -> String {
    tags.iter()
        .map(|t| t.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// "Dynamic Programming" / "dynamic programming" -> "dynamic-programming".
fn topic_slug(topic: &str) -> String {
    topic
        .trim()
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn random_below(limit: u64) -> u64 {
    if limit == 0 {
        return 0;
    }
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    hasher.finish() % limit
}

const LIST_QUERY: &str = "query list($categorySlug: String, $limit: Int, $skip: Int, $filters: QuestionListFilterInput) {
  problemsetQuestionList: questionList(categorySlug: $categorySlug, limit: $limit, skip: $skip, filters: $filters) {
    total: totalNum
    questions: data { title titleSlug difficulty paidOnly: isPaidOnly acRate topicTags { name } }
  }
}";

/// `leetcode_pick_problem`
pub struct LeetCodePickTool(Arc<LeetCode>);

#[derive(Deserialize)]
struct PickArgs {
    difficulty: Option<String>,
    topic: Option<String>,
    #[serde(default)]
    exclude: Vec<String>,
}

#[async_trait]
impl Tool for LeetCodePickTool {
    fn name(&self) -> &str {
        "leetcode_pick_problem"
    }

    fn description(&self) -> &str {
        "Pick a random free LeetCode problem to practise, optionally by difficulty \
         (easy, medium, hard) and topic (e.g. 'dynamic programming', 'graph', \
         'sliding window'). Pass recently practised problem slugs in exclude."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "difficulty": { "type": "string", "enum": ["easy", "medium", "hard"] },
                "topic": { "type": "string", "description": "A LeetCode topic, e.g. 'binary search'" },
                "exclude": { "type": "array", "items": { "type": "string" }, "description": "Slugs to skip, e.g. ['two-sum']" }
            }
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, args: &Value) -> String {
        format!(
            "pick a {} LeetCode problem{}",
            args["difficulty"].as_str().unwrap_or("any-level"),
            args["topic"]
                .as_str()
                .map(|t| format!(" on {t}"))
                .unwrap_or_default()
        )
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: PickArgs = parse_args(args)?;
        let mut filters = serde_json::Map::new();
        if let Some(difficulty) = &args.difficulty {
            let level = difficulty.trim().to_uppercase();
            if !matches!(level.as_str(), "EASY" | "MEDIUM" | "HARD") {
                return Err(ToolError::InvalidArgs(
                    "difficulty is easy, medium or hard".into(),
                ));
            }
            filters.insert("difficulty".into(), json!(level));
        }
        if let Some(topic) = args.topic.as_deref().filter(|t| !t.trim().is_empty()) {
            filters.insert("tags".into(), json!([topic_slug(topic)]));
        }
        let variables = |limit: u64, skip: u64| json!({ "categorySlug": "", "limit": limit, "skip": skip, "filters": Value::Object(filters.clone()) });

        // How many match, then a random page of them.
        let first = self.0.query(LIST_QUERY, variables(1, 0)).await?;
        let total = first["problemsetQuestionList"]["total"]
            .as_u64()
            .unwrap_or(0);
        if total == 0 {
            return Ok(
                "No LeetCode problems match that difficulty and topic. Try another topic name."
                    .into(),
            );
        }
        const PAGE: u64 = 50;
        let skip = random_below(total.saturating_sub(PAGE) + 1);
        let page = self.0.query(LIST_QUERY, variables(PAGE, skip)).await?;
        let problems: Vec<ListedProblem> =
            serde_json::from_value(page["problemsetQuestionList"]["questions"].clone())
                .unwrap_or_default();
        let exclude: Vec<String> = args
            .exclude
            .iter()
            .map(|s| s.trim().to_lowercase())
            .collect();
        let choices: Vec<&ListedProblem> = problems
            .iter()
            .filter(|p| !p.paid_only && !exclude.contains(&p.title_slug.to_lowercase()))
            .collect();
        let Some(problem) = choices.get(random_below(choices.len() as u64) as usize) else {
            return Ok(
                "Every matching problem on that page was premium or already practised; try again."
                    .into(),
            );
        };
        Ok(format!(
            "{} ({})\nslug: {}\ntopics: {}\nacceptance: {:.0}%\nlink: https://leetcode.com/problems/{}/",
            problem.title,
            problem.difficulty,
            problem.title_slug,
            tag_list(&problem.topic_tags),
            problem.ac_rate,
            problem.title_slug
        ))
    }
}

const PROBLEM_QUERY: &str = "query problem($titleSlug: String!) {
  question(titleSlug: $titleSlug) { title titleSlug difficulty isPaidOnly content topicTags { name } }
}";

/// `leetcode_problem`
pub struct LeetCodeProblemTool(Arc<LeetCode>);

#[derive(Deserialize)]
struct ProblemArgs {
    slug: String,
}

#[async_trait]
impl Tool for LeetCodeProblemTool {
    fn name(&self) -> &str {
        "leetcode_problem"
    }

    fn description(&self) -> &str {
        "Read a LeetCode problem's statement, difficulty and topics by its slug \
         (the part of the link after /problems/, e.g. 'two-sum'). Use it before \
         reviewing someone's solution."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "slug": { "type": "string", "description": "e.g. two-sum" } },
            "required": ["slug"]
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, args: &Value) -> String {
        format!(
            "read LeetCode problem {}",
            args["slug"].as_str().unwrap_or("?")
        )
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: ProblemArgs = parse_args(args)?;
        let slug = slug_from(&args.slug);
        let data = self
            .0
            .query(PROBLEM_QUERY, json!({ "titleSlug": slug }))
            .await?;
        let question = &data["question"];
        if question.is_null() {
            return Ok(format!("There's no LeetCode problem called '{slug}'."));
        }
        let statement = match question["content"].as_str() {
            Some(html) if !html.is_empty() => html_to_text(html),
            _ if question["isPaidOnly"] == json!(true) => {
                "(premium problem: the statement isn't public)".to_string()
            }
            _ => "(no statement)".to_string(),
        };
        let tags: Vec<Tag> =
            serde_json::from_value(question["topicTags"].clone()).unwrap_or_default();
        Ok(format!(
            "{} ({})\ntopics: {}\nlink: https://leetcode.com/problems/{slug}/\n\n{}",
            question["title"].as_str().unwrap_or(&slug),
            question["difficulty"].as_str().unwrap_or("?"),
            tag_list(&tags),
            truncate(&statement, MAX_STATEMENT_CHARS)
        ))
    }
}

/// A slug, or a full link to a problem -> the slug.
fn slug_from(input: &str) -> String {
    let input = input.trim().trim_end_matches('/');
    match input.split_once("/problems/") {
        Some((_, rest)) => rest.split('/').next().unwrap_or(rest).to_string(),
        None => input.to_lowercase().replace(' ', "-"),
    }
}

const DAILY_QUERY: &str = "query daily {
  activeDailyCodingChallengeQuestion { date link question { title titleSlug difficulty topicTags { name } } }
}";

/// `leetcode_daily`
pub struct LeetCodeDailyTool(Arc<LeetCode>);

#[async_trait]
impl Tool for LeetCodeDailyTool {
    fn name(&self) -> &str {
        "leetcode_daily"
    }

    fn description(&self) -> &str {
        "Today's official LeetCode daily challenge (title, difficulty, topics, link)."
    }

    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, _args: &Value) -> String {
        "get the LeetCode daily challenge".into()
    }

    async fn run(&self, _args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let data = self.0.query(DAILY_QUERY, json!({})).await?;
        let daily = &data["activeDailyCodingChallengeQuestion"];
        let question = &daily["question"];
        if question.is_null() {
            return Ok("LeetCode didn't return a daily challenge right now.".into());
        }
        let tags: Vec<Tag> =
            serde_json::from_value(question["topicTags"].clone()).unwrap_or_default();
        Ok(format!(
            "Daily challenge for {}: {} ({})\nslug: {}\ntopics: {}\nlink: https://leetcode.com{}",
            daily["date"].as_str().unwrap_or("today"),
            question["title"].as_str().unwrap_or("?"),
            question["difficulty"].as_str().unwrap_or("?"),
            question["titleSlug"].as_str().unwrap_or("?"),
            tag_list(&tags),
            daily["link"].as_str().unwrap_or("/problemset/")
        ))
    }
}

/// Problem statements come as HTML; the model needs plain text.
pub fn html_to_text(html: &str) -> String {
    let with_breaks = html
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("</p>", "\n")
        .replace("</li>", "\n")
        .replace("<li>", "- ")
        .replace("</pre>", "\n");
    let mut text = String::with_capacity(with_breaks.len());
    let mut in_tag = false;
    for c in with_breaks.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => text.push(c),
            _ => {}
        }
    }
    let text = text
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&");
    // Collapse runs of blank lines.
    let mut out = String::new();
    let mut blank = 0;
    for line in text.lines() {
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out.trim().to_string()
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{cut}\n[... statement shortened]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topics_become_slugs() {
        assert_eq!(topic_slug("Dynamic Programming"), "dynamic-programming");
        assert_eq!(topic_slug(" sliding window "), "sliding-window");
        assert_eq!(topic_slug("Hash-Table"), "hash-table");
    }

    #[test]
    fn links_become_slugs() {
        assert_eq!(
            slug_from("https://leetcode.com/problems/two-sum/description/"),
            "two-sum"
        );
        assert_eq!(slug_from("two-sum"), "two-sum");
        assert_eq!(slug_from("Two Sum"), "two-sum");
    }

    #[test]
    fn html_becomes_readable_text() {
        let html = "<p>Given an array <code>nums</code>, return <em>indices</em>.</p>\n\n\n<p><strong>Example:</strong></p><pre>Input: nums = [2,7]\nOutput: [0,1]</pre><ul><li>2 &lt;= n</li></ul>";
        let text = html_to_text(html);
        assert!(text.contains("Given an array nums, return indices."));
        assert!(text.contains("Input: nums = [2,7]"));
        assert!(text.contains("- 2 <= n"));
        assert!(!text.contains('<') || text.contains("<= n"));
        assert!(!text.contains("\n\n\n"));
    }

    #[test]
    fn random_stays_in_range() {
        for _ in 0..50 {
            assert!(random_below(7) < 7);
        }
        assert_eq!(random_below(0), 0);
    }
}
