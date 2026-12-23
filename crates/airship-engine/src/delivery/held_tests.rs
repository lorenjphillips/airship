use super::*;
use crate::observations::{Fence, Projection};

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

fn row(id: &str, status: &str, delivered: Option<u64>, draft: bool) -> Value {
    json!({"id":id,"text":"synthetic prompt","attachments":[],"status":status,"created":1,
        "delivered_at":delivered,"operation":"fixture","draft":draft})
}

fn held(rows: &[Value], data: &Value) -> bool {
    let mut value = json!({"activity":"idle","blocked":null,
        "queue":{"unit":"fixture","revision":1,"messages":rows}});
    let projection = Projection {
        fence: Fence {
            unit: "fixture".into(),
            launch: "fixture".into(),
            session: None,
            unit_revision: 1,
            revision: 1,
        },
        runtime: "claude".into(),
        data: data.clone(),
    };
    mark_held(&mut value, &projection);
    value["blocked"]["kind"] == "input_held"
}

#[test]
fn a_hold_needs_a_screen_read_after_the_last_submitted_message() -> TestResult {
    let waiting = row("waiting", "pending", None, false);
    let sent = row("sent", "delivered", Some(100), false);
    let submitted: Message = serde_json::from_value(sent.clone())?;
    let rows = [sent, waiting.clone()];
    let mut data = json!({"observation":{"draft":"synthetic prompt"}});
    assert!(!held(&rows, &data));
    record_screen(&mut data, Some(&submitted), true, 105);
    assert!(!held(&rows, &data));
    let mut other = data.clone();
    record_screen(&mut other, Some(&submitted), false, 105);
    assert!(held(&rows, &other));
    record_screen(&mut data, Some(&submitted), true, 110);
    assert!(held(&rows, &data));

    let data = json!({"observation":{"draft":"typed by a person"}});
    assert!(held(std::slice::from_ref(&waiting), &data));
    let typed = row("typed", "delivered", Some(100), true);
    assert!(held(&[typed.clone(), waiting], &data));

    let unknown = row("unknown", "delivery_unknown", None, false);
    assert!(held(std::slice::from_ref(&unknown), &data));
    assert!(!held(&[unknown, typed.clone()], &data));
    assert!(!held(&[typed], &data));
    Ok(())
}

#[test]
fn every_undelivered_queue_says_why_and_an_idle_one_becomes_a_fault() {
    let why = |activity: &str, blocked: &str, data: &Value, status: &str, now: u64| {
        let blocked = (!blocked.is_empty()).then(|| json!({"kind":blocked}));
        let row = row("fixture", status, None, false);
        let mut value = json!({"activity":activity,"reason":"","since":100,"blocked":blocked,
            "queue":{"unit":"fixture","revision":1,"messages":[row]}});
        waiting::note_input(&mut value, data, true);
        mark_waiting(&mut value, now);
        let waiting = &value["queue"]["waiting"];
        assert_eq!(waiting["fault"] == true, value["wait_reason"].is_string());
        waiting["code"].as_str().unwrap_or_default().to_owned()
    };
    let none = json!({});
    let draft = json!({"observation":{"draft":"typed by a person"}});
    let compacting = json!({"state":"compacting"});
    for (activity, blocked, data, status, now, expected) in [
        ("working", "", &none, "pending", 9000, "busy"),
        ("working", "", &draft, "pending", 9000, "draft_in_input"),
        ("working", "", &compacting, "pending", 9000, "compacting"),
        ("needs_you", "trust", &draft, "pending", 9000, "dialog_open"),
        ("starting", "", &none, "pending", 9000, "starting"),
        ("unknown", "", &none, "pending", 9000, "not_ready"),
        ("stopped", "", &none, "pending", 9000, "not_running"),
        ("idle", "", &none, "pending", 159, "ready"),
        ("idle", "", &none, "pending", 160, "stalled"),
        ("working", "", &none, "delivering", 9000, "delivering"),
        ("idle", "", &none, "delivered", 9000, ""),
        ("idle", "", &draft, "delivered", 9000, "draft_in_input"),
        (
            "idle",
            "",
            &draft,
            "delivery_unknown",
            9000,
            "draft_in_input",
        ),
        ("working", "", &draft, "delivered", 9000, ""),
    ] {
        assert_eq!(why(activity, blocked, data, status, now), expected);
    }
}
