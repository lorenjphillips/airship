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
