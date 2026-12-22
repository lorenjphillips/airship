use super::*;

pub fn render(envelope: &Envelope, json_mode: bool, raw_schema: bool) -> String {
    if raw_schema
        && envelope.ok
        && envelope.command == "schema"
        && envelope.data.get("$schema").is_some()
    {
        return serde_json::to_string_pretty(&envelope.data).unwrap_or_default();
    }
    if json_mode {
        return serde_json::to_string(envelope)
            .unwrap_or_else(|e| format!("serialization failed: {e}"));
    }
    if envelope.ok && envelope.command == "host setup-prompt" {
        return envelope.data["prompt"].as_str().unwrap_or_default().into();
    }
    if let Some(error) = &envelope.error {
        return format!(
            "error: {} [{}]{}",
            error.message,
            error.code,
            error
                .hint
                .as_ref()
                .map(|h| format!("\n  hint: {h}"))
                .unwrap_or_default()
        );
    }
    if matches!(envelope.command.as_str(), "guide" | "skill install")
        && let Some(text) = envelope.data["text"].as_str()
    {
        return text.into();
    }
    if envelope.command == "version" {
        return envelope.data["version"].as_str().unwrap_or(VERSION).into();
    }
    if envelope.command == "peek" {
        return envelope.data["lines"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
    }
    if envelope.command == "ls"
        && let Some(units) = envelope.data["units"].as_array()
    {
        let shown = units.iter().any(|unit| unit["phase"] == "stopped");
        let rows = envelope.data["stopped"].as_array().into_iter().flatten();
        let counts = rows.filter(|_| !shown).map(|row| {
            let owner = units.iter().find(|unit| unit["unit_id"] == row["owner"]);
            let owner = owner.map_or(&row["owner"], |unit| &unit["name"]);
            let [host, role, owner] =
                [&row["host"], &row["role"], owner].map(|value| value.as_str().unwrap_or_default());
            let count = &row["count"];
            format!("{host}: {count} stopped {role} of {owner} hidden (--all)")
        });
        return units
            .iter()
            .map(|unit| {
                let name = unit["id"]
                    .as_str()
                    .or_else(|| unit["name"].as_str())
                    .unwrap_or_default();
                let name = unit["title"]
                    .as_str()
                    .map(|title| format!("{title}  [{name}]"))
                    .unwrap_or_else(|| name.into());
                let moving = &unit["move"];
                if moving["state"] == "active" {
                    let destination = moving["to"].as_str().unwrap_or_default();
                    let waiting = moving["wait_reason"]
                        .as_str()
                        .filter(|reason| !reason.is_empty())
                        .map(|reason| format!(" (waiting: {reason})"))
                        .unwrap_or_default();
                    format!("{name}  moving → {destination}{waiting}")
                } else {
                    let activity = unit["activity"].as_str().unwrap_or("unknown");
                    let reason = moving["error"]
                        .as_str()
                        .or_else(|| unit["reason"].as_str())
                        .filter(|reason| !reason.is_empty())
                        .map(|reason| format!(" ({reason})"))
                        .unwrap_or_default();
                    format!("{name}  {activity}{reason}")
                }
            })
            .chain(counts)
            .collect::<Vec<_>>()
            .join("\n");
    }
    if let Some(command) = envelope.data.get("command") {
        let mut lines = vec![
            command["usage"].as_str().unwrap_or("").to_owned(),
            command["summary"].as_str().unwrap_or("").to_owned(),
        ];
        if let Some(arguments) = command["args"].as_array() {
            for arg in arguments {
                let flags = arg["flags"]
                    .as_array()
                    .map(|v| {
                        v.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                lines.push(format!(
                    "  {}  {}",
                    if flags.is_empty() {
                        arg["name"].as_str().unwrap_or("")
                    } else {
                        &flags
                    },
                    arg["help"].as_str().unwrap_or("")
                ));
            }
        }
        for arg in GLOBAL_FLAGS {
            lines.push(format!("  {}  {}", arg.flags.join(", "), arg.help));
        }
        return lines.join("\n");
    }
    if let Some(commands) = envelope.data["commands"].as_array() {
        return commands
            .iter()
            .map(|c| {
                format!(
                    "{}\n  {}",
                    c["usage"].as_str().unwrap_or(""),
                    c["summary"].as_str().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    if let Some(schemas) = envelope.data["schemas"].as_array() {
        return schemas
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
    }
    serde_json::to_string_pretty(&envelope.data).unwrap_or_default()
}
