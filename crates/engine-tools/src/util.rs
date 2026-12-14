//! Helpers shared by several tools.

use std::{fs::Metadata, io, path::PathBuf, process::Command};

use serde::{Deserialize, Deserializer, de::Error as _};
use serde_json::Value;

pub use engine_core::text::{collapse_whitespace, truncate_chars};

/// Turn what the model wrote into a path: strips quotes and expands `~`.
pub fn resolve_path(input: &str) -> PathBuf {
    let trimmed = input.trim().trim_matches('"').trim_matches('\'');
    if trimmed == "~" {
        return dirs::home_dir().unwrap_or_default();
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(trimmed)
}

/// `1536` → `"1.5 KB"`.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

/// Last-modified time as `2026-11-23 14:05`.
pub fn modified_label(metadata: &Metadata) -> Option<String> {
    let modified = metadata.modified().ok()?;
    let local: chrono::DateTime<chrono::Local> = modified.into();
    Some(local.format("%Y-%m-%d %H:%M").to_string())
}

/// Open a file, folder, URL or app with whatever Windows would use if you
/// double-clicked it.
pub fn open_with_default_app(target: &str) -> io::Result<()> {
    platform_open_command(target).spawn().map(|_| ())
}

#[cfg(windows)]
fn platform_open_command(target: &str) -> Command {
    use std::os::windows::process::CommandExt;
    // Stops a black console window from flashing up.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new("cmd");
    // `start "" <target>`: the empty "" is the window title, which `start`
    // expects first when the target is quoted.
    command
        .args(["/C", "start", "", target])
        .creation_flags(CREATE_NO_WINDOW);
    command
}

#[cfg(target_os = "macos")]
fn platform_open_command(target: &str) -> Command {
    let mut command = Command::new("open");
    command.arg(target);
    command
}

#[cfg(all(unix, not(target_os = "macos")))]
fn platform_open_command(target: &str) -> Command {
    let mut command = Command::new("xdg-open");
    command.arg(target);
    command
}

/// Models sometimes send numbers as strings (`"20"` instead of `20`).
/// Use with `#[serde(default, deserialize_with = "lenient_f64")]`.
pub fn lenient_f64<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    match Option::<Value>::deserialize(deserializer)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => Ok(number.as_f64()),
        Some(Value::String(text)) if text.trim().is_empty() => Ok(None),
        Some(Value::String(text)) => text
            .trim()
            .parse()
            .map(Some)
            .map_err(|_| D::Error::custom(format!("expected a number, got \"{text}\""))),
        Some(other) => Err(D::Error::custom(format!("expected a number, got {other}"))),
    }
}

/// Like [`lenient_f64`] but for whole numbers (ids, counts).
pub fn lenient_u64<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    match lenient_f64(deserializer)? {
        None => Ok(None),
        Some(value) if value >= 0.0 && value.fract() == 0.0 => Ok(Some(value as u64)),
        Some(value) => Err(D::Error::custom(format!(
            "expected a whole number, got {value}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sizes_are_human_readable() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn paths_lose_quotes() {
        assert_eq!(
            resolve_path("\"C:\\a b\\c.txt\""),
            PathBuf::from("C:\\a b\\c.txt")
        );
    }

    #[derive(Deserialize)]
    struct Numbers {
        #[serde(default, deserialize_with = "lenient_f64")]
        minutes: Option<f64>,
        #[serde(default, deserialize_with = "lenient_u64")]
        id: Option<u64>,
    }

    #[test]
    fn numbers_may_arrive_as_strings() {
        let parsed: Numbers = serde_json::from_value(json!({"minutes": "20", "id": "3"})).unwrap();
        assert_eq!(parsed.minutes, Some(20.0));
        assert_eq!(parsed.id, Some(3));

        let parsed: Numbers = serde_json::from_value(json!({})).unwrap();
        assert_eq!(parsed.minutes, None);
        assert_eq!(parsed.id, None);

        assert!(serde_json::from_value::<Numbers>(json!({"id": 1.5})).is_err());
    }
}
