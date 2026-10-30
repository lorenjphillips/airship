use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::super::TranscriptEvent;
use super::{session, string, text, usage};

#[derive(Clone, Debug)]
pub struct Parser {
    session_id: String,
    pub events: Vec<TranscriptEvent>,
    calls: BTreeMap<String, String>,
    pub usage: usage::TokenUsage,
}

impl Parser {
    pub fn new(session_id: &str) -> Self {
        Self {
            session_id: session_id.into(),
            events: Vec::new(),
            calls: BTreeMap::new(),
            usage: usage::TokenUsage::default(),
        }
    }
    fn event(&self, record: &Value, key: &str, kind: &str, text: String) -> TranscriptEvent {
        let id: String = Sha256::digest(format!("{}\0{key}", self.session_id).as_bytes())
            .iter()
            .take(16)
            .map(|b| format!("{b:02x}"))
            .collect();
        TranscriptEvent {
            id: id[..32].into(),
            ts: usage::epoch(&record["timestamp"]).unwrap_or(0.0),
            kind: kind.into(),
            text,
            truncated: false,
            model: None,
            tool: None,
        }
    }
    fn store(&mut self, event: &TranscriptEvent) {
        if let Some(old) = self.events.iter_mut().find(|e| e.id == event.id) {
            *old = event.clone();
        } else {
            self.events.push(event.clone());
        }
    }
    pub fn feed(&mut self, record: &Value, offset: u64) -> Vec<TranscriptEvent> {
        self.usage.consume(record);
        if record["isSidechain"] == true {
            return Vec::new();
        }
        let kind = string(&record["type"]);
        let key = record["uuid"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| offset.to_string());
        let mut output = Vec::new();
        if ["summary", "system", "error"].contains(&kind) {
            let subtype = string(&record["subtype"]);
            if kind == "system"
                && ![
                    "compact_boundary",
                    "local_command",
                    "stop_hook_summary",
                    "session_start",
                    "api_error",
                ]
                .contains(&subtype)
            {
                return output;
            }
            let mut value = ["summary", "content", "message", "stopReason", "reason"]
                .iter()
                .map(|f| text(&record[*f]).trim().to_owned())
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            if value == subtype {
                value.clear();
            }
            if subtype == "stop_hook_summary" && value.is_empty() {
                return output;
            }
            if value.is_empty() {
                value = match subtype {
                    "compact_boundary" => "Conversation compacted.",
                    "local_command" => "Local command completed.",
                    "session_start" => "Session started.",
                    "api_error" => "Request failed.",
                    _ if kind == "summary" => "Conversation summarized.",
                    _ => "Request failed.",
                }
                .into();
            }
            output.push(self.event(record, &key, "notice", value));
        } else if ["user", "assistant"].contains(&kind) {
            let message = &record["message"];
            let content = if let Some(s) = message["content"].as_str() {
                vec![json!({"type": "text", "text": s})]
            } else {
                message["content"].as_array().cloned().unwrap_or_default()
            };
            for (index, block) in content.iter().enumerate() {
                match string(&block["type"]) {
                    "text" | "thinking" | "redacted_thinking" => {
                        let typ = string(&block["type"]);
                        let value = match typ {
                            "thinking" => text(&block["thinking"]),
                            "redacted_thinking" => "Thinking is unavailable.".into(),
                            _ => text(&block["text"]),
                        };
                        let mut event = self.event(
                            record,
                            &format!("{key}:{index}"),
                            if typ == "text" { kind } else { "thinking" },
                            value,
                        );
                        if kind == "assistant" && typ == "text" {
                            event.model = message["model"].as_str().map(String::from);
                        }
                        if record["isCompactSummary"] == true
                            || record["isApiErrorMessage"] == true
                            || event.text.starts_with("[Request interrupted")
                        {
                            event.kind = "notice".into();
                            event.model = None;
                        }
                        output.push(event);
                    }
                    "tool_use" => {
                        let Some(call_id) = block["id"].as_str() else {
                            continue;
                        };
                        let name = block["name"].as_str().unwrap_or("tool");
                        let args = block["input"]
                            .as_object()
                            .map(|m| Value::Object(m.clone()))
                            .unwrap_or(json!({}));
                        let category = match name {
                            "Bash" => "shell",
                            "Edit" | "MultiEdit" | "Write" => "edit",
                            "Read" => "read",
                            "Glob" | "Grep" => "search",
                            "WebSearch" | "WebFetch" => "web",
                            "Task" | "Agent" => "task",
                            "TodoWrite" | "EnterPlanMode" | "ExitPlanMode" => "plan",
                            _ => "other",
                        };
                        let title = [
                            "command",
                            "file_path",
                            "pattern",
                            "query",
                            "url",
                            "description",
                        ]
                        .iter()
                        .find_map(|k| args[*k].as_str())
                        .unwrap_or(name);
                        let diff = if category == "edit" {
                            let edits = if name == "MultiEdit" {
                                args["edits"].as_array().cloned().unwrap_or_default()
                            } else {
                                vec![args.clone()]
                            };
                            Some(
                                edits
                                    .iter()
                                    .filter(|e| e.is_object())
                                    .map(|edit| {
                                        edit_diff(
                                            args["file_path"].as_str().unwrap_or("file"),
                                            string(&edit["old_string"]),
                                            edit.get("new_string")
                                                .or_else(|| edit.get("content"))
                                                .and_then(Value::as_str)
                                                .unwrap_or_default(),
                                        )
                                    })
                                    .collect::<String>(),
                            )
                        } else {
                            None
                        };
                        let mut event =
                            self.event(record, &format!("tool:{call_id}"), "tool", String::new());
                        event.tool = Some(
                            json!({"call_id": call_id, "name": name, "category": category, "title": title, "input": args, "status": "running", "result": {"text": null, "diff": diff, "exit": null}}),
                        );
                        for pending in &output {
                            self.store(pending);
                        }
                        self.calls.insert(call_id.into(), event.id.clone());
                        self.store(&event);
                        output.push(event);
                    }
                    "tool_result" => {
                        let Some(id) = self.calls.get(string(&block["tool_use_id"])) else {
                            continue;
                        };
                        let Some(mut event) = self.events.iter().find(|e| &e.id == id).cloned()
                        else {
                            continue;
                        };
                        let result = &record["toolUseResult"];
                        let exit = result
                            .get("exitCode")
                            .or_else(|| result.get("exit_code"))
                            .and_then(Value::as_i64);
                        if let Some(tool) = &mut event.tool {
                            tool["status"] = json!(if block["is_error"] == true
                                || exit.is_some_and(|v| v != 0)
                            {
                                "error"
                            } else {
                                "ok"
                            });
                            tool["result"]["text"] = json!(text(&block["content"]));
                            tool["result"]["exit"] = json!(exit);
                        }
                        output.push(event);
                    }
                    _ => {}
                }
            }
        }
        for event in &output {
            self.store(event);
        }
        output
    }
}

fn edit_diff(path: &str, old: &str, new: &str) -> String {
    if old == new {
        return "\n".into();
    }
    let before: Vec<_> = old.lines().collect();
    let after: Vec<_> = new.lines().collect();
    let range = |len: usize| match len {
        0 => "0,0".into(),
        1 => "1".into(),
        _ => format!("1,{len}"),
    };
    let mut patch = format!(
        "--- a/{path}\n+++ b/{path}\n@@ -{} +{} @@\n",
        range(before.len()),
        range(after.len())
    );
    for line in before {
        patch.push('-');
        patch.push_str(line);
        patch.push('\n');
    }
    for line in after {
        patch.push('+');
        patch.push_str(line);
        patch.push('\n');
    }
    patch
}

#[derive(Clone, Debug)]
pub struct Reader {
    pub parser: Parser,
    pub offset: u64,
    identity: Option<(u64, u64)>,
    anchor: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct ReadBatch {
    pub reset: bool,
    pub events: Vec<TranscriptEvent>,
    pub reason: Option<String>,
}

impl Reader {
    pub fn new(session_id: &str) -> Self {
        Self {
            parser: Parser::new(session_id),
            offset: 0,
            identity: None,
            anchor: Vec::new(),
        }
    }
    pub fn read(&mut self, path: &Path) -> ReadBatch {
        match self.read_file(path) {
            Ok(batch) => batch,
            Err(_) => ReadBatch {
                reset: false,
                events: Vec::new(),
                reason: Some("transcript unavailable".into()),
            },
        }
    }
    fn read_file(&mut self, path: &Path) -> std::io::Result<ReadBatch> {
        if path.extension().is_some_and(|s| s == "zst") {
            return Ok(ReadBatch {
                reset: false,
                events: Vec::new(),
                reason: Some("compressed transcript unsupported".into()),
            });
        }
        let mut file = File::open(path)?;
        let metadata = file.metadata()?;
        let identity = (metadata.dev(), metadata.ino());
        let mut reset = self
            .identity
            .is_some_and(|old| old != identity || metadata.len() < self.offset);
        if !reset && !self.anchor.is_empty() {
            file.seek(SeekFrom::Start(
                self.offset.saturating_sub(self.anchor.len() as u64),
            ))?;
            let mut anchor = vec![0; self.anchor.len()];
            reset = file.read_exact(&mut anchor).is_err() || anchor != self.anchor;
        }
        if reset {
            self.offset = 0;
            self.parser = Parser::new(&self.parser.session_id);
            self.anchor.clear();
        }
        self.identity = Some(identity);
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        std::io::Read::by_ref(&mut file)
            .take(8 * 1024 * 1024)
            .read_to_end(&mut bytes)?;
        let mut events = Vec::new();
        for raw in bytes.split_inclusive(|b| *b == b'\n') {
            if raw.last() != Some(&b'\n') {
                break;
            }
            let begin = self.offset;
            self.offset += raw.len() as u64;
            if raw.len() <= 4 * 1024 * 1024
                && let Ok(record) = serde_json::from_slice::<Value>(raw)
            {
                events.extend(self.parser.feed(&record, begin));
            }
        }
        let length = self.offset.min(128) as usize;
        file.seek(SeekFrom::Start(self.offset - length as u64))?;
        self.anchor.resize(length, 0);
        file.read_exact(&mut self.anchor)?;
        Ok(ReadBatch {
            reset,
            events,
            reason: None,
        })
    }
    pub fn context_tokens(&self, path: &Path) -> Option<u64> {
        session::ctx_tokens(&session::tail_records(path))
    }
}
