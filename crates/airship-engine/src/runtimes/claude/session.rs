use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::string;

pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id != "." && id != ".." && !id.contains(['/', '\\', '\0'])
}

pub fn project_key(cwd: &Path) -> Option<String> {
    let canonical = fs::canonicalize(cwd).ok()?;
    Some(
        canonical
            .to_str()?
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect(),
    )
}

pub fn pid_session(config: &Path, pid: u32, pane: &str) -> Option<Value> {
    pid_session_with_budget(
        config,
        pid,
        pane,
        &mut crate::runtimes::ReadBudget::default(),
    )
}
pub fn pid_session_with_budget(
    config: &Path,
    pid: u32,
    pane: &str,
    budget: &mut crate::runtimes::ReadBudget,
) -> Option<Value> {
    if !budget.available() {
        return None;
    }
    let file = File::open(config.join("sessions").join(format!("{pid}.json"))).ok()?;
    let mut bytes = Vec::new();
    let length = file.metadata().ok()?.len();
    if length > budget.remaining() as u64 {
        budget.consume(budget.remaining());
        return None;
    }
    file.take(budget.remaining() as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    budget.consume(bytes.len());
    if !budget.available() {
        return None;
    }
    if bytes.len() > 1024 * 1024 {
        return None;
    }
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    if value["pid"].as_u64() != Some(u64::from(pid)) || !valid_id(value["sessionId"].as_str()?) {
        return None;
    }
    match value.get("tmux") {
        Some(Value::Object(tmux)) => {
            let bindings: Vec<_> = ["pane", "pane_id", "paneId"]
                .iter()
                .filter_map(|key| tmux.get(*key))
                .collect();
            if bindings.is_empty() || bindings.iter().any(|v| v.as_str() != Some(pane)) {
                return None;
            }
        }
        Some(Value::String(tmux)) => {
            let fragments: Vec<_> = tmux.split('%').skip(1).collect();
            if fragments.len() != 1 {
                return None;
            }
            let digits: String = fragments[0]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            if digits.is_empty()
                || fragments[0].trim_end() != digits
                || format!("%{digits}") != pane
            {
                return None;
            }
        }
        Some(_) => return None,
        None => {}
    }
    Some(value)
}

pub fn discover_session(
    config: &Path,
    runtime_pids: &[u32],
    pane: &str,
    expected_id: Option<&str>,
) -> Option<String> {
    let mut ids: Vec<_> = runtime_pids
        .iter()
        .filter_map(|pid| pid_session(config, *pid, pane))
        .filter_map(|v| v["sessionId"].as_str().map(String::from))
        .collect();
    ids.sort();
    ids.dedup();
    match ids.as_slice() {
        [id] if expected_id.is_none_or(|expected| expected == id) => Some(id.clone()),
        [] => expected_id.filter(|s| valid_id(s)).map(String::from),
        _ => None,
    }
}

pub fn transcript(
    config: &Path,
    session_id: &str,
    cwd: &Path,
    observed: Option<&Path>,
) -> Option<PathBuf> {
    transcript_with_budget(
        config,
        session_id,
        cwd,
        observed,
        &mut crate::runtimes::ReadBudget::default(),
    )
}
pub fn transcript_with_budget(
    config: &Path,
    session_id: &str,
    cwd: &Path,
    observed: Option<&Path>,
    budget: &mut crate::runtimes::ReadBudget,
) -> Option<PathBuf> {
    if !valid_id(session_id) || !budget.available() {
        return None;
    }
    let filename = format!("{session_id}.jsonl");
    if let Some(path) =
        observed.filter(|p| p.file_name().is_some_and(|n| n == filename.as_str()) && p.is_file())
    {
        return Some(path.to_path_buf());
    }
    let projects = config.join("projects");
    if let Some(key) = project_key(cwd) {
        let path = projects.join(key).join(&filename);
        if path.is_file() {
            return Some(path);
        }
    }
    let mut newest = None;
    for entry in fs::read_dir(projects).ok()?.take(50_000) {
        if !budget.available() {
            return None;
        }
        let Ok(entry) = entry else {
            continue;
        };
        if !entry.file_type().ok()?.is_dir() {
            continue;
        }
        let path = entry.path().join(&filename);
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
            newest = Some((modified, path));
        }
    }
    newest.map(|(_, path)| path)
}

pub fn usage_tokens(usage: &Value, output: bool) -> Option<u64> {
    let map = usage.as_object().filter(|m| !m.is_empty())?;
    let mut total = 0u64;
    for key in [
        "input_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ]
    .into_iter()
    .chain(output.then_some("output_tokens"))
    {
        total = total.checked_add(map.get(key).map_or(Some(0), Value::as_u64)?)?;
    }
    Some(total)
}

pub fn tail_records(path: &Path) -> Vec<Value> {
    let read = || -> std::io::Result<Vec<Value>> {
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        let offset = size.saturating_sub(512 * 1024);
        file.seek(SeekFrom::Start(offset))?;
        let mut bytes = Vec::new();
        file.take(512 * 1024).read_to_end(&mut bytes)?;
        Ok(bytes
            .split(|b| *b == b'\n')
            .skip(usize::from(offset > 0))
            .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
            .filter(Value::is_object)
            .collect())
    };
    read().unwrap_or_default()
}

pub fn ctx_tokens(records: &[Value]) -> Option<u64> {
    records
        .iter()
        .rev()
        .filter(|r| r["type"] == "assistant" && r["isSidechain"] != true)
        .find_map(|r| usage_tokens(&r["message"]["usage"], false))
}

pub fn last_assistant_text(records: &[Value]) -> String {
    records
        .iter()
        .rev()
        .filter(|r| r["type"] == "assistant" && r["isSidechain"] != true)
        .find_map(|r| {
            let content = &r["message"]["content"];
            let text = if let Some(s) = content.as_str() {
                s.into()
            } else {
                content
                    .as_array()?
                    .iter()
                    .filter(|b| b["type"] == "text")
                    .map(|b| string(&b["text"]))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            (!text.is_empty()).then_some(text)
        })
        .unwrap_or_default()
}
