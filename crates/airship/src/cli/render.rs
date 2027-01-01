use super::*;

pub fn render_with_args(
    envelope: &Envelope,
    json_mode: bool,
    raw_schema: bool,
    args: &[String],
) -> String {
    if !json_mode && envelope.ok && envelope.command == "lane" && envelope.data["unit"].is_object()
    {
        let (role, reference) = resolve(args)
            .ok()
            .and_then(|(spec, tail)| arguments::parse(spec, tail).ok())
            .map(|(matches, _)| {
                (
                    strings(&matches, "role").join(" "),
                    one_line(&json!(strings(&matches, "ref").join(" "))),
                )
            })
            .unwrap_or_default();
        let unit = &envelope.data["unit"];
        return format!(
            "{}:{}  {}{}",
            one_line(&unit["host"]),
            one_line(&unit["name"]),
            role,
            if reference.is_empty() {
                String::new()
            } else {
                format!(" {reference}")
            }
        );
    }
    render(envelope, json_mode, raw_schema)
}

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
    if let Some(hosts) = envelope.data["hosts"].as_array()
        && (envelope.ok || envelope.exit_code() == 8)
        && catalog::find(&envelope.command).is_some_and(|spec| account_fanout(spec.id))
    {
        return hosts
            .iter()
            .map(account_host)
            .collect::<Vec<_>>()
            .join("\n");
    }
    if envelope.command == "runtimes update"
        && let Some(rows) = envelope.data["updates"]
            .as_array()
            .filter(|rows| !rows.is_empty())
    {
        let mut lines: Vec<String> = rows.iter().map(runtime_update).collect();
        if let Some(error) = &envelope.error {
            lines.push(format!("error: {} [{}]", error.message, error.code));
            for (host, failure) in error.details["hosts"].as_object().into_iter().flatten() {
                let message = failure["message"].as_str().unwrap_or_default();
                lines.push(format!("  {host}: {message}"));
            }
        }
        return lines.join("\n");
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
    if matches!(envelope.command.as_str(), "ls" | "lane ls")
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
                        .or_else(|| unit["queue"]["waiting"]["text"].as_str())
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
    if envelope.command == "queue ls"
        && let Some(messages) = envelope.data["messages"].as_array()
    {
        return queue_rows(&envelope.data, messages);
    }
    if envelope.command == "history ls"
        && let Some(records) = envelope.data["records"].as_array()
    {
        let rows: Vec<_> = records.iter().map(history_row).collect();
        return rows.join("\n");
    }
    if envelope.command == "usage"
        && let Some(hosts) = envelope.data["hosts"].as_array()
    {
        return hosts.iter().flat_map(usage).collect::<Vec<_>>().join("\n");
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

const CLIP: usize = 160;

fn one_line(value: &Value) -> String {
    let text = value.as_str().unwrap_or_default();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
        if let Some((end, _)) = line.char_indices().nth(CLIP) {
            line.truncate(end);
            line.push('…');
            break;
        }
    }
    line
}

fn noted(line: String, notes: &[String]) -> String {
    if notes.is_empty() {
        line
    } else {
        format!("{line} ({})", notes.join("; "))
    }
}

fn queue_rows(queue: &Value, messages: &[Value]) -> String {
    let mut head = format!(
        "{}  revision {}",
        one_line(&queue["unit"]),
        queue["revision"]
    );
    let waiting = one_line(&queue["waiting"]["text"]);
    if !waiting.is_empty() {
        head = format!("{head}  {waiting}");
    }
    let rows = messages.iter().map(|message| {
        let [id, status, text] = ["id", "status", "text"].map(|key| one_line(&message[key]));
        let error = one_line(&message["error"]["message"]);
        let error = (!error.is_empty()).then_some(error);
        noted(format!("{id}  {status}  {text}"), error.as_slice())
    });
    let lines: Vec<_> = std::iter::once(head).chain(rows).collect();
    lines.join("\n")
}

fn history_row(record: &Value) -> String {
    let [id, host, name, title, role] =
        ["id", "host", "name", "title", "role"].map(|key| one_line(&record[key]));
    let mut parts = vec![id];
    let name = if host.is_empty() {
        name
    } else {
        format!("{host}:{name}")
    };
    if title.is_empty() {
        parts.push(name);
    } else {
        parts.extend([title, format!("[{name}]")]);
    }
    parts.push(role);
    let result = &record["result"];
    let [status, summary] = ["status", "summary"].map(|key| one_line(&result[key]));
    let moved = one_line(&record["moved_to"]);
    if !status.is_empty() {
        let summary = Some(summary).filter(|text| !text.is_empty());
        parts.push(summary.map_or(status.clone(), |text| format!("{status}: {text}")));
    } else if !moved.is_empty() {
        parts.push(format!("moved to {moved}"));
    } else if let Some(exit) = record["exit"].as_i64() {
        parts.push(format!("exit {exit}"));
    }
    parts.retain(|part| !part.is_empty());
    let mut notes = Vec::new();
    if record["resumable"] == true {
        notes.push("resumable".into());
    }
    if record["delivery_unsettled"] == true {
        notes.push("delivery unsettled".into());
    }
    for blocked in result["blocked"].as_array().into_iter().flatten() {
        notes.push(format!("question: {}", one_line(&blocked["question"])));
        notes.push(format!("recommend: {}", one_line(&blocked["recommend"])));
    }
    let kept = one_line(&record["reason"]);
    if !kept.is_empty() {
        notes.push(format!("workspace kept: {kept}"));
    }
    noted(parts.join("  "), &notes)
}

fn usage(host: &Value) -> Vec<String> {
    let text = |row: &Value, key: &str| row[key].as_str().unwrap_or("unknown").to_owned();
    let mut units: Vec<(String, Value)> = Vec::new();
    for row in host["units"].as_array().into_iter().flatten() {
        let label = format!("  {}  {}", text(row, "unit"), text(row, "runtime"));
        let index = units.iter().position(|(known, _)| *known == label);
        let index = index.unwrap_or_else(|| {
            units.push((label, json!({"tokens_complete":true})));
            units.len() - 1
        });
        let sum = &mut units[index].1;
        if row["tokens"].is_null() {
            sum["tokens_complete"] = json!(false);
        }
        for key in ["tokens", "requests", "cold_requests"] {
            add(sum, key, &row[key]);
        }
        for (kind, value) in row["token_kinds"].as_object().into_iter().flatten() {
            add(&mut sum["token_kinds"], kind, value);
        }
    }
    let mut lines = vec![usage_line(&text(host, "id"), host)];
    lines.extend(
        host["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .map(usage_account),
    );
    lines.extend(units.iter().map(|(label, sum)| usage_line(label, sum)));
    lines
}

fn usage_account(account: &Value) -> String {
    let mut fields = vec![format!(
        "  account {}",
        account["id"].as_str().unwrap_or("unknown")
    )];
    for window in account["windows"].as_array().into_iter().flatten() {
        let id = window["id"].as_str().unwrap_or("unknown");
        let used = window["used_percent"]
            .as_f64()
            .map(|value| format!("{value}%"))
            .unwrap_or_else(|| "unknown".into());
        let reset = window["resets_at"]
            .as_f64()
            .and_then(|seconds| {
                time::OffsetDateTime::from_unix_timestamp(seconds.floor() as i64).ok()
            })
            .map(|date| {
                format!(
                    "{} {:02}:{:02} UTC",
                    date.date(),
                    date.hour(),
                    date.minute()
                )
            })
            .unwrap_or_else(|| "unknown".into());
        let state = window["state"].as_str().unwrap_or("unknown");
        let stale = if window["freshness"] == "stale" && state != "stale" {
            " (stale)"
        } else {
            ""
        };
        fields.push(format!("{id} {used} resets {reset} state {state}{stale}"));
    }
    fields.join("  ")
}

fn add(sum: &mut Value, key: &str, value: &Value) {
    if let Some(value) = value.as_u64() {
        sum[key] = json!(sum[key].as_u64().unwrap_or(0).saturating_add(value));
    }
}

fn usage_line(label: &str, row: &Value) -> String {
    let Some(tokens) = row["tokens"].as_u64() else {
        return format!("{label}  tokens unknown");
    };
    let kinds = &row["token_kinds"];
    let part = |key: &str, name: &str| {
        let value = kinds[key].as_u64()?;
        Some(format!("{name} {}", compact(value)))
    };
    let detail = |parts: Vec<Option<String>>| {
        let parts: Vec<_> = parts.into_iter().flatten().collect();
        if parts.is_empty() {
            String::new()
        } else {
            format!(" ({})", parts.join(", "))
        }
    };
    let partial = if row["tokens_complete"] == false {
        " (partial)"
    } else {
        ""
    };
    let mut fields = vec![format!("{label}  {} tokens{partial}", compact(tokens))];
    fields.extend(part("input", "input"));
    fields.extend(part("cache_write", "cache write").map(|text| {
        text + &detail(vec![
            part("cache_write_5m", "5m"),
            part("cache_write_1h", "1h"),
        ])
    }));
    fields.extend(part("cache_read", "cache read"));
    fields.extend(
        part("output", "output").map(|text| text + &detail(vec![part("reasoning", "reasoning")])),
    );
    if let Some(requests) = row["requests"].as_u64() {
        let cold = row["cold_requests"].as_u64();
        let cold = cold.map(|cold| format!("{cold} cold"));
        fields.push(format!("requests {requests}{}", detail(vec![cold])));
    }
    fields.join("  ")
}

fn compact(value: u64) -> String {
    let (unit, suffix) = match value {
        0..1_000 => return value.to_string(),
        1_000..1_000_000 => (1_000, "k"),
        1_000_000..1_000_000_000 => (1_000_000, "M"),
        _ => (1_000_000_000, "B"),
    };
    format!("{}.{}{suffix}", value / unit, value % unit * 10 / unit)
}

fn account_host(row: &Value) -> String {
    let host = one_line(&row["host"]);
    if let Some(error) = row.get("error") {
        return format!(
            "{host}  {}  {}",
            one_line(&error["code"]),
            one_line(&error["message"])
        );
    }
    if let Some(accounts) = row["accounts"].as_array() {
        let mut lines = vec![if row["complete"] == false {
            format!("{host}  incomplete")
        } else {
            host
        }];
        for account in accounts {
            let state = match account["signed_in"].as_bool() {
                Some(true) => "signed_in",
                Some(false) => "signed_out",
                None => "unknown",
            };
            let mut line = format!("{}  {state}", usage_account(account));
            if account["default"] == true {
                line.push_str("  default");
            }
            if account["email"].is_string() {
                line.push_str(&format!("  {}", one_line(&account["email"])));
            }
            lines.push(line);
        }
        return lines.join("\n");
    }
    let mut fields = vec![host, one_line(&row["account"])];
    if row["dry_run"] == true {
        fields.push("dry run".into());
    }
    for key in ["state", "email", "attempt"] {
        if row[key].is_string() {
            fields.push(one_line(&row[key]));
        }
    }
    if row["attempt_state"].is_string() && row["attempt_state"] != row["state"] {
        fields.push(format!("attempt {}", one_line(&row["attempt_state"])));
    }
    for key in ["url", "device_code"] {
        if let Some(value) = row[key].as_str() {
            fields.push(value.into());
        }
    }
    fields.join("  ")
}

fn runtime_update(row: &Value) -> String {
    let text = |key: &str| row[key].as_str().unwrap_or("unknown");
    let state = match text("state") {
        "updated" => format!("{} → {}", text("previous"), text("version")),
        "current" => format!("{} (already current)", text("version")),
        "not_installed" => "not installed".into(),
        "would_update" => format!("{} (would update)", text("previous")),
        "in_use" => {
            let units = row["units"].as_array().into_iter().flatten();
            let units: Vec<_> = units.filter_map(Value::as_str).collect();
            format!("{} (in use by {})", text("version"), units.join(", "))
        }
        "failed" => format!("{} (failed: {})", text("version"), text("error")),
        _ => "updater finished; version unknown".into(),
    };
    let warning = row["warning"].as_str().map(|text| format!("; {text}"));
    format!(
        "{}  {}  {state}{}",
        text("host"),
        text("runtime"),
        warning.unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_text_prints_one_line_per_unit_and_omits_unreported_kinds() {
        let session = serde_json::json!({"unit":"planner","runtime":"claude","tokens":1_500_000,
            "token_kinds":{"input":500,"cache_write":99_500,"cache_write_5m":0,"cache_write_1h":99_500,"cache_read":1_390_000,"output":10_000,"reasoning":4_000},
            "requests":12,"cold_requests":1});
        let envelope = Envelope::success(
            "usage",
            "studio",
            serde_json::json!({"hosts":[{"id":"studio","tokens":3_000_950,"tokens_complete":false,
                "accounts":[{"id":"primary","windows":[
                    {"id":"5h","used_percent":95,"resets_at":1_800_000_000.5,"freshness":"fresh","state":"fresh"},
                    {"id":"7d","used_percent":42.5,"resets_at":1_800_100_000,"freshness":"stale","state":"stale"},
                    {"id":"1d","used_percent":null,"reported_used_percent":100,"resets_at":1_799_000_000,"freshness":"stale","state":"reset_passed"},
                    {"id":"other","used_percent":null,"resets_at":null,"freshness":"unknown","state":"unknown"}
                ]},{"id":"secondary","windows":[]}],"units":[
                session, session,
                {"unit":"worker","runtime":"codex","tokens":950,"token_kinds":{"input":900,"output":50},"requests":2},
                {"unit":"worker","runtime":"codex","tokens":null},
                {"unit":"idle","runtime":"codex","tokens":null}]}]}),
        );
        assert_eq!(
            render(&envelope, false, false),
            "studio  3.0M tokens (partial)\n  \
             account primary  5h 95% resets 2027-01-15 08:00 UTC state fresh  7d 42.5% resets 2027-01-16 11:46 UTC state stale  1d unknown resets 2027-01-03 18:13 UTC state reset_passed (stale)  other unknown resets unknown state unknown\n  \
             account secondary\n  \
             planner  claude  3.0M tokens  input 1.0k  cache write 199.0k (5m 0, 1h 199.0k)  cache read 2.7M  output 20.0k (reasoning 8.0k)  requests 24 (2 cold)\n  \
             worker  codex  950 tokens (partial)  input 900  output 50  requests 2\n  \
             idle  codex  tokens unknown"
        );
        assert_eq!(
            render(&envelope, true, false),
            serde_json::to_string(&envelope).unwrap_or_default()
        );
    }
}
