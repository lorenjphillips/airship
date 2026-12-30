use super::*;

pub(super) fn load(dir: &Path, spec: &Value) -> Result<Value> {
    let id = text(spec, "unit_id", "");
    if id.is_empty() {
        return Err("missing runner identity".into());
    }
    let path = dir.join("runner.json");
    let saved = read(&path);
    if spec["resume"] == true && path.try_exists().map_err(|e| e.to_string())? {
        if saved["unit_id"] != id || !saved["steps"].is_object() {
            return Err("cannot verify runner checkpoint identity; inspect before recovery".into());
        }
        return Ok(saved);
    }
    if saved["unit_id"] == id {
        return Err("existing runner checkpoint requires a resume".into());
    }
    let fresh = json!({"unit_id":id,"steps":{}});
    save(&path, &fresh)?;
    Ok(fresh)
}

pub(super) fn agent(
    host: &mut impl Host,
    output: Result<Output>,
    before: Option<&Value>,
    saved: &Value,
    last: &Path,
) -> Result<Value> {
    let mut recover = |cause: String| {
        if before.is_none_or(|prior| prior == saved)
            || saved["key"] != "agent"
            || saved["exit"] != 0
            || saved["timed_out"] != false
            || text(saved, "session_id", "").is_empty()
            || text(saved, "last_message", "").trim().is_empty()
            || !saved["denied"].is_array()
        {
            return Err(cause);
        }
        host.warning(&format!(
            "Recovered completed review after airship exec failed: {cause}"
        ));
        Ok(json!({"text":saved["last_message"],"denied":saved["denied"]}))
    };
    let output = match output {
        Ok(output) => output,
        Err(cause) => return recover(cause),
    };
    if service_lost(&output) {
        return Err(SERVICE_LOST.into());
    }
    let Ok(env) = serde_json::from_str::<Value>(&output.stdout) else {
        return recover("airship exec did not return JSON".into());
    };
    if output.code != 0 || !truth(&env["ok"]) {
        let cause = text(&env["error"], "message", "agent failed").to_owned();
        if matches!(
            env["error"]["code"].as_str(),
            Some("internal" | "store_busy")
        ) {
            return recover(cause);
        }
        return Err(cause);
    }
    let exit = [saved, &env["data"]]
        .into_iter()
        .find_map(|result| result["exit"].as_i64());
    let text = fs::read_to_string(last).unwrap_or_else(|_| {
        saved["last_message"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| env["data"]["last_message"].as_str())
            .unwrap_or("")
            .into()
    });
    if let Some(exit) = exit.filter(|exit| *exit != 0) {
        return Err(runtime_error(exit, &text));
    }
    let denied = saved
        .get("denied")
        .or_else(|| env["data"].get("denied"))
        .cloned()
        .unwrap_or(json!([]));
    Ok(json!({"text":text,"denied":denied}))
}

pub(super) fn publish(dir: &Path, launch: &str, outcome: Result<Value>) -> Result<Value> {
    let mut result = outcome.unwrap_or_else(|mut message: String| {
        message.truncate(message.floor_char_boundary(4096));
        json!({"status":"failed","summary":message,"chips":[{"text":"failed","tone":"bad"}]})
    });
    result["launch_id"] = json!(launch);
    let mut bytes = serde_json::to_vec(&result).map_err(|e| e.to_string())?;
    if bytes.len() > 512 * 1024 {
        result = completion_result(&result).ok_or("invalid runner result")?;
        result["launch_id"] = json!(launch);
        result["truncated"] = json!(true);
        bytes = serde_json::to_vec(&result).map_err(|e| e.to_string())?;
    }
    write(&dir.join("result.json"), &bytes, 0o600)?;
    Ok(result)
}
