//! Public usage numbers, published to GitHub so the README's badges update
//! on their own: how many people use a project's agents, and (for the coding
//! coach) how many problems they've solved.
//!
//! Only counts leave the computer: never names, chat ids or messages.
//! They go to a separate `usage` branch (in a clone kept under
//! `personal/usage-repo`), so they never mix with code commits. The badges
//! read them through shields.io.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use engine_flow::{Project, read_records};
use serde_json::json;

pub const BRANCH: &str = "usage";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageStats {
    /// People who have talked to the project's per-person agents.
    pub users: usize,
    /// Distinct problems marked solved, added up over everyone.
    pub problems_solved: usize,
}

/// Count from the project's data folder.
pub fn collect(project: &Project) -> UsageStats {
    let users_dir = project.data_dir().join("users");
    let mut users = 0;
    let mut problems_solved = 0;
    if let Ok(entries) = fs::read_dir(&users_dir) {
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            users += 1;
            let practice =
                read_records(&entry.path().join("records"), "practice").unwrap_or_default();
            let solved: HashSet<String> = practice
                .iter()
                .filter(|r| r["status"] == "solved")
                .filter_map(|r| r["slug"].as_str().map(str::to_string))
                .collect();
            problems_solved += solved.len();
        }
    }
    UsageStats {
        users,
        problems_solved,
    }
}

/// Write the badge files (shields.io "endpoint" format) into `dir/usage/`.
pub fn write_badges(dir: &Path, stats: UsageStats) -> Result<()> {
    let out = dir.join("usage");
    fs::create_dir_all(&out)?;
    let badge = |label: &str, value: usize, color: &str| json!({ "schemaVersion": 1, "label": label, "message": value.to_string(), "color": color });
    let write = |name: &str, value: serde_json::Value| -> Result<()> {
        fs::write(out.join(name), serde_json::to_string_pretty(&value)? + "\n")?;
        Ok(())
    };
    write(
        "coach-users.json",
        badge("coach users", stats.users, "blue"),
    )?;
    write(
        "problems-solved.json",
        badge("problems solved", stats.problems_solved, "brightgreen"),
    )?;
    write(
        "stats.json",
        json!({
            "users": stats.users,
            "problems_solved": stats.problems_solved,
            "updated": chrono::Local::now().format("%Y-%m-%d").to_string(),
        }),
    )?;
    Ok(())
}

/// A `git` command. On a server there is no saved GitHub login, so a
/// `GITHUB_PUSH_TOKEN` (fine-grained, Contents: read and write, this repo
/// only) is passed as an HTTP header through git's environment: it never
/// appears in the command line, the remote URL, a file or an error message.
fn git_command() -> Command {
    let mut command = Command::new("git");
    if let Ok(token) = std::env::var("GITHUB_PUSH_TOKEN")
        && !token.trim().is_empty()
    {
        let credentials = base64(format!("x-access-token:{}", token.trim()).as_bytes());
        command
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "http.https://github.com/.extraheader")
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("AUTHORIZATION: basic {credentials}"),
            )
            .env("GIT_TERMINAL_PROMPT", "0");
    }
    command
}

/// Standard base64 (for the Basic auth header).
fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn git(dir: &Path, args: &[&str]) -> Result<std::process::Output> {
    git_command()
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .with_context(|| "git isn't installed or isn't on PATH".to_string())
}

fn git_ok(dir: &Path, args: &[&str]) -> Result<()> {
    let output = git(dir, args)?;
    if !output.status.success() {
        bail!(
            "git {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// Count, write and push. Returns the stats and whether anything changed.
pub fn publish(project: &Project, repo_url: &str, clone_dir: &Path) -> Result<(UsageStats, bool)> {
    if !clone_dir.join(".git").exists() {
        if let Some(parent) = clone_dir.parent() {
            fs::create_dir_all(parent)?;
        }
        let output = git_command()
            .args([
                "clone",
                "--quiet",
                "--single-branch",
                "--branch",
                BRANCH,
                repo_url,
            ])
            .arg(clone_dir)
            .output()
            .context("git isn't installed or isn't on PATH")?;
        if !output.status.success() {
            // First time: no usage branch yet. Clone whatever is there and
            // start the branch with no files and no history of its own.
            let _ = fs::remove_dir_all(clone_dir);
            let output = git_command()
                .args(["clone", "--quiet", repo_url])
                .arg(clone_dir)
                .output()
                .context("git isn't installed or isn't on PATH")?;
            if !output.status.success() {
                bail!(
                    "could not clone {repo_url}: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            git_ok(clone_dir, &["switch", "--quiet", "--orphan", BRANCH])?;
        }
    }
    // Someone else may have pushed; never fight over it.
    let _ = git(
        clone_dir,
        &["pull", "--quiet", "--ff-only", "origin", BRANCH],
    );

    let stats = collect(project);
    write_badges(clone_dir, stats)?;
    git_ok(clone_dir, &["add", "usage"])?;
    let unchanged = git(clone_dir, &["diff", "--cached", "--quiet"])?
        .status
        .success();
    if unchanged {
        return Ok((stats, false));
    }
    let message = format!(
        "usage: {} users, {} problems solved",
        stats.users, stats.problems_solved
    );
    git_ok(clone_dir, &["commit", "--quiet", "-m", &message])?;
    git_ok(clone_dir, &["push", "--quiet", "-u", "origin", BRANCH])?;
    Ok((stats, true))
}

/// Publish now, then every `every`, forever. Failures are logged, not fatal.
pub async fn run(project_root: PathBuf, repo_url: String, clone_dir: PathBuf, every: Duration) {
    loop {
        let root = project_root.clone();
        let url = repo_url.clone();
        let dir = clone_dir.clone();
        let result = tokio::task::spawn_blocking(move || {
            let project = Project::load(&root)?;
            publish(&project, &url, &dir)
        })
        .await;
        match result {
            Ok(Ok((stats, true))) => tracing::warn!(
                users = stats.users,
                solved = stats.problems_solved,
                "usage published to GitHub"
            ),
            Ok(Ok((_, false))) => {}
            Ok(Err(err)) => tracing::warn!(%err, "could not publish usage to GitHub"),
            Err(err) => tracing::warn!(%err, "usage publishing crashed"),
        }
        tokio::time::sleep(every).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"x-access-token:abc"), "eC1hY2Nlc3MtdG9rZW46YWJj");
    }

    #[test]
    fn counts_people_and_distinct_solved_problems() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "project.toml", "name = \"Coach\"\n");
        let practice = |user: &str, lines: &str| {
            write(
                dir.path(),
                &format!("data/users/{user}/records/practice.jsonl"),
                lines,
            )
        };
        practice(
            "tg1",
            "{\"slug\":\"a\",\"status\":\"assigned\"}\n{\"slug\":\"a\",\"status\":\"solved\"}\n{\"slug\":\"a\",\"status\":\"solved\"}\n{\"slug\":\"b\",\"status\":\"solved\"}\n",
        );
        practice("tg2", "{\"slug\":\"a\",\"status\":\"gave_up\"}\n");
        fs::create_dir_all(dir.path().join("data/users/tg3")).unwrap();
        let project = Project::load(dir.path()).unwrap();
        assert_eq!(
            collect(&project),
            UsageStats {
                users: 3,
                problems_solved: 2
            }
        );
    }

    #[test]
    fn badges_are_shields_endpoints_with_counts_only() {
        let dir = tempfile::tempdir().unwrap();
        write_badges(
            dir.path(),
            UsageStats {
                users: 4,
                problems_solved: 9,
            },
        )
        .unwrap();
        let users: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(dir.path().join("usage/coach-users.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(users["schemaVersion"], 1);
        assert_eq!(users["message"], "4");
        let stats = fs::read_to_string(dir.path().join("usage/stats.json")).unwrap();
        assert!(stats.contains("\"problems_solved\": 9"));
    }

    #[test]
    fn publishing_commits_and_pushes_only_when_numbers_change() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // A bare "GitHub" with an empty usage branch.
        let remote = root.join("remote.git");
        let seed = root.join("seed");
        let run = |cwd: &Path, args: &[&str]| {
            let ok = Command::new("git")
                .current_dir(cwd)
                .args(args)
                .output()
                .unwrap();
            assert!(
                ok.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&ok.stderr)
            );
        };
        fs::create_dir_all(&seed).unwrap();
        run(
            root,
            &["init", "--quiet", "--bare", remote.to_str().unwrap()],
        );
        run(&seed, &["init", "--quiet", "-b", BRANCH]);
        run(&seed, &["config", "user.email", "t@example.com"]);
        run(&seed, &["config", "user.name", "t"]);
        write(&seed, "usage/stats.json", "{}\n");
        run(&seed, &["add", "."]);
        run(&seed, &["commit", "--quiet", "-m", "start"]);
        run(
            &seed,
            &["push", "--quiet", remote.to_str().unwrap(), BRANCH],
        );

        write(root, "coach/project.toml", "name = \"Coach\"\n");
        fs::create_dir_all(root.join("coach/data/users/tg1")).unwrap();
        let project = Project::load(root.join("coach")).unwrap();
        let clone = root.join("coach/personal-usage");
        // The clone needs an identity to commit (a real PC has the global one).
        let first = {
            Command::new("git")
                .args(["clone", "--quiet", "--single-branch", "--branch", BRANCH])
                .arg(&remote)
                .arg(&clone)
                .output()
                .unwrap();
            run(&clone, &["config", "user.email", "t@example.com"]);
            run(&clone, &["config", "user.name", "t"]);
            publish(&project, remote.to_str().unwrap(), &clone).unwrap()
        };
        assert_eq!(
            first,
            (
                UsageStats {
                    users: 1,
                    problems_solved: 0
                },
                true
            )
        );
        let second = publish(&project, remote.to_str().unwrap(), &clone).unwrap();
        assert!(!second.1, "nothing new to push");

        let log = Command::new("git")
            .args([
                "--git-dir",
                remote.to_str().unwrap(),
                "log",
                "--format=%s",
                BRANCH,
            ])
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&log.stdout);
        assert!(
            log.starts_with("usage: 1 users, 0 problems solved"),
            "{log}"
        );
    }

    #[test]
    fn the_first_publish_creates_the_usage_branch() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let run = |cwd: &Path, args: &[&str]| {
            let ok = Command::new("git")
                .current_dir(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .output()
                .unwrap();
            assert!(
                ok.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&ok.stderr)
            );
        };
        // A "GitHub" with only the code branch.
        let remote = root.join("remote.git");
        let code = root.join("code");
        fs::create_dir_all(&code).unwrap();
        run(
            root,
            &["init", "--quiet", "--bare", remote.to_str().unwrap()],
        );
        run(&code, &["init", "--quiet", "-b", "master"]);
        write(&code, "README.md", "# code\n");
        run(&code, &["add", "."]);
        run(&code, &["commit", "--quiet", "-m", "code"]);
        run(
            &code,
            &["push", "--quiet", remote.to_str().unwrap(), "master"],
        );

        write(root, "coach/project.toml", "name = \"Coach\"\n");
        fs::create_dir_all(root.join("coach/data/users/tg1")).unwrap();
        fs::create_dir_all(root.join("coach/data/users/tg2")).unwrap();
        let project = Project::load(root.join("coach")).unwrap();
        let clone = root.join("coach/data/usage-repo");
        // A real PC has a global git identity; give the clone one up front
        // by cloning it ourselves the way publish would, then configuring.
        let (stats, pushed) = {
            // publish clones; set the identity through the global-free route:
            // GIT_CONFIG_* env vars are read by every git child process.
            // (Tests run in parallel, so use the clone-local route instead.)
            let output = Command::new("git")
                .args(["clone", "--quiet", "--single-branch", "--branch", BRANCH])
                .arg(&remote)
                .arg(&clone)
                .output()
                .unwrap();
            assert!(!output.status.success(), "no usage branch yet");
            let _ = fs::remove_dir_all(&clone);
            // First publish attempt creates the clone and the orphan branch,
            // then may fail to commit only for lack of an identity here.
            let first = publish(&project, remote.to_str().unwrap(), &clone);
            match first {
                Ok(result) => result,
                Err(_) => {
                    run(&clone, &["config", "user.email", "t@example.com"]);
                    run(&clone, &["config", "user.name", "t"]);
                    publish(&project, remote.to_str().unwrap(), &clone).unwrap()
                }
            }
        };
        assert!(pushed);
        assert_eq!(stats.users, 2);

        let show = |args: &[&str]| {
            let out = Command::new("git")
                .arg("--git-dir")
                .arg(&remote)
                .args(args)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        let files = show(&["ls-tree", "-r", "--name-only", BRANCH]);
        assert!(files.contains("usage/coach-users.json"), "{files}");
        assert!(
            !files.contains("README.md"),
            "the usage branch holds only the numbers: {files}"
        );
        assert!(
            show(&["log", "--format=%s", "master"]).starts_with("code"),
            "code branch untouched"
        );
    }
}
