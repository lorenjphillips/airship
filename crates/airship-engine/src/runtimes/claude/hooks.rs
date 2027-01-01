use serde_json::{Value, json};

use super::{shell_join, string};

pub fn hook_settings(permission: &str, command: &[String], original: &Value) -> Value {
    let mut hooks = serde_json::Map::new();
    for (event, timeout) in [
        ("SessionStart", 60),
        ("UserPromptSubmit", 10),
        ("Stop", 30),
        ("StopFailure", 10),
        ("Notification", 10),
        ("PreCompact", 10),
        ("SessionEnd", 10),
    ] {
        let mut argv = command.to_vec();
        argv.push(event.into());
        hooks.insert(event.into(), json!([{"hooks": [{"type": "command", "command": shell_join(&argv), "timeout": timeout}]}]));
    }
    for event in ["PreToolUse", "MessageDisplay"] {
        let mut argv = command.to_vec();
        argv.push(event.into());
        let command = format!("{} >/dev/null 2>&1 || true", shell_join(&argv));
        hooks.insert(event.into(), json!([{"hooks": [{"type": "command", "command": command, "timeout": 5, "async": true}]}]));
    }
    let mut statusline = original.as_object().cloned().unwrap_or_default();
    let mut argv = command.to_vec();
    argv.push("StatusLine".into());
    if let Some(original_command) = original["command"].as_str().filter(|s| !s.is_empty()) {
        argv.push(format!("--statusline-command={original_command}"));
    }
    statusline.insert("type".into(), json!("command"));
    statusline.insert("command".into(), json!(shell_join(&argv)));
    let mut result = json!({"hooks": hooks, "statusLine": statusline});
    if permission == "unattended" {
        result["skipDangerousModePermissionPrompt"] = json!(true);
    }
    result
}

pub fn normalize_hook(
    event: &str,
    payload: &Value,
    transcript_last_message: &str,
) -> (String, Value) {
    let name = match event {
        "SessionStart" => "session_start",
        "UserPromptSubmit" => "prompt_submit",
        "Stop" => "stop",
        "StopFailure" => "stop_failure",
        "Notification" => "notification",
        "PreCompact" => "pre_compact",
        "SessionEnd" => "session_end",
        other => other,
    };
    let mut fields = payload.as_object().cloned().unwrap_or_default();
    fields.insert("transcript".into(), payload["transcript_path"].clone());
    let last = payload["last_assistant_message"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(transcript_last_message);
    fields.insert("last_message".into(), json!(last));
    fields.insert(
        "notify_type".into(),
        payload
            .get("notification_type")
            .cloned()
            .unwrap_or(json!("")),
    );
    fields.insert(
        "last_error".into(),
        payload
            .get("error")
            .filter(|v| !string(v).is_empty())
            .or_else(|| payload.get("message"))
            .cloned()
            .unwrap_or(json!("")),
    );
    (name.into(), Value::Object(fields))
}

pub fn hook_response(event: &str, result: &Value) -> Option<Value> {
    match event {
        "SessionStart" | "session_start" => {
            let context = result
                .get("additionalContext")
                .or_else(|| result.get("context"))?;
            (!string(context).is_empty()).then(|| json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": context}}))
        }
        "Stop" | "stop" if result["decision"] == "block" || result["block"] == true => Some(
            json!({"decision": "block", "reason": result.get("reason").cloned().unwrap_or(json!(""))}),
        ),
        _ => None,
    }
}

pub fn statusline_settings(
    config: &std::path::Path,
    cwd: &std::path::Path,
    managed: &[std::path::PathBuf],
) -> Value {
    use std::io::Read;
    let mut files = vec![config.join("settings.json")];
    if let Ok(directory) = cwd.canonicalize() {
        for parent in directory.ancestors().collect::<Vec<_>>().into_iter().rev() {
            files.push(parent.join(".claude/settings.json"));
            files.push(parent.join(".claude/settings.local.json"));
        }
    }
    files.push(config.join("managed-settings.json"));
    files.extend_from_slice(managed);
    let mut selected = json!({});
    for path in files {
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file.take(1024 * 1024 + 1).read_to_end(&mut bytes).is_err() || bytes.len() > 1024 * 1024
        {
            continue;
        }
        if let Ok(value) = serde_json::from_slice::<Value>(&bytes)
            && let Some(statusline) = value.get("statusLine")
        {
            selected = statusline.clone();
        }
    }
    if selected["type"] == "command" && selected["command"].is_string() {
        selected
    } else {
        json!({})
    }
}
