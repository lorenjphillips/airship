use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{RolloutState, digest, text, timestamp};
use crate::runtimes::TranscriptEvent;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const READ_LIMIT: usize = 1048576;
pub const RETAIN_LIMIT: usize = 4 * 1048576;
pub const EVENT_LIMIT: usize = 1024;
pub const CALL_LIMIT: usize = 128;

#[derive(Clone, Debug, Serialize)]
pub struct Batch {
    pub reset: bool,
    pub events: Vec<TranscriptEvent>,
    pub offset: u64,
    pub bytes_read: usize,
    pub pending: bool,
    pub reconcile: bool,
    pub diagnostics: Vec<String>,
}

pub struct Parser {
    sid: String,
    full: bool,
    events: VecDeque<TranscriptEvent>,
    calls: BTreeMap<String, TranscriptEvent>,
    retained_bytes: usize,
    pub state: RolloutState,
    pub usage: super::usage::Snapshot,
    pub reconcile: bool,
    pub history_seen: bool,
}
impl Parser {
    pub fn new(sid: &str) -> Self {
        Self {
            sid: sid.into(),
            full: false,
            events: VecDeque::new(),
            calls: BTreeMap::new(),
            retained_bytes: 0,
            state: RolloutState::default(),
            usage: super::usage::Snapshot::default(),
            reconcile: false,
            history_seen: false,
        }
    }
    pub fn for_transcript(sid: &str) -> Self {
        Self {
            full: true,
            ..Self::new(sid)
        }
    }
    pub(crate) fn for_index(session: &str, pending: Vec<TranscriptEvent>) -> Self {
        let mut parser = Self::for_transcript(session);
        parser.state.session_id = Some(session.into());
        for event in pending {
            if let Some(id) = event
                .tool
                .as_ref()
                .and_then(|tool| tool["call_id"].as_str())
            {
                parser.calls.insert(id.into(), event);
            }
        }
        parser
    }
    pub(crate) fn index_checkpoint(&mut self) -> bool {
        self.events.clear();
        self.retained_bytes = 0;
        let bounded = self.reconcile;
        self.reconcile = false;
        bounded
    }
    pub fn snapshot(&self) -> Vec<TranscriptEvent> {
        self.events.iter().cloned().collect()
    }
    pub fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }
    pub fn call_count(&self) -> usize {
        self.calls.len()
    }
    fn event(&self, record: &Value, key: &str, kind: &str, value: String) -> TranscriptEvent {
        TranscriptEvent {
            id: digest(&format!("{}\0{key}", self.sid))[..32].into(),
            ts: timestamp(&record["timestamp"]),
            kind: kind.into(),
            text: value,
            truncated: false,
            model: None,
            tool: None,
        }
    }
    fn retain(&mut self, mut event: TranscriptEvent) -> TranscriptEvent {
        if !self.full {
            bound_event(&mut event);
        }
        if let Some(i) = self.events.iter().position(|e| e.id == event.id) {
            if let Some(old) = self.events.remove(i) {
                self.retained_bytes = self.retained_bytes.saturating_sub(event_size(&old));
            }
            self.events.insert(i, event.clone());
        } else {
            self.events.push_back(event.clone());
        }
        self.retained_bytes += event_size(&event);
        while !self.full && (self.events.len() > EVENT_LIMIT || self.retained_bytes > RETAIN_LIMIT)
        {
            if let Some(old) = self.events.pop_front() {
                self.retained_bytes = self.retained_bytes.saturating_sub(event_size(&old));
                self.calls.retain(|_, v| v.id != old.id);
                self.reconcile = true;
            } else {
                break;
            }
        }
        event
    }
    pub fn feed(&mut self, record: &Value, offset: u64) -> Vec<TranscriptEvent> {
        let Some(p) = record.get("payload").filter(|p| p.is_object()) else {
            return Vec::new();
        };
        let outer = record["type"].as_str().unwrap_or_default();
        let typ = p["type"].as_str().unwrap_or_default();
        self.usage.observe(record, &self.sid);
        if outer == "session_meta" {
            if p["id"].as_str() != Some(self.sid.as_str()) {
                self.reconcile = true;
                self.state = RolloutState::default();
                self.usage = super::usage::Snapshot::default();
                self.calls.clear();
                return Vec::new();
            }
            self.state.session_id = Some(self.sid.clone());
            self.state.provider = p["model_provider"].as_str().map(String::from);
        }
        if self.state.session_id.is_none() && outer != "session_meta" {
            return Vec::new();
        }
        self.history_seen |= outer != "session_meta";
        if outer == "turn_context" {
            if let Some(provider) = p["model_provider"].as_str() {
                self.state.provider = Some(provider.into());
            }
            self.state.model = p["model"].as_str().map(String::from);
            self.state.window = p["model_context_window"].as_u64().filter(|n| *n > 0);
        }
        if outer == "event_msg" {
            match typ {
                "task_started" => {
                    self.state.turn_active = Some(true);
                    self.state.started = Some(timestamp(&record["timestamp"]));
                    self.state.completed = None;
                }
                "task_complete" | "turn_aborted" => {
                    self.state.turn_active = Some(false);
                    self.state.completed = Some(timestamp(&record["timestamp"]) as i64);
                }
                "token_count" => {
                    self.state.ctx_tokens = p["info"]["last_token_usage"]["input_tokens"]
                        .as_u64()
                        .or(self.state.ctx_tokens);
                    self.state.window = p["info"]["model_context_window"]
                        .as_u64()
                        .filter(|n| *n > 0)
                        .or(self.state.window);
                }
                _ => (),
            }
            let message = p["message"]
                .as_str()
                .filter(|_| typ == "agent_message")
                .or(p["last_agent_message"].as_str());
            if let Some(message) = message.filter(|s| !s.is_empty()) {
                self.state.last_message = cap(message, 16384).0;
            }
        }
        let key = p["id"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| offset.to_string());
        let mut event = match outer {
            "session_meta" => {
                self.event(record, "session_start", "notice", "Session started.".into())
            }
            "compacted" => self.event(
                record,
                &key,
                "notice",
                p["message"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Conversation compacted.")
                    .into(),
            ),
            "event_msg" => {
                let fallback = match typ {
                    "context_compacted" => "Conversation compacted.",
                    "turn_aborted" => "Turn interrupted.",
                    "error" => "Request failed.",
                    "warning" => "Runtime warning.",
                    _ => return Vec::new(),
                };
                let value = text(&p["message"]);
                let value = if value.trim().is_empty() {
                    text(&p["reason"])
                } else {
                    value
                };
                self.event(
                    record,
                    &key,
                    "notice",
                    if value.trim().is_empty() || value.trim() == typ {
                        fallback.into()
                    } else {
                        value.trim().into()
                    },
                )
            }
            "response_item" => match typ {
                "message" if [Some("user"), Some("assistant")].contains(&p["role"].as_str()) => {
                    let role = p["role"].as_str().unwrap_or_default();
                    let mut event = self.event(record, &key, role, text(&p["content"]));
                    if role == "assistant" {
                        event.model = self.state.model.clone();
                        self.state.last_message = cap(&event.text, 16384).0;
                    }
                    event
                }
                "reasoning" => {
                    let value = text(&p["summary"]);
                    let value = if value.is_empty() {
                        text(&p["content"])
                    } else {
                        value
                    };
                    if value.is_empty() {
                        return Vec::new();
                    }
                    self.event(record, &key, "thinking", value)
                }
                "function_call" | "custom_tool_call" | "local_shell_call" => {
                    let id = p["call_id"].as_str().unwrap_or(&key);
                    let name = p["name"].as_str().unwrap_or(if typ == "local_shell_call" {
                        "shell"
                    } else {
                        "tool"
                    });
                    let raw = p
                        .get("arguments")
                        .or_else(|| p.get("input"))
                        .or_else(|| p.get("action"))
                        .unwrap_or(&Value::Null);
                    let args = input(raw);
                    let (category, title) = tool(name, &args);
                    let diff = if category == "edit" {
                        patch(
                            args.get("patch")
                                .or_else(|| args.get("input"))
                                .unwrap_or(raw)
                                .as_str()
                                .unwrap_or_default(),
                        )
                    } else {
                        None
                    };
                    let mut event =
                        self.event(record, &format!("tool:{id}"), "tool", String::new());
                    event.tool = Some(
                        json!({"call_id":id,"name":name,"category":category,"title":title,"input":args,"status":"running","result":{"text":null,"diff":diff,"exit":null}}),
                    );
                    if !self.full {
                        bound_event(&mut event);
                    }
                    if self.calls.len() >= CALL_LIMIT && !self.calls.contains_key(id) {
                        self.calls.clear();
                        self.reconcile = true;
                    }
                    self.calls.insert(id.into(), event.clone());
                    if self.calls.values().map(event_size).sum::<usize>() > READ_LIMIT {
                        self.calls.clear();
                        self.reconcile = true;
                    }
                    event
                }
                "function_call_output" | "custom_tool_call_output" | "local_shell_call_output" => {
                    let id = p["call_id"]
                        .as_str()
                        .or(p["id"].as_str())
                        .unwrap_or_default();
                    let Some(mut event) = self.calls.get(id).cloned() else {
                        self.reconcile = true;
                        return Vec::new();
                    };
                    let raw = &p["output"];
                    let output = input(raw);
                    let exit = output["exit_code"]
                        .as_i64()
                        .or(output["metadata"]["exit_code"].as_i64())
                        .or_else(|| {
                            let s = raw.as_str()?;
                            ["Process exited with code", "Exit code:"]
                                .iter()
                                .find_map(|p| {
                                    s.split_once(p).and_then(|(_, s)| {
                                        s.split_whitespace().next()?.parse::<i64>().ok()
                                    })
                                })
                        });
                    let failed = output
                        .get("error")
                        .is_some_and(|v| !v.is_null() && v != false)
                        || output["success"] == false
                        || p["status"] == "failed"
                        || raw.as_str().is_some_and(|s| {
                            s.trim_start().to_lowercase().starts_with("error:")
                                || s.trim_start().to_lowercase().starts_with("failed to ")
                        });
                    if let Some(tool) = event.tool.as_mut() {
                        tool["status"] = json!(if failed || exit.is_some_and(|n| n != 0) {
                            "error"
                        } else {
                            "ok"
                        });
                        tool["result"]["text"] = json!(text(output.get("output").unwrap_or(raw)));
                        tool["result"]["exit"] = json!(exit);
                    }
                    self.calls.remove(id);
                    event
                }
                _ => return Vec::new(),
            },
            _ => return Vec::new(),
        };
        if !self.full && event.text.len() > 16384 {
            event.truncated = true;
        }
        vec![self.retain(event)]
    }
}
fn input(value: &Value) -> Value {
    if value.is_object() {
        return value.clone();
    }
    if let Some(s) = value.as_str() {
        if let Ok(value) = serde_json::from_str::<Value>(s) {
            return if value.is_object() {
                value
            } else {
                json!({"value":value})
            };
        }
        return json!({"input":s});
    }
    json!({})
}
fn tool(name: &str, args: &Value) -> (&'static str, String) {
    let short = name.rsplit('.').next().unwrap_or(name);
    let field = |key| args.get(key).map(text).unwrap_or_else(|| name.into());
    match short {
        "exec_command" | "shell" | "shell_command" | "write_stdin" => {
            let value = args
                .get("cmd")
                .or_else(|| args.get("command"))
                .or_else(|| args.get("chars"));
            (
                "shell",
                value
                    .map(|v| {
                        if let Some(a) = v.as_array() {
                            a.iter().map(text).collect::<Vec<_>>().join(" ")
                        } else {
                            text(v)
                        }
                    })
                    .unwrap_or_else(|| name.into()),
            )
        }
        "apply_patch" => ("edit", "Apply patch".into()),
        "read_file" | "list_directory" => ("read", field("path")),
        "rg" | "grep" | "find_files" => ("search", field("pattern")),
        "spawn_agent" | "wait_agent" | "send_message" => ("task", field("message")),
        "update_plan" => ("plan", name.into()),
        _ if name == "web" || name == "web.run" => ("web", field("query")),
        _ => ("other", name.into()),
    }
}
fn patch(value: &str) -> Option<String> {
    let mut files = String::new();
    let mut old = String::new();
    let mut new = String::new();
    let mut chunk: Vec<&str> = Vec::new();
    let mut hunks = String::new();
    let mut old_line = 1;
    let mut new_line = 1;
    fn flush(
        chunk: &mut Vec<&str>,
        hunks: &mut String,
        old_line: &mut usize,
        new_line: &mut usize,
    ) {
        if chunk.is_empty() {
            return;
        }
        let a = chunk.iter().filter(|s| !s.starts_with('+')).count();
        let b = chunk.iter().filter(|s| !s.starts_with('-')).count();
        hunks.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            if a == 0 { 0 } else { *old_line },
            a,
            if b == 0 { 0 } else { *new_line },
            b
        ));
        for line in chunk.drain(..) {
            hunks.push_str(line);
            hunks.push('\n');
        }
        *old_line += a;
        *new_line += b;
    }
    for line in value.lines() {
        if let Some((op, path)) = ["Update", "Add", "Delete"].iter().find_map(|op| {
            line.strip_prefix(&format!("*** {op} File: "))
                .map(|path| (*op, path))
        }) {
            flush(&mut chunk, &mut hunks, &mut old_line, &mut new_line);
            if !old.is_empty() {
                files.push_str(&format!("--- {old}\n+++ {new}\n{hunks}"));
            }
            hunks.clear();
            old_line = 1;
            new_line = 1;
            old = if op == "Add" {
                "/dev/null".into()
            } else {
                format!("a/{path}")
            };
            new = if op == "Delete" {
                "/dev/null".into()
            } else {
                format!("b/{path}")
            };
        } else if let Some(path) = line.strip_prefix("*** Move to: ") {
            new = format!("b/{path}");
        } else if line.starts_with("@@") {
            flush(&mut chunk, &mut hunks, &mut old_line, &mut new_line);
        } else if !old.is_empty() && line.starts_with([' ', '+', '-']) {
            chunk.push(line);
        }
    }
    flush(&mut chunk, &mut hunks, &mut old_line, &mut new_line);
    if !old.is_empty() {
        files.push_str(&format!("--- {old}\n+++ {new}\n{hunks}"));
    }
    (!files.is_empty()).then_some(files)
}
fn cap(value: &str, limit: usize) -> (String, bool) {
    let mut end = value.len().min(limit);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    (value[..end].into(), end < value.len())
}
fn bound_event(event: &mut TranscriptEvent) {
    let (value, truncated) = cap(&event.text, 16384);
    event.text = value;
    event.truncated |= truncated;
    if let Some(tool) = event.tool.as_mut() {
        if let Some(title) = tool["title"].as_str() {
            let (s, t) = cap(title.lines().next().unwrap_or_default(), 1024);
            tool["title"] = json!(s);
            event.truncated |= t;
        }
        let raw = tool["input"].to_string();
        if raw.len() > 16384 {
            tool["input"] = json!({"preview":cap(&raw,8000).0});
            event.truncated = true;
        }
        for (key, limit) in [("text", 16384), ("diff", 65536)] {
            if let Some(value) = tool["result"][key].as_str() {
                let (s, t) = cap(value, limit);
                tool["result"][key] = json!(s);
                event.truncated |= t;
            }
        }
    }
}
fn event_size(event: &TranscriptEvent) -> usize {
    serde_json::to_vec(event)
        .map(|v| v.len())
        .unwrap_or(RETAIN_LIMIT)
}

#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_ns: i64,
    ctime: i64,
    ctime_ns: i64,
}
impl From<&Metadata> for Stamp {
    fn from(m: &Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            size: m.len(),
            mtime: m.mtime(),
            mtime_ns: m.mtime_nsec(),
            ctime: m.ctime(),
            ctime_ns: m.ctime_nsec(),
        }
    }
}
#[derive(Clone, PartialEq, Eq)]
pub struct DecodedSource {
    path: PathBuf,
    session_id: String,
    stamp: Stamp,
}
impl DecodedSource {
    pub fn new(path: &Path, session_id: &str) -> std::io::Result<Self> {
        let path = path.canonicalize()?;
        let stamp = Stamp::from(&path.metadata()?);
        Ok(Self {
            path,
            session_id: session_id.into(),
            stamp,
        })
    }
}

pub struct Reader {
    pub parser: Parser,
    path: Option<PathBuf>,
    stamp: Option<Stamp>,
    cursor: u64,
    offset: u64,
    partial: Vec<u8>,
    skipping: bool,
    digest: Sha256,
    verification: Option<(Stamp, u64, Sha256)>,
    decoded: Option<DecodedSource>,
    compressed_notice: bool,
    current: bool,
}
impl Reader {
    pub fn new(sid: &str) -> Self {
        Self {
            parser: Parser::new(sid),
            path: None,
            stamp: None,
            cursor: 0,
            offset: 0,
            partial: Vec::new(),
            skipping: false,
            digest: Sha256::new(),
            verification: None,
            decoded: None,
            compressed_notice: false,
            current: false,
        }
    }
    fn consume(&mut self, bytes: &[u8], batch: &mut Batch) {
        self.digest.update(bytes);
        for byte in bytes {
            self.cursor += 1;
            if *byte == b'\n' {
                if !self.skipping {
                    match serde_json::from_slice::<Value>(&self.partial) {
                        Ok(value) => batch.events.extend(self.parser.feed(&value, self.offset)),
                        Err(_) => {
                            self.parser.reconcile = true;
                            if batch.diagnostics.len() < 16 {
                                batch
                                    .diagnostics
                                    .push(format!("invalid rollout record at {}", self.offset));
                            }
                        }
                    }
                }
                self.partial.clear();
                self.skipping = false;
                self.offset = self.cursor;
            } else if !self.skipping {
                if self.partial.len() == READ_LIMIT {
                    self.partial.clear();
                    self.skipping = true;
                    self.parser.reconcile = true;
                    batch.reconcile = true;
                    if batch.diagnostics.len() < 16 {
                        batch.diagnostics.push(format!(
                            "oversized rollout record skipped at {}",
                            self.offset
                        ));
                    }
                } else {
                    self.partial.push(*byte);
                }
            }
        }
    }
    pub fn read_decoded(&mut self, source: &DecodedSource, stream: &mut impl Read) -> Batch {
        let reset = self.decoded.as_ref() != Some(source);
        if reset {
            *self = Self::new(&source.session_id);
            self.decoded = Some(source.clone());
        }
        self.current = false;
        let mut batch = Batch {
            reset,
            events: Vec::new(),
            offset: self.offset,
            bytes_read: 0,
            pending: true,
            reconcile: false,
            diagnostics: Vec::new(),
        };
        if !source
            .path
            .metadata()
            .is_ok_and(|m| Stamp::from(&m) == source.stamp)
        {
            self.parser.reconcile = true;
            batch.reconcile = true;
            batch
                .diagnostics
                .push("decoded rollout source changed".into());
            return batch;
        }
        let started = Instant::now();
        let mut chunk = [0u8; 8192];
        while batch.bytes_read < READ_LIMIT && started.elapsed() < Duration::from_millis(10) {
            let take = chunk.len().min(READ_LIMIT - batch.bytes_read);
            match stream.read(&mut chunk[..take]) {
                Ok(0) => {
                    batch.pending = false;
                    self.path = Some(source.path.clone());
                    self.stamp = Some(source.stamp.clone());
                    self.current = source
                        .path
                        .metadata()
                        .is_ok_and(|m| Stamp::from(&m) == source.stamp);
                    break;
                }
                Ok(n) => {
                    batch.bytes_read += n;
                    self.consume(&chunk[..n], &mut batch);
                }
                Err(error) => {
                    self.parser.reconcile = true;
                    batch.reconcile = true;
                    batch
                        .diagnostics
                        .push(format!("compressed rollout unavailable: {}", error.kind()));
                    break;
                }
            }
        }
        batch.offset = self.offset;
        batch.reconcile |= self.parser.reconcile || self.parser.usage.reconcile;
        batch
    }
    pub fn matches(&self, selection: &super::session::Selection) -> bool {
        self.current
            && self
                .decoded
                .as_ref()
                .is_none_or(|source| source.session_id == selection.session_id)
            && !self.parser.reconcile
            && self.partial.is_empty()
            && self.path.as_deref() == Some(selection.path.as_path())
            && self.stamp.as_ref().is_some_and(|stamp| {
                stamp.dev == selection.file.device && stamp.ino == selection.file.inode
            })
            && selection.path.metadata().is_ok_and(|meta| {
                self.stamp
                    .as_ref()
                    .is_some_and(|stamp| *stamp == Stamp::from(&meta))
            })
    }
    pub fn buffered_bytes(&self) -> usize {
        self.partial.len()
    }
    pub fn read(&mut self, path: &Path) -> Batch {
        self.read_with_budget(path, &mut crate::runtimes::ReadBudget::default())
    }
    pub fn read_with_budget(
        &mut self,
        path: &Path,
        budget: &mut crate::runtimes::ReadBudget,
    ) -> Batch {
        let decoded_reset = self.decoded.is_some();
        if decoded_reset {
            *self = Self::new(&self.parser.sid);
        }
        let mut batch = Batch {
            reset: false,
            events: Vec::new(),
            offset: self.offset,
            bytes_read: 0,
            pending: false,
            reconcile: false,
            diagnostics: Vec::new(),
        };
        if path.extension().is_some_and(|s| s == "zst") {
            self.current = false;
            if !self.compressed_notice {
                self.compressed_notice = true;
                let event = self.parser.event(
                    &Value::Null,
                    "compressed",
                    "notice",
                    "Compressed history unavailable: install zstd to read this session.".into(),
                );
                batch.events.push(event);
            }
            return batch;
        }
        self.current = false;
        let result = (|| -> std::io::Result<()> {
            let mut file = File::open(path)?;
            let stamp = Stamp::from(&file.metadata()?);
            let mut reset = decoded_reset
                || self.stamp.as_ref().is_some_and(|old| {
                    old.dev != stamp.dev
                        || old.ino != stamp.ino
                        || stamp.size < self.cursor
                        || old != &stamp && stamp.size <= old.size
                })
                || self.path.as_deref().is_some_and(|p| p != path);
            if !reset && self.cursor > 0 && self.stamp.as_ref() != Some(&stamp) {
                if self
                    .verification
                    .as_ref()
                    .is_none_or(|(target, _, _)| target != &stamp)
                {
                    self.verification = Some((stamp.clone(), 0, Sha256::new()));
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
                        batch.bytes_read += take;
                        budget.consume(take);
                    }
                    if *offset < self.cursor {
                        batch.pending = true;
                        batch.reconcile = true;
                        return Ok(());
                    }
                    reset = digest.clone().finalize() != self.digest.clone().finalize();
                }
                self.verification = None;
            }
            if reset {
                self.parser = Parser::new(&self.parser.sid);
                self.cursor = 0;
                self.offset = 0;
                self.partial.clear();
                self.digest = Sha256::new();
                self.verification = None;
                self.skipping = false;
                batch.reset = true;
                batch.reconcile = true;
            }
            self.path = Some(path.into());
            self.stamp = Some(stamp.clone());
            file.seek(SeekFrom::Start(self.cursor))?;
            let mut chunk = [0u8; 8192];
            while self.cursor < stamp.size && budget.available() {
                let take = chunk
                    .len()
                    .min(budget.remaining())
                    .min((stamp.size - self.cursor) as usize);
                let n = file.read(&mut chunk[..take])?;
                if n == 0 {
                    break;
                }
                batch.bytes_read += n;
                budget.consume(n);
                self.consume(&chunk[..n], &mut batch);
            }
            self.current = self.cursor == stamp.size && Stamp::from(&file.metadata()?) == stamp;
            if !self.current && self.cursor == stamp.size {
                batch.reconcile = true;
                batch.diagnostics.push("rollout changed during read".into());
            }
            batch.pending = self.cursor < stamp.size;
            Ok(())
        })();
        if let Err(error) = result {
            batch.reconcile = true;
            batch
                .diagnostics
                .push(format!("rollout unavailable: {}", error.kind()));
        }
        batch.offset = self.offset;
        batch.reconcile |= self.parser.reconcile || self.parser.usage.reconcile;
        batch
    }
}
