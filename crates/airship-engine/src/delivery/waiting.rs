use serde_json::{Value, json};

pub const STALLED: u64 = 60;
pub const STALLED_CODE: &str = "delivery_stalled";
pub(super) const INPUT_HINT: &str = "Run `airship peek <unit>` to check the runtime prompt.";
const UNSUBMITTED: &str = "Submit or clear the text in the input box.";

pub(super) fn note_input(value: &mut Value, data: &Value, follows: bool) {
    let draft = data["observation"]["draft"].as_str().unwrap_or_default();
    let draft = !draft.trim().is_empty();
    value["queue"]["waiting"] = json!({"compacting":data["state"] == "compacting","draft":draft,"unsubmitted":draft && follows});
}

pub(super) fn unconfirmed(value: &Value) -> Option<&Value> {
    let rows = value["queue"]["messages"].as_array()?;
    let since = rows.iter().rposition(|row| row["status"] == "delivered");
    let mut rows = rows[since.map_or(0, |last| last + 1)..].iter().rev();
    rows.find(|row| row["status"] == "delivery_unknown" && current(value, row))
}

fn current(value: &Value, row: &Value) -> bool {
    let (owner, revision) = (
        &row["conversation_revision"],
        &value["conversation_revision"],
    );
    owner.is_null() || revision.is_null() || owner == revision
}

fn reason(value: &Value, head: &Value, now: u64) -> (&'static str, String) {
    let activity = value["activity"].as_str().unwrap_or_default();
    let (error, input) = (&head["error"], &value["queue"]["waiting"]);
    let blocked = &value["blocked"];
    let known = error.is_null() || error["kind"] == "not_ready" || error["code"] == STALLED_CODE;
    let ran = matches!(activity, "working" | "running" | "idle" | "asked");
    let since = value["since"].as_u64().max(head["created"].as_u64());
    let (code, text) = match (activity, blocked["kind"].as_str()) {
        ("stopped" | "done" | "failed" | "shell", _) => ("not_running", "The session has stopped."),
        ("moving", _) => ("unit_moving", "The session is moving."),
        ("refreshing", _) => ("refreshing", "The context is being refreshed."),
        _ if !known => {
            let text = error["message"].as_str().unwrap_or("Check this message.");
            ("message_error", text)
        }
        (_, Some("input_held")) => {
            let text = blocked["text"].as_str().unwrap_or_default();
            ("draft_in_input", text)
        }
        (_, Some("limit")) => ("limit", "Waiting for the usage limit to reset."),
        (_, Some(_)) => ("dialog_open", "A dialog in Terminal needs an answer."),
        ("starting", _) => ("starting", "The session is still starting."),
        ("working" | "running", _) if input["compacting"] == true => {
            ("compacting", "The conversation is being compacted.")
        }
        _ if ran && input["draft"] == true => ("draft_in_input", UNSUBMITTED),
        ("working" | "running", _) => ("busy", "The agent is working on a turn."),
        _ if ran && now < since.unwrap_or(0).saturating_add(STALLED) => {
            ("ready", "Ready. Airship is delivering this now.")
        }
        _ if ran => {
            let text = error["message"]
                .as_str()
                .filter(|_| error["code"] == STALLED_CODE);
            (
                "stalled",
                text.unwrap_or("Delivery stalled after a minute idle."),
            )
        }
        _ => {
            let details = [&value["observation_diagnostic"], &value["reason"]];
            let mut details = details.into_iter().filter_map(Value::as_str);
            if let Some(detail) = details.find(|detail| !detail.is_empty()) {
                return ("not_ready", format!("The session is not ready: {detail}."));
            }
            ("not_ready", "The session is not ready.")
        }
    };
    (code, text.into())
}

pub fn mark_waiting(value: &mut Value, now: u64) {
    let rows = value["queue"]["messages"].as_array();
    let current = |row: &&Value| current(value, row);
    let status = |status: &'static str| {
        let rows = rows.into_iter().flatten();
        rows.filter(move |row| row["status"] == status)
    };
    let head = status("pending").find(current);
    let (code, text) = if status("delivering").any(|row| current(&row)) {
        let text = "The agent has a message and reads it at its next step. Later messages follow.";
        ("delivering", text.into())
    } else if let Some(head) = head.or_else(|| status("pending").next()) {
        reason(value, head, now)
    } else if value["blocked"]["kind"] == "input_held" {
        let text = value["blocked"]["text"].as_str().unwrap_or_default();
        ("draft_in_input", text.into())
    } else if value["queue"]["waiting"]["unsubmitted"] == true
        && value["blocked"].is_null()
        && matches!(value["activity"].as_str(), Some("idle" | "asked"))
    {
        ("draft_in_input", UNSUBMITTED.into())
    } else {
        if let Some(queue) = value["queue"].as_object_mut() {
            queue.remove("waiting");
        }
        return;
    };
    let fault = code == "stalled";
    if fault {
        value["reason"] = json!(text);
        value["wait_reason"] = json!(text);
    }
    value["queue"]["waiting"] = json!({"code":code,"text":text,"fault":fault});
}
