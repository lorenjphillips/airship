use super::{Value, digits};

const BODY_LIMIT: usize = 16 * 1024;
const WARNING_LIMIT: usize = 1024;

fn bounded(text: &str, bytes: usize, lines: usize, marker: &str) -> String {
    let end = text
        .match_indices('\n')
        .nth(lines - 1)
        .map_or(text.len(), |(i, _)| i);
    if end == text.len() && end <= bytes {
        return text.to_owned();
    }
    let cut = text.floor_char_boundary(end.min(bytes.saturating_sub(marker.len())));
    format!("{}{marker}", text[..cut].trim_end())
}

fn structured(text: &str) -> bool {
    text.contains(['{', '}']) || text.trim_start().starts_with('[')
}

fn prose(text: &str) -> String {
    let mut lines = Vec::new();
    for line in text.lines() {
        if let Some((_, rest)) = line.split_once('{')
            && (rest.trim_start().starts_with(['"', '\'']) || rest.trim().is_empty())
        {
            lines.push("[Structured data omitted]");
            if !rest.contains('}') {
                break;
            }
        } else {
            lines.push(line);
        }
    }
    lines.join("\n")
}

fn denial(notes: &mut Vec<String>, value: &Value) {
    if let Some(entries) = value.as_array().filter(|entries| !entries.is_empty()) {
        for entry in entries {
            denial(notes, entry);
        }
        return;
    }
    let command = [
        "/command",
        "/item/command",
        "/tool_input/command",
        "/input/command",
    ]
    .iter()
    .find_map(|path| value.pointer(path).and_then(Value::as_str))
    .or_else(|| value.as_str())
    .and_then(|s| s.split(['\r', '\n']).next())
    .map(str::trim)
    .filter(|s| !s.is_empty() && !structured(s) && !s.contains("\"type\":"))
    .unwrap_or("permission denied");
    notes.push(format!("- Not run here: {}", bounded(command, 200, 1, "…")));
}

pub(super) fn append_denials(notes: &mut Vec<String>, denied: &[Value]) {
    for value in denied {
        if let Some(raw) = value.as_str()
            && structured(raw)
            && let Ok(parsed @ (Value::Array(_) | Value::Object(_))) = serde_json::from_str(raw)
        {
            denial(notes, &parsed);
        } else {
            denial(notes, value);
        }
    }
    if !denied.is_empty() {
        notes.push(
            "Allow with airship framework settings tests.allow or change the host permission mode."
                .into(),
        );
    }
}

pub(super) fn render(
    message: &str,
    reference: &str,
    notes: &str,
    footer: &str,
    marker: &str,
) -> String {
    let message = prose(message);
    let summary = message
        .split_once("SUMMARY:")
        .map_or(message.as_str(), |(_, s)| s)
        .trim();
    let summary = bounded(summary, 8192, 300, "\n[Summary truncated]");
    let closes = if digits(reference) && reference.len() <= 20 {
        format!("\n\nCloses #{reference}")
    } else {
        String::new()
    };
    let footer = bounded(footer, 512, 1, "…");
    let header = format!("{summary}{closes}\n\n## Notes\n");
    let tail = format!("\n\n{footer}\n\n{marker}");
    let budget = BODY_LIMIT - WARNING_LIMIT - header.len() - tail.len();
    let notes = prose(notes);
    let notes = bounded(
        if notes.is_empty() { "None." } else { &notes },
        budget,
        500,
        "\n[Notes truncated]",
    );
    format!("{header}{notes}{tail}")
}

pub(super) fn append_warnings(body: &mut String, warnings: &[Value]) {
    if warnings.is_empty() {
        return;
    }
    let warnings = warnings
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    let section = format!("\n\n## Label warning\n{warnings}");
    body.push_str(&bounded(
        &section,
        WARNING_LIMIT,
        50,
        "\n[Warnings truncated]",
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_commands_reach_notes() {
        let event = json!({"type":"item.completed", "item":{
            "command":"make test", "aggregated_output":"private file contents".repeat(10000)
        }});
        let tools = json!([{"tool_input":{"command":"make lint","input":"private"}},
            {"tool_input":{"command":"cargo check"}}]);
        let denied = json!([event.to_string(), tools.to_string(),
            {"command":"git status\nprivate output","log":"private"},
            "cargo fmt\nprivate output",
            "{'type': 'item.completed', 'item': {'aggregated_output': 'private'}}",
            {"unknown":"private"}, "{\"type\":\"private", "λ".repeat(1000)]);
        let (_, _, notes) = super::super::notes("", "", &denied);
        let commands = notes
            .lines()
            .filter_map(|line| line.strip_prefix("- Not run here: "))
            .collect::<Vec<_>>();
        assert_eq!(
            &commands[..5],
            &[
                "make test",
                "make lint",
                "cargo check",
                "git status",
                "cargo fmt"
            ]
        );
        assert_eq!(&commands[5..8], &["permission denied"; 3]);
        assert_eq!(commands.len(), 9);
        assert!(commands[8].ends_with('…') && commands[8].len() <= 200);
        assert_eq!(notes.matches("tests.allow").count(), 1);
        assert!(!notes.contains("private"));
        assert!(!notes.contains("item.completed"));
    }

    #[test]
    fn event_text_in_summary_or_blocked_notes_is_omitted() {
        let message = "SUMMARY: Fixed\n{\"type\":\"item.completed\",\"output\":\"private\"}";
        let notes = "- BLOCKED: {'output': 'private'} — recommend: skip";
        let body = render(message, "147", notes, "lane", "marker");
        assert!(body.starts_with("Fixed"));
        assert!(!body.contains("private"));
        assert!(!body.contains("item.completed"));
    }

    #[test]
    fn oversized_sections_preserve_recovery_and_issue_link() {
        for input in ["界".repeat(70000), "x\n".repeat(70000)] {
            let marker = "<!-- airship-pr-attempt:1-2 -->";
            let mut body = render(&input, "147", &input, "airship lane sample", marker);
            append_warnings(&mut body, &[json!(input)]);
            assert!(body.len() <= BODY_LIMIT);
            assert!(body.lines().count() <= 1000);
            for part in [
                "[Summary truncated]",
                "Closes #147",
                "[Notes truncated]",
                "airship lane sample",
                marker,
                "[Warnings truncated]",
            ] {
                assert!(body.contains(part), "{part}");
            }
        }
    }

    #[test]
    fn ordinary_body_keeps_summary_and_empty_notes() {
        assert_eq!(
            render("preamble\nSUMMARY: Fixed", "task", "", "lane", "marker"),
            "Fixed\n\n## Notes\nNone.\n\nlane\n\nmarker"
        );
    }
}
