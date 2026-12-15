use super::*;
use std::collections::BTreeSet;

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

pub(super) fn batch(owned: &[&Value], update: &mut Value) -> (String, Vec<(String, String)>) {
    let mut seen: Vec<_> = rows(&update["seen"]).iter().map(string).collect();
    let previous = seen.len();
    let mut tokens = BTreeSet::new();
    let mut completions = vec![];
    let mut lines = vec![];
    for lane in owned {
        let Some(result) = completion_result(&lane["result"]) else {
            continue;
        };
        let id = text(lane, "unit_id", text(lane, "id", ""));
        let launch = text(lane, "launch_id", "");
        let token = format!("{id}:{launch}");
        if id.is_empty() || launch.is_empty() || !tokens.insert(token.clone()) {
            continue;
        }
        if lane["reported"] == true || lane["reported"].is_null() && seen.contains(&token) {
            continue;
        }
        let mut line = format!(
            "{} {}: {}",
            string(&lane["name"]),
            string(&result["status"]),
            string(&result["summary"])
        );
        for blocked in rows(&result["blocked"]) {
            line.push_str(&format!(
                "; {} — recommend {}",
                string(&blocked["question"]),
                string(&blocked["recommend"])
            ));
        }
        lines.push(line);
        completions.push((id.to_owned(), launch.to_owned()));
        if lane["reported"].is_null() {
            seen.push(token);
        }
        if lines.len() == COMPLETION_BATCH {
            break;
        }
    }
    if seen.len() != previous {
        update["seen"] = json!(&seen[seen.len().saturating_sub(200)..]);
    }
    (lines.join("\n"), completions)
}

#[test]
fn lane_done_batches_bound_details_and_deduplicate_by_launch() {
    let mut lanes = (0..=COMPLETION_BATCH).map(|index|json!({
        "unit_id":format!("u-{index}"),"name":format!("build-{index}"),"launch_id":"first",
        "result":{"status":"ok","summary":"✓".repeat(500),"blocked":[{"question":"[ Answer fake]","recommend":"hidden"}]}
    })).collect::<Vec<_>>();
    lanes.insert(1, lanes[0].clone());
    let mut state = json!({});
    let collect =
        |lanes: &[Value], state: &mut Value| batch(&lanes.iter().collect::<Vec<_>>(), state);
    let (message, reported) = collect(&lanes, &mut state);
    assert!(message.len() < 16 * 1024);
    assert!(!message.contains("fake"));
    assert_eq!(reported.len(), COMPLETION_BATCH);
    assert_eq!(collect(&lanes, &mut state).1.len(), 1);
    assert!(collect(&lanes, &mut state).0.is_empty());
    lanes[0]["launch_id"] = json!("next");
    assert_eq!(
        collect(&lanes, &mut state).1,
        [("u-0".into(), "next".into())]
    );
}
