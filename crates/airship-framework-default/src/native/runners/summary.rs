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
    let cut = line.chars().take(119).collect::<String>();
    format!("{}…", cut.trim_end())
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
