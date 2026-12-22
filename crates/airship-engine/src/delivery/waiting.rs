use serde_json::{Value, json};

pub const STALLED: u64 = 60;
pub const STALLED_CODE: &str = "delivery_stalled";

pub(super) fn note_input(value: &mut Value, data: &Value) {
    let draft = data["observation"]["draft"].as_str().unwrap_or_default();
    value["queue"]["waiting"] =
        json!({"compacting":data["state"] == "compacting","draft":!draft.trim().is_empty()});
}

fn reason(value: &Value, head: &Value, now: u64) -> (&'static str, String) {
    let activity = value["activity"].as_str().unwrap_or_default();
    let (error, input) = (&head["error"], &value["queue"]["waiting"]);
    let blocked = &value["blocked"];
    let known = error.is_null() || error["kind"] == "not_ready" || error["code"] == STALLED_CODE;
    let ran = matches!(activity, "working" | "running" | "idle" | "asked");
    let since = value["since"].as_u64().max(head["created"].as_u64());
    let (code, text) = match (activity, blocked["kind"].as_str()) {
        ("stopped" | "done" | "failed" | "shell", _) => {
            ("not_running", "The session is not running.")
        }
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
        (_, Some(_)) => {
            let text = "A dialog is open in Terminal and needs an answer.";
            ("dialog_open", text)
        }
        ("starting", _) => ("starting", "The session is still starting."),
        ("working" | "running", _) if input["compacting"] == true => {
            ("compacting", "The conversation is being compacted.")
        }
        _ if ran && input["draft"] == true => {
            let text = "There is text in the input box. Submit or clear it in Terminal.";
            ("draft_in_input", text)
        }
        ("working" | "running", _) => ("busy", "The agent is working on a turn."),
        _ if ran && now < since.unwrap_or(0).saturating_add(STALLED) => {
            ("ready", "Ready. Airship is delivering this now.")
        }
        _ => {
            let details = [&value["observation_diagnostic"], &value["reason"]];
            let mut details = details.into_iter().filter_map(Value::as_str);
            let detail = details.find(|detail| !detail.is_empty());
            let detail = detail.unwrap_or("no reason was recorded");
            let (code, text) = if ran {
                let text = "Fault: the session has been idle for over a minute without delivery";
                ("stalled", text)
            } else {
                ("not_ready", "The session is not ready")
            };
            return (code, format!("{text}: {detail}."));
        }
    };
    (code, text.into())
}

pub fn mark_waiting(value: &mut Value, now: u64) {
    let revision = &value["conversation_revision"];
    let rows = value["queue"]["messages"].as_array();
    let current = |row: &&Value| {
        let owner = &row["conversation_revision"];
        owner.is_null() || revision.is_null() || owner == revision
    };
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
