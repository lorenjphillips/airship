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
    let limit = text.floor_char_boundary(end.min(bytes.saturating_sub(marker.len())));
    let cut = if text[limit..].starts_with(char::is_whitespace) {
        limit
    } else {
        text[..limit]
            .rfind(char::is_whitespace)
            .filter(|space| limit - space <= 1024)
            .unwrap_or(limit)
    };
    format!("{}{marker}", text[..cut].trim_end())
}

fn prose(text: &str) -> String {
    let mut lines = Vec::new();
    let mut depth = 0;
    let mut quote = None;
    let mut escaped = false;
    for line in text.lines() {
        let mut omit = depth > 0;
        for (i, ch) in line.char_indices() {
            if depth == 0 {
                if !matches!(ch, '{' | '[') {
                    continue;
                }
                let rest = line[i + 1..].trim_start();
                if !rest.is_empty() && !rest.starts_with(['"', '\'', '{', '[']) {
                    continue;
                }
                omit = true;
                depth = 1;
            } else if escaped {
                escaped = false;
            } else if let Some(delimiter) = quote {
                if ch == '\\' {
                    escaped = true;
                } else if ch == delimiter {
                    quote = None;
                }
            } else {
                match ch {
                    '"' | '\'' => quote = Some(ch),
                    '{' | '[' => depth += 1,
                    '}' | ']' => depth -= 1,
                    _ => {}
                }
            }
        }
        escaped = false;
        if !omit {
            lines.push(line);
        } else if depth == 0 {
            lines.push("[Structured data omitted]");
        }
    }
    if depth > 0 {
        lines.push("[Structured data omitted]");
    }
    lines.join("\n")
}

fn command_note(notes: &mut Vec<String>, command: &Value) {
    if let Some(command) = command
        .as_str()
        .and_then(|s| s.split(['\r', '\n']).next())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(['{', '}']) && !s.starts_with('['))
    {
        notes.push(format!("- Not run here: {}", bounded(command, 200, 1, "…")));
    }
}

pub(super) fn append_denials(notes: &mut Vec<String>, denied: &[Value]) {
    let before = notes.len();
    for value in denied {
        let parsed = value
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let value = parsed.as_ref().unwrap_or(value);
        if let Some(denials) = value.as_array() {
            for entry in denials {
                if entry["exit_code"].is_null()
                    && (entry["status"].is_null() || entry["status"] == "denied")
                {
                    command_note(notes, &entry["tool_input"]["command"]);
                }
            }
        } else if value["status"] == "denied" && value["exit_code"].is_null() {
            command_note(notes, &value["command"]);
        }
    }
    if notes.len() > before {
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
    let summary = message
        .strip_prefix("SUMMARY:")
        .or_else(|| message.split_once("\nSUMMARY:").map(|(_, s)| s))
        .unwrap_or(message)
        .trim();
    let summary = bounded(&prose(summary), 8192, 300, "\n[Summary truncated]");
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
        let event = json!({"status":"denied", "command":"make test"});
        let tools = json!([{"tool_input":{"command":"make lint","input":"private"}},
            {"tool_input":{"command":"cargo check"}},
            {"tool_input":{"command":"private"},"status":"completed"}]);
        let denied = json!([event.to_string(), tools.to_string(),
            {"status":"denied","command":"git status\nprivate output"},
            {"status":"completed","exit_code":0,"command":"private"},
            {"status":"denied","exit_code":0,"command":"private"},
            {"item":{"status":"completed","command":"private"}},
            "private output", "{'item': {'aggregated_output': 'private'}}",
            {"status":"denied","command":"λ".repeat(1000)},
            {"status":"denied","command":format!("{} /srv/sample/reports/a.md", "x".repeat(185))}]);
        let (_, _, notes) = super::super::notes("", "", &denied);
        let commands = notes
            .lines()
            .filter_map(|line| line.strip_prefix("- Not run here: "))
            .collect::<Vec<_>>();
        assert_eq!(
            &commands[..4],
            &["make test", "make lint", "cargo check", "git status"]
        );
        assert_eq!(commands.len(), 6);
        assert_eq!(commands[5], format!("{}…", "x".repeat(185)));
        assert!(commands[4].ends_with('…') && commands[4].len() <= 200);
        assert_eq!(notes.matches("tests.allow").count(), 1);
        assert!(!notes.contains("private"));
    }

    #[test]
    fn multiline_events_keep_surrounding_summary_prose() {
        let message = r#"{"output":"SUMMARY: private"}
example {
SUMMARY: Fixed
{"item":{"aggregated_output":"escaped \" } and \\",
"private":"output"}}
After JSON
{'item': {'aggregated_output': 'brace } and \'
private text
more private text'}}
After native output"#;
        let body = render(message, "7", "", "lane", "marker");
        assert!(body.starts_with("Fixed\n[Structured data omitted]\nAfter JSON\n[Structured data omitted]\nAfter native output"));
        assert!(!body.contains("private"));
    }

    #[test]
    fn event_text_in_summary_or_blocked_notes_is_omitted() {
        let message = "SUMMARY: Fixed\n{\"type\":\"item.completed\",\"output\":\"private\"}";
        let notes = "- BLOCKED: {'output': 'private'} — recommend: skip";
        let body = render(message, "7", notes, "lane", "marker");
        assert!(body.starts_with("Fixed"));
        assert!(!body.contains("private"));
        assert!(!body.contains("item.completed"));
    }

    #[test]
    fn oversized_sections_preserve_recovery_and_issue_link() {
        for input in ["界".repeat(70000), "x\n".repeat(70000)] {
            let marker = "<!-- airship-pr-attempt:1-2 -->";
            let mut body = render(&input, "7", &input, "airship lane sample", marker);
            append_warnings(&mut body, &[json!(input)]);
            assert!(body.len() <= BODY_LIMIT);
            assert!(body.lines().count() <= 1000);
            for part in [
                "[Summary truncated]",
                "Closes #7",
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
