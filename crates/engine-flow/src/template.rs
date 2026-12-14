//! Tiny templates for prompts, tool arguments and conditions.
//!
//! `{{input.question}}` is a workflow input; `{{steps.classify}}` is a whole
//! step output; `{{steps.classify.intent}}` reaches into a JSON output.
//! Arrays take numbers: `{{steps.find.items.0.title}}`.
//!
//! A step that was skipped has an empty output, so referring to it gives "".

use serde_json::Value;

/// Every `{{ ... }}` path in `text`, trimmed, in order.
pub fn placeholders(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else { break };
        found.push(after[..end].trim().to_string());
        rest = &after[end + 2..];
    }
    found
}

/// Find a dotted path in the context (`{"input": {...}, "steps": {...}}`).
pub fn lookup<'a>(context: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = context;
    for part in path.split('.') {
        current = match current {
            Value::Object(map) => map.get(part)?,
            Value::Array(items) => items.get(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
}

/// A value as text: strings as they are, `null` as "", anything else as JSON.
pub fn to_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Fill in every placeholder. A path that doesn't exist is an error, so a
/// typo shows up instead of silently sending an empty prompt.
pub fn render(text: &str, context: &Value) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            return Err(format!("a '{{{{' is never closed in: {text}"));
        };
        let path = after[..end].trim();
        let value = lookup(context, path).ok_or_else(|| format!("nothing called '{path}'"))?;
        out.push_str(&to_text(value));
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Like [`render`], but a value that is *only* one placeholder keeps its
/// JSON type, so `"{{steps.lead}}"` passes an object, not its text.
pub fn render_value(value: &Value, context: &Value) -> Result<Value, String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            let holders = placeholders(trimmed);
            if holders.len() == 1 && trimmed.starts_with("{{") && trimmed.ends_with("}}") {
                return lookup(context, &holders[0])
                    .cloned()
                    .ok_or_else(|| format!("nothing called '{}'", holders[0]));
            }
            render(text, context).map(Value::String)
        }
        Value::Array(items) => items
            .iter()
            .map(|item| render_value(item, context))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (key, item) in map {
                out.insert(key.clone(), render_value(item, context)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

/// Evaluate a step's `when`:
///
/// - `{{steps.classify.intent}} == admission` (case-insensitive)
/// - `{{steps.classify.intent}} != spam`
/// - `{{steps.check.urgent}}` alone: true unless empty, `false`, `no`, `0`
///   or `null`.
pub fn condition(expression: &str, context: &Value) -> Result<bool, String> {
    for (operator, equal) in [(" != ", false), (" == ", true)] {
        if let Some((left, right)) = expression.split_once(operator) {
            let left = render(left, context)?;
            let right = render(right, context)?;
            let same = clean(&left).eq_ignore_ascii_case(&clean(&right));
            return Ok(same == equal);
        }
    }
    let value = render(expression, context)?;
    let value = clean(&value).to_lowercase();
    Ok(!matches!(
        value.as_str(),
        "" | "false" | "no" | "0" | "null"
    ))
}

/// Trim spaces and surrounding quotes: `"admission"` and admission match.
fn clean(text: &str) -> String {
    text.trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn context() -> Value {
        json!({
            "input": { "question": "When does the batch start?" },
            "steps": {
                "classify": { "intent": "Admission", "urgent": false },
                "list": { "items": [ { "title": "first" } ] },
                "skipped": null
            }
        })
    }

    #[test]
    fn placeholders_are_found_and_trimmed() {
        assert_eq!(
            placeholders("a {{ input.x }} b {{steps.y.z}}"),
            vec!["input.x", "steps.y.z"]
        );
        assert!(placeholders("no braces").is_empty());
    }

    #[test]
    fn rendering_fills_text_and_json() {
        let ctx = context();
        assert_eq!(
            render("Q: {{input.question}} ({{steps.classify.intent}})", &ctx).unwrap(),
            "Q: When does the batch start? (Admission)"
        );
        assert_eq!(
            render("{{steps.list.items.0.title}}", &ctx).unwrap(),
            "first"
        );
        assert_eq!(render("[{{steps.skipped}}]", &ctx).unwrap(), "[]");
        assert!(
            render("{{steps.classify}}", &ctx)
                .unwrap()
                .contains("\"intent\"")
        );
    }

    #[test]
    fn typos_are_errors() {
        let err = render("{{steps.clasify.intent}}", &context()).unwrap_err();
        assert!(err.contains("clasify"));
        assert!(render("{{input.question", &context()).is_err());
    }

    #[test]
    fn a_lone_placeholder_keeps_its_type() {
        let ctx = context();
        let value = render_value(&json!({"lead": "{{steps.classify}}", "n": 3}), &ctx).unwrap();
        assert_eq!(value["lead"]["urgent"], json!(false));
        assert_eq!(value["n"], json!(3));
        let value = render_value(&json!("about {{steps.classify.intent}}"), &ctx).unwrap();
        assert_eq!(value, json!("about Admission"));
    }

    #[test]
    fn conditions_compare_and_test_truth() {
        let ctx = context();
        assert!(condition("{{steps.classify.intent}} == admission", &ctx).unwrap());
        assert!(condition("{{steps.classify.intent}} == \"Admission\"", &ctx).unwrap());
        assert!(!condition("{{steps.classify.intent}} != admission", &ctx).unwrap());
        assert!(!condition("{{steps.classify.urgent}}", &ctx).unwrap());
        assert!(!condition("{{steps.skipped}}", &ctx).unwrap());
        assert!(condition("{{input.question}}", &ctx).unwrap());
    }
}
