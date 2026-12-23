use super::Value;

pub(super) fn headline(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if line.chars().count() <= 120 {
        return line.to_owned();
    }
    let limit = line.char_indices().nth(119).map_or(line.len(), |(i, _)| i);
    format!("{}…", complete_prefix(line, limit))
}

pub(super) fn complete_prefix(text: &str, limit: usize) -> &str {
    let mut prefix = &text[..limit];
    let line = prefix.rsplit('\n').next().unwrap_or("");
    for quote in ['"', '\'', '`', '<'] {
        let close = if quote == '<' { '>' } else { quote };
        if let Some((_, tail)) = line.rsplit_once(quote)
            && (tail.starts_with(['/', '~', '%']) || tail.starts_with("file:"))
            && text[limit..]
                .lines()
                .next()
                .is_some_and(|rest| rest.contains(close))
        {
            prefix = &prefix[..prefix.len() - tail.len() - 1];
            break;
        }
    }
    if !text[limit..].starts_with(char::is_whitespace) {
        let start = prefix.rfind(char::is_whitespace).unwrap_or(0);
        if prefix[start..].contains(['/', '%', '~']) {
            prefix = &prefix[..start];
        }
    }
    prefix.trim_end()
}

pub(super) fn runtime_error(exit: i64, output: &str) -> String {
    let start = output.find('{').unwrap_or(0);
    let detail = serde_json::from_str::<Value>(&output[start..])
        .ok()
        .and_then(|value| {
            [&value["error"]["message"], &value["message"]]
                .into_iter()
                .find_map(|message| message.as_str().map(str::to_owned))
        })
        .unwrap_or_else(|| output.to_owned());
    let line = detail
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("the runtime reported no message")
        .chars()
        .filter(|c| !c.is_control())
        .take(500)
        .collect::<String>();
    format!("Agent runtime failed (exit {exit}): {line}")
}
