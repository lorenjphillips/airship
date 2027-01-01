use super::*;
use std::collections::BTreeSet;

pub const COMPLETION_BATCH: usize = 12;

pub fn completion_check(check: &Value) -> bool {
    check["id"] == "lane-done" && check["exec"]["builtin"] == "default.ticks"
}

pub fn completion_gap(framework: &Value) -> u64 {
    framework["ticks"]["completion_gap_seconds"]
        .as_u64()
        .unwrap_or(60)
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
    let verdict = result["data"]["verdict"]
        .as_str()
        .filter(|verdict| matches!(*verdict, "ready" | "changes-needed"));
    let mut summary = field(
        &result["summary"],
        512 - verdict.map_or(0, |v| v.len() + ", …".len()),
    );
    if let Some(verdict) = verdict {
        summary.push_str(&format!(", {verdict}"));
    }
    Some(json!({"status":status,"summary":summary,"blocked":blocked}))
}

pub fn completion_message(lanes: &[&Value]) -> (String, Vec<(String, String)>) {
    let mut completions = vec![];
    let mut seen = BTreeSet::new();
    let mut lines = vec![];
    for lane in lanes {
        let token = (string(&lane["unit_id"]), string(&lane["launch_id"]));
        let result = &lane["result"];
        if truth(result) && !token.0.is_empty() && !token.1.is_empty() && seen.insert(token.clone())
        {
            let task = field(&lane["task"], 256);
            let name = string(&lane["name"]);
            let mut line = format!(
                "{} {}: {}",
                if task.is_empty() { &name } else { &task },
                text(result, "status", "done"),
                text(result, "summary", "")
            );
            if !task.is_empty() {
                line.push_str(&format!(" [{name}]"));
            }
            let blocked = rows(&result["blocked"])
                .iter()
                .map(|b| {
                    format!(
                        "{} — recommend {}",
                        string(&b["question"]),
                        string(&b["recommend"])
                    )
                })
                .collect::<Vec<_>>();
            if !blocked.is_empty() {
                line.push_str(&format!("; {}", blocked.join("; ")));
            }
            lines.push(line);
            completions.push(token);
            if completions.len() == COMPLETION_BATCH {
                break;
            }
        }
    }
    (lines.join("\n"), completions)
}
