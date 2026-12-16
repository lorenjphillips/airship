use super::*;

pub const COMPLETION_BATCH: usize = 12;

pub fn completion_check(check: &Value) -> bool {
    check["id"] == "lane-done" && check["exec"]["builtin"] == "default.ticks"
}

fn field(value: &Value, limit: usize) -> String {
    let text = value.as_str().unwrap_or_default();
    let mut part: String = text[..text.floor_char_boundary(limit.min(text.len()))]
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if part.len() < text.len() {
        part.push('…');
    }
    if part.replace('ſ', "s").split('[').skip(1).any(|tail| {
        tail.trim_start()
            .get(..6)
            .is_some_and(|s| s.eq_ignore_ascii_case("answer"))
    }) {
        return "(see lane result)".into();
    }
    part
}

pub fn completion_result(result: &Value) -> Option<Value> {
    let status = result["status"].as_str()?;
    if !matches!(status, "ok" | "done" | "blocked" | "failed") {
        return None;
    }
    let blocked = rows(&result["blocked"]).iter().take(2).map(|b|
        json!({"question":field(&b["question"],160),"recommend":field(&b["recommend"],160)})
    ).collect::<Vec<_>>();
    Some(json!({"status":status,"summary":field(&result["summary"],512),"blocked":blocked}))
}
