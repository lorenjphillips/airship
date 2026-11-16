use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::super::TranscriptEvent;
use super::{session, string, text, usage};

pub(crate) fn native_body_v1(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("\n\n<pasted_content id=\"") else {
        return text;
    };
    let Some((id, rest)) = rest.split_once("\">\n") else {
        return text;
    };
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return text;
    }
    let Some((body, closing)) = rest.rsplit_once("\n</pasted_content id=\"") else {
        return text;
    };
    if closing.strip_suffix("\">\n") != Some(id) {
        return text;
    }
    body
}

fn tagged<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = start + text[start..].find(&close)?;
    Some(&text[start..end])
}

fn plain(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.next_if_eq(&'[').is_some() {
                while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
            }
        } else {
            output.push(c);
        }
    }
    output.trim().to_owned()
}

fn harness_notice(record: &Value) -> Option<Option<String>> {
    let content = &record["message"]["content"];
    let body = match content {
        Value::String(value) => value.clone(),
        Value::Array(blocks) if blocks.iter().all(|b| b["type"] == "text") => text(content),
        _ => return (record["isMeta"] == true).then_some(None),
    };
    let origin = &record["origin"];
    if origin["kind"] == "task-notification" {
        let summary = tagged(&body, "summary").map(plain).unwrap_or_default();
        return Some(Some(if summary.is_empty() {
            "Background task finished.".into()
        } else {
            summary
        }));
    }
    if origin["kind"] == "peer" {
        let from = origin["name"].as_str().unwrap_or("another session");
        let message = origin["body"]
            .as_str()
            .map(plain)
            .or_else(|| tagged(&body, "cross-session-message").map(plain))
            .unwrap_or_default();
        return Some(Some(
            format!("Message from {from}: {message}").trim().to_owned(),
        ));
    }
    if record["isMeta"] == true {
        return Some(
            (record["promptSource"] == "system")
                .then(|| plain(&body))
                .filter(|value| !value.is_empty()),
        );
    }
    command_markup(&body)
}

fn without_reminders(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<system-reminder>") {
        let Some(length) = rest[start..].find("</system-reminder>") else {
            break;
        };
        output.push_str(&rest[..start]);
        rest = &rest[start + length + "</system-reminder>".len()..];
    }
    output.push_str(rest);
    if output.len() == text.len() {
        output
    } else {
        output.trim().to_owned()
    }
}

fn command_markup(body: &str) -> Option<Option<String>> {
    let trimmed = body.trim_start();
    if trimmed.starts_with("<command-name>") || trimmed.starts_with("<command-message>") {
        let name = tagged(body, "command-name")
            .or_else(|| tagged(body, "command-message"))
            .map(plain)
            .unwrap_or_default();
        let args = tagged(body, "command-args").map(plain).unwrap_or_default();
        let value = format!("{name} {args}").trim().to_owned();
        return Some((!value.is_empty()).then_some(value));
    }
    if trimmed.starts_with("<bash-input>") {
        let input = tagged(body, "bash-input").map(plain).unwrap_or_default();
        return Some(Some(format!("! {input}").trim().to_owned()));
    }
    for tags in [
        ["local-command-stdout", "local-command-stderr"],
        ["bash-stdout", "bash-stderr"],
    ] {
        if tags
            .iter()
            .any(|tag| trimmed.starts_with(&format!("<{tag}>")))
        {
            let value = tags
                .iter()
                .filter_map(|tag| tagged(body, tag).map(plain))
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            return Some((!value.is_empty()).then_some(value));
        }
    }
    None
}

#[derive(Clone, Debug)]
pub struct Parser {
    session_id: String,
    full: bool,
    raw_user_text: bool,
    pub events: Vec<TranscriptEvent>,
    calls: BTreeMap<String, String>,
    index: BTreeMap<String, usize>,
    retained_bytes: usize,
    pub reconciliation_required: bool,
    session_mismatch: bool,
    pub usage: usage::TokenUsage,
    pub history_seen: bool,
    pub turn_active: Option<bool>,
    pub turn_completed: Option<i64>,
}

impl Parser {
    pub fn new(session_id: &str) -> Self {
        Self {
            session_id: session_id.into(),
            full: false,
            raw_user_text: false,
            events: Vec::new(),
            calls: BTreeMap::new(),
            index: BTreeMap::new(),
            retained_bytes: 0,
            reconciliation_required: false,
            session_mismatch: false,
            usage: usage::TokenUsage::default(),
            history_seen: false,
            turn_active: None,
            turn_completed: None,
        }
    }
    pub fn for_transcript(session_id: &str) -> Self {
        Self {
            full: true,
            ..Self::new(session_id)
        }
    }
    pub(crate) fn for_receipts(session_id: &str) -> Self {
        Self {
            raw_user_text: true,
            full: true,
            ..Self::new(session_id)
        }
    }
    pub(crate) fn for_index(session: &str, pending: Vec<TranscriptEvent>) -> Self {
        let mut parser = Self::for_transcript(session);
        for event in pending {
            if let Some(id) = event
                .tool
                .as_ref()
                .and_then(|tool| tool["call_id"].as_str())
            {
                parser.calls.insert(id.into(), event.id.clone());
                parser.store(&event);
            }
        }
        parser
    }
    pub(crate) fn index_checkpoint(&mut self) -> bool {
        self.events.retain(|event| {
            event
                .tool
                .as_ref()
                .is_some_and(|tool| tool["status"] == "running")
        });
        let bounded = self.events.len() > 128
            || self
                .events
                .iter()
                .map(|event| {
                    event.text.len() + event.tool.as_ref().map_or(0, |tool| tool.to_string().len())
                })
                .sum::<usize>()
                > 4 * 1024 * 1024;
        if bounded {
            self.events.clear();
        }
        self.index.clear();
        self.calls.clear();
        for (index, event) in self.events.iter().enumerate() {
            self.index.insert(event.id.clone(), index);
            if let Some(id) = event
                .tool
                .as_ref()
                .and_then(|tool| tool["call_id"].as_str())
            {
                self.calls.insert(id.into(), event.id.clone());
            }
        }
        self.retained_bytes = 0;
        bounded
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
            attachments: None,
        }
    }
    fn store(&mut self, event: &TranscriptEvent) {
        if let Some(index) = self.index.get(&event.id) {
            self.events[*index] = event.clone();
        } else {
            self.index.insert(event.id.clone(), self.events.len());
            self.events.push(event.clone());
        }
    }
    pub fn feed(&mut self, record: &Value, offset: u64) -> Vec<TranscriptEvent> {
        if self.reconciliation_required {
            return Vec::new();
        }
        if record
            .get("sessionId")
            .is_some_and(|value| value.as_str() != Some(self.session_id.as_str()))
        {
            self.reconciliation_required = true;
            self.session_mismatch = true;
            return Vec::new();
        }
        let bytes = record.to_string().len();
        let content = record["message"]["content"].as_array();
        let blocks = if ["summary", "system", "error"].contains(&string(&record["type"])) {
            1
        } else {
            content.map_or(1, |blocks| {
                blocks.iter().filter(|b| b["type"] != "tool_result").count()
            })
        };
        let calls = content.map_or(0, |blocks| {
            blocks.iter().filter(|b| b["type"] == "tool_use").count()
        });
        if !self.full
            && (self.events.len().saturating_add(blocks) > 1024
                || self.calls.len().saturating_add(calls) > 1024
                || self.retained_bytes.saturating_add(bytes) > 4 * 1024 * 1024)
        {
            self.reconciliation_required = true;
            return Vec::new();
        }
        if !self.full {
            self.usage.consume(record);
            if self.usage.reconciliation_required {
                self.reconciliation_required = true;
                return Vec::new();
            }
        }
        self.retained_bytes += bytes;
        if record["isSidechain"] == true {
            return Vec::new();
        }
        let kind = string(&record["type"]);
        if kind == "user" || kind == "assistant" {
            let ended = kind == "assistant" && record["message"]["stop_reason"] == "end_turn";
            self.turn_active = Some(!ended);
            self.turn_completed = ended
                .then(|| usage::epoch(&record["timestamp"]).map(|at| at as i64))
                .flatten();
        }
        self.history_seen |= !(kind == "system" && record["subtype"] == "session_start"
            || super::observer_metadata(record));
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
            if subtype == "local_command" {
                match command_markup(&value) {
                    Some(Some(clean)) => value = clean,
                    Some(None) => return output,
                    None => {}
                }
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
            if kind == "user" && !self.raw_user_text {
                match harness_notice(record) {
                    Some(Some(value)) => {
                        output.push(self.event(record, &format!("{key}:0"), "notice", value));
                        for event in &output {
                            self.store(event);
                        }
                        return output;
                    }
                    Some(None) => return output,
                    None => {}
                }
            }
            let message = &record["message"];
            let content = if let Some(s) = message["content"].as_str() {
                vec![json!({"type": "text", "text": s})]
            } else {
                message["content"].as_array().cloned().unwrap_or_default()
            };
            let mut images = Vec::new();
            for (index, block) in content.iter().enumerate() {
                match string(&block["type"]) {
                    "image" => {
                        let size = block["source"]["data"]
                            .as_str()
                            .map(|data| data.len() / 4 * 3);
                        images.push(json!({"name":format!("Image {}", images.len() + 1),"host_path":"","size":size.unwrap_or(0),"kind":"image"}));
                    }
                    "text" | "thinking" | "redacted_thinking" => {
                        let typ = string(&block["type"]);
                        let value = match typ {
                            "thinking" => text(&block["thinking"]),
                            "redacted_thinking" => "Thinking is unavailable.".into(),
                            _ => text(&block["text"]),
                        };
                        let value = if !self.raw_user_text
                            && kind == "user"
                            && typ == "text"
                            && content.len() == 1
                        {
                            native_body_v1(&value).to_owned()
                        } else {
                            value
                        };
                        let value = if !self.raw_user_text && kind == "user" && typ == "text" {
                            without_reminders(&value)
                        } else {
                            value
                        };
                        if value.trim().is_empty() && !(self.raw_user_text && kind == "user") {
                            continue;
                        }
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
                        let Some(mut event) = self
                            .index
                            .get(id)
                            .and_then(|index| self.events.get(*index))
                            .cloned()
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
            if !images.is_empty() {
                let images = Some(Value::Array(images));
                if let Some(event) = output
                    .iter_mut()
                    .find(|event| event.kind == kind && event.tool.is_none())
                {
                    event.attachments = images;
                } else {
                    let mut event =
                        self.event(record, &format!("{key}:image"), kind, String::new());
                    event.attachments = images;
                    output.push(event);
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

type Stamp = (u64, i64, i64, i64, i64);

#[derive(Clone, Debug)]
pub struct Reader {
    pub parser: Parser,
    pub offset: u64,
    identity: Option<(u64, u64)>,
    digest: Sha256,
    verification: Option<(Stamp, u64, Sha256)>,
    stamp: Option<Stamp>,
    cursor: u64,
    pending: Vec<u8>,
    skipping: bool,
    loss: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub struct ReadBatch {
    pub reset: bool,
    pub events: Vec<TranscriptEvent>,
    pub reason: Option<String>,
    pub continuation: bool,
    pub reconciliation_required: bool,
}

impl Reader {
    pub fn new(session_id: &str) -> Self {
        Self {
            parser: Parser::new(session_id),
            offset: 0,
            identity: None,
            digest: Sha256::new(),
            verification: None,
            stamp: None,
            cursor: 0,
            pending: Vec::new(),
            skipping: false,
            loss: None,
        }
    }
    pub fn read(&mut self, path: &Path) -> ReadBatch {
        self.read_with_budget(path, &mut crate::runtimes::ReadBudget::default())
    }
    fn pending_events(&mut self) -> Vec<TranscriptEvent> {
        match serde_json::from_slice::<Value>(&self.pending) {
            Ok(record) => self.parser.feed(&record, self.offset),
            Err(_) => {
                self.loss.get_or_insert("invalid transcript record");
                Vec::new()
            }
        }
    }
    pub fn read_with_budget(
        &mut self,
        path: &Path,
        budget: &mut crate::runtimes::ReadBudget,
    ) -> ReadBatch {
        match self.read_file(path, budget) {
            Ok(batch) => batch,
            Err(_) => ReadBatch {
                reset: false,
                events: Vec::new(),
                reason: Some("transcript unavailable".into()),
                continuation: false,
                reconciliation_required: true,
            },
        }
    }
    fn read_file(
        &mut self,
        path: &Path,
        budget: &mut crate::runtimes::ReadBudget,
    ) -> std::io::Result<ReadBatch> {
        if path.extension().is_some_and(|s| s == "zst") {
            return Ok(ReadBatch {
                reset: false,
                events: Vec::new(),
                reason: Some("compressed transcript unsupported".into()),
                continuation: false,
                reconciliation_required: true,
            });
        }
        let mut file = File::open(path)?;
        let metadata = file.metadata()?;
        let identity = (metadata.dev(), metadata.ino());
        let stamp = (
            metadata.len(),
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        );
        let mut reset = self
            .identity
            .is_some_and(|old| old != identity || metadata.len() < self.cursor)
            || self
                .stamp
                .is_some_and(|old| old != stamp && stamp.0 <= old.0);
        if !reset && self.cursor > 0 && self.stamp != Some(stamp) {
            if self
                .verification
                .as_ref()
                .is_none_or(|(target, _, _)| *target != stamp)
            {
                self.verification = Some((stamp, 0, Sha256::new()));
            }
            if let Some((_, offset, digest)) = self.verification.as_mut() {
                file.seek(SeekFrom::Start(*offset))?;
                let mut chunk = [0; 8192];
                while *offset < self.cursor && budget.available() {
                    let take = chunk
                        .len()
                        .min(budget.remaining())
                        .min((self.cursor - *offset) as usize);
                    file.read_exact(&mut chunk[..take])?;
                    digest.update(&chunk[..take]);
                    *offset += take as u64;
                    budget.consume(take);
                }
                if *offset < self.cursor {
                    return Ok(ReadBatch {
                        reset: false,
                        events: Vec::new(),
                        reason: Some("transcript prefix verification pending".into()),
                        continuation: true,
                        reconciliation_required: true,
                    });
                }
                reset = digest.clone().finalize() != self.digest.clone().finalize();
            }
            self.verification = None;
        }
        if reset {
            self.offset = 0;
            self.cursor = 0;
            self.parser = Parser::new(&self.parser.session_id);
            self.pending.clear();
            self.skipping = false;
            self.loss = None;
            self.digest = Sha256::new();
            self.verification = None;
        }
        self.identity = Some(identity);
        self.stamp = Some(stamp);
        file.seek(SeekFrom::Start(self.cursor))?;
        let mut events = Vec::new();
        let mut reason = None;
        let mut parse_budget = 1024 * 1024;
        if budget.available()
            && self.pending.last() == Some(&b'\n')
            && !self.parser.reconciliation_required
        {
            parse_budget -= self.pending.len();
            events.extend(self.pending_events());
            self.pending.clear();
            self.offset = self.cursor;
        }
        let mut chunk = [0; 8192];
        while budget.available() && !self.parser.reconciliation_required {
            let length = chunk.len().min(budget.remaining());
            let count = file.read(&mut chunk[..length])?;
            if count == 0 {
                break;
            }
            budget.consume(count);
            let previous_cursor = self.cursor;
            for byte in &chunk[..count] {
                self.cursor += 1;
                if !self.skipping {
                    if self.pending.len() == 1024 * 1024 {
                        self.pending.clear();
                        self.skipping = true;
                        self.loss.get_or_insert("oversized transcript record");
                        reason = Some("oversized transcript record".into());
                    } else {
                        self.pending.push(*byte);
                    }
                }
                if *byte == b'\n' {
                    if !self.skipping && self.pending.len() > parse_budget {
                        break;
                    }
                    parse_budget -= self.pending.len();
                    if !self.skipping {
                        events.extend(self.pending_events());
                    }
                    self.pending.clear();
                    self.skipping = false;
                    self.offset = self.cursor;
                    if self.parser.reconciliation_required || !budget.available() {
                        break;
                    }
                }
            }
            self.digest
                .update(&chunk[..(self.cursor - previous_cursor) as usize]);
            file.seek(SeekFrom::Start(self.cursor))?;
            if self.pending.last() == Some(&b'\n') {
                break;
            }
        }
        if self.skipping {
            reason = Some("oversized transcript record".into());
        }
        if let Some(failure) = self.input_error() {
            reason = Some(failure.into());
        }
        if let Some(loss) = self.loss {
            reason = Some(loss.into());
        }
        Ok(ReadBatch {
            reset,
            events,
            reason,
            continuation: (self.cursor < metadata.len() || self.pending.last() == Some(&b'\n'))
                && !self.parser.reconciliation_required,
            reconciliation_required: reset
                || self.parser.reconciliation_required
                || self.loss.is_some(),
        })
    }
    pub(crate) fn input_error(&self) -> Option<&'static str> {
        if self.parser.session_mismatch {
            Some("transcript session evidence does not match")
        } else if let Some(loss) = self.loss {
            Some(loss)
        } else if self.parser.reconciliation_required {
            Some("transcript state bound reached; reconciliation required")
        } else {
            None
        }
    }
    pub fn context_tokens(&self, path: &Path) -> Option<u64> {
        session::ctx_tokens(&session::tail_records(path))
    }
}
