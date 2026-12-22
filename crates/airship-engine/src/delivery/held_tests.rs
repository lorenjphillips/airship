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
    assert!(held(&[typed, waiting], &data));
    Ok(())
}
