use super::{
    super::{TranscriptEvent, claude::usage::epoch},
    session::valid_id,
};
use crate::operations::hash;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
};

pub fn path(home: &Path, id: &str) -> Option<PathBuf> {
    if !valid_id(id) {
        return None;
    }
    let logs = home
        .join("antigravity-cli/brain")
        .join(id)
        .join(".system_generated/logs");
    ["transcript_full.jsonl", "transcript.jsonl"]
        .into_iter()
        .map(|name| logs.join(name))
        .find(|path| fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file()))
}

pub fn beside(database: &Path) -> Option<PathBuf> {
    path(
        database.ancestors().nth(3)?,
        database.file_stem()?.to_str()?,
    )
}

pub fn step(record: &Value) -> Option<u64> {
    record["type"].as_str()?;
    record["step_index"].as_u64()
}

fn prompt(content: &str) -> &str {
    let content = content.trim();
    let Some(body) = content.strip_prefix("<USER_REQUEST>") else {
        return content;
    };
    body.rsplit_once("</USER_REQUEST>")
        .map_or(body, |(body, _)| body)
        .trim()
}

pub(in crate::runtimes) fn opening(record: &Value) -> Option<&str> {
    (record["type"] == "USER_INPUT" && record["step_index"] == 0)
        .then(|| record["content"].as_str().map(prompt))?
}

pub(in crate::runtimes) fn with_request(record: &Value, text: &str) -> Value {
    let mut record = record.clone();
    record["content"] = json!(format!("<USER_REQUEST>\n{text}\n</USER_REQUEST>"));
    record
}

fn message(content: &str) -> (Option<&str>, &str) {
    let body = content
        .strip_prefix("The following is a <SYSTEM_MESSAGE>")
        .and_then(|rest| rest.split_once("\n<SYSTEM_MESSAGE>\n"))
        .map_or(content, |(_, body)| {
            body.rsplit_once("</SYSTEM_MESSAGE>")
                .map_or(body, |(body, _)| body)
        })
        .trim();
    let Some((header, text)) = body
        .strip_prefix("[Message] ")
        .and_then(|rest| rest.split_once("content="))
    else {
        return (None, body);
    };
    let sender = header
        .split_whitespace()
        .find_map(|field| field.strip_prefix("sender="));
    (sender, text.trim())
}

fn decoded(value: &Value) -> Value {
    value
        .as_str()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_else(|| value.clone())
}

fn title<'a>(name: &'a str, input: &'a Map<String, Value>) -> &'a str {
    let text = |value: &'a Value| {
        value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    const KEYS: [&str; 5] = [
        "toolSummary",
        "CommandLine",
        "AbsolutePath",
        "TargetFile",
        "Path",
    ];
    KEYS.iter()
        .find_map(|key| text(input.get(*key)?))
        .or_else(|| {
            let mut rest = input.iter().filter(|(key, _)| *key != "toolAction");
            rest.find_map(|(_, value)| text(value))
        })
        .unwrap_or(name)
}

fn category(name: &str) -> &'static str {
    match name {
        "run_command" => "shell",
        "read_file" => "read",
        "write_file" | "edit_file" => "edit",
        _ => "other",
    }
}

fn exit_code(text: &str) -> Option<i64> {
    let (report, _) = text.split_once("\nCommand output:").unwrap_or((text, ""));
    let (_, rest) = report.split_once("exited with code ")?;
    let end = rest
        .find(|ch: char| ch != '-' && !ch.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

fn outcome_status(outcome: &str, exit: Option<i64>) -> &'static str {
    let recorded = outcome == "finished" || outcome.starts_with("finished with result:");
    match exit {
        _ if outcome.starts_with("was cancel") => "interrupted",
        Some(0) => "ok",
        Some(_) => "error",
        None if recorded => "ok",
        None if outcome.starts_with("failed") => "error",
        None => "unconfirmed",
    }
}

fn background_task(event: &TranscriptEvent) -> Option<&str> {
    event.tool.as_ref()?["result"]["text"]
        .as_str()?
        .split_once("background task with task id: ")?
        .1
        .split_whitespace()
        .next()
}

fn finish(event: &mut TranscriptEvent, status: &str, text: Option<&str>, exit: Option<i64>) {
    if let Some(tool) = &mut event.tool {
        tool["status"] = json!(status);
        if let Some(text) = text {
            tool["result"]["text"] = json!(text);
        }
        tool["result"]["exit"] = json!(exit);
    }
}

fn same_task(left: &str, right: &str) -> bool {
    left == right || left.ends_with(&format!("/{right}")) || right.ends_with(&format!("/{left}"))
}

#[derive(Default, Deserialize, Serialize)]
struct State {
    settled: Option<u64>,
    ended: VecDeque<(String, u64)>,
    anchored: bool,
    model_step: Option<(u64, u64)>,
    inserted: Vec<u64>,
}

pub struct Parser {
    session: String,
    open: Vec<TranscriptEvent>,
    earlier: bool,
    state: State,
}

impl Parser {
    pub(crate) fn for_index(session: &str, pending: Vec<TranscriptEvent>) -> Self {
        Self {
            session: session.into(),
            open: pending,
            earlier: false,
            state: State::default(),
        }
    }

    pub(crate) fn checkpoint(&self) -> serde_json::Result<String> {
        serde_json::to_string(&self.state)
    }

    pub(crate) fn restore(&mut self, checkpoint: &str) -> serde_json::Result<()> {
        self.state = serde_json::from_str(checkpoint)?;
        Ok(())
    }

    pub(crate) fn replay_offset(&self, floor: u64) -> Option<u64> {
        let model = self.state.model_step.map(|(_, offset)| offset);
        let settled = self.state.settled.filter(|offset| *offset > 0);
        let ended = self.state.ended.iter().map(|(_, offset)| *offset);
        let offsets = ended.chain(model).chain(settled);
        offsets.filter(|offset| *offset >= floor).min()
    }

    pub fn feed(&mut self, record: &Value, offset: u64) -> (Vec<TranscriptEvent>, bool) {
        self.earlier = false;
        if offset == 0 {
            self.state.settled = Some(0);
            self.state.anchored = true;
        }
        let Some(step) = step(record) else {
            return (Vec::new(), false);
        };
        let kind = record["type"].as_str().unwrap_or_default();
        let content = record["content"].as_str().unwrap_or_default();
        if !matches!(kind, "PLANNER_RESPONSE" | "GENERIC") && !self.unanswered().is_empty() {
            self.state.inserted.push(step);
        }
        let events = match kind {
            "USER_INPUT" => self.said(record, &step.to_string(), "user", prompt(content)),
            "PLANNER_RESPONSE" => self.respond(record, step, offset),
            "GENERIC" if !self.state.anchored => return (Vec::new(), true),
            "GENERIC" => self.result(record, step),
            "SYSTEM_MESSAGE" => self.system(record, step, content, offset),
            "ERROR_MESSAGE" => {
                let text = record["error"].as_str().unwrap_or(content);
                self.said(record, &step.to_string(), "notice", text)
            }
            _ => Vec::new(),
        };
        for event in &events {
            self.open.retain(|open| open.id != event.id);
            if event
                .tool
                .as_ref()
                .is_some_and(|tool| tool["status"] == "running")
            {
                self.open.push(event.clone());
            }
        }
        let bounded =
            TranscriptEvent::bound_pending(&mut self.open, 128, 4 * 1024 * 1024, |event| {
                event.tool.as_ref().map_or(0, |tool| tool.to_string().len())
            });
        (events, bounded || self.earlier)
    }

    fn event(&self, record: &Value, key: &str, kind: &str, text: &str) -> TranscriptEvent {
        let mut id = hash(format!("{}\0{key}", self.session).as_bytes());
        id.truncate(32);
        TranscriptEvent {
            id,
            ts: epoch(&record["created_at"]).unwrap_or(0.0),
            kind: kind.into(),
            text: text.into(),
            truncated: false,
            model: None,
            tool: None,
            attachments: None,
        }
    }

    fn said(&self, record: &Value, key: &str, kind: &str, text: &str) -> Vec<TranscriptEvent> {
        if text.trim().is_empty() {
            return Vec::new();
        }
        vec![self.event(record, key, kind, text)]
    }

    fn tool(&self, record: &Value, call: &str, name: &str, input: Value) -> TranscriptEvent {
        let title = input
            .as_object()
            .map_or(name, |input| title(name, input))
            .to_owned();
        let mut event = self.event(record, &format!("tool:{call}"), "tool", "");
        event.tool = Some(
            json!({"call_id":call,"name":name,"category":category(name),"title":title,"input":input,"status":"running","result":{"text":null,"diff":null,"exit":null}}),
        );
        event
    }

    fn respond(&mut self, record: &Value, step: u64, offset: u64) -> Vec<TranscriptEvent> {
        self.open.retain(|event| background_task(event).is_some());
        self.state.anchored = true;
        self.state.model_step = Some((step, offset));
        self.state.inserted.clear();
        let mut events = Vec::new();
        for (field, kind) in [("thinking", "thinking"), ("content", "assistant")] {
            let text = record[field].as_str().unwrap_or_default().trim();
            events.extend(self.said(record, &format!("{step}:{field}"), kind, text));
        }
        if let Some(reply) = events.last_mut().filter(|event| event.kind == "assistant") {
            reply.model = record["model"].as_str().map(str::to_owned);
        }
        for (index, call) in record["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let input: Map<_, _> = call["args"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(key, value)| (key.clone(), decoded(value)))
                .collect();
            let name = call["name"].as_str().unwrap_or("tool");
            events.push(self.tool(record, &format!("{step}:{index}"), name, input.into()));
        }
        events
    }

    fn unanswered(&self) -> Vec<(u64, &TranscriptEvent)> {
        let Some((step, _)) = self.state.model_step else {
            return Vec::new();
        };
        self.open
            .iter()
            .filter(|event| {
                event
                    .tool
                    .as_ref()
                    .is_some_and(|tool| tool["result"]["text"].is_null())
            })
            .filter_map(|event| {
                let (model, index) = event.call_id()?.split_once(':')?;
                (model.parse() == Ok(step)).then_some((index.parse().ok()?, event))
            })
            .collect()
    }

    fn called(&self, step: u64) -> Option<TranscriptEvent> {
        let (model, _) = self.state.model_step?;
        let inserted = self.state.inserted.iter().filter(|at| **at < step).count();
        let index = step
            .checked_sub(model)
            .and_then(|gap| gap.checked_sub(1 + inserted as u64));
        let mut calls = self.unanswered().into_iter();
        let call = match index {
            Some(index) => calls.find(|(at, _)| *at == index),
            None => calls.next(),
        };
        call.map(|(_, event)| event.clone())
    }

    fn result(&mut self, record: &Value, step: u64) -> Vec<TranscriptEvent> {
        let mut event = self.called(step).unwrap_or_else(|| {
            let input = json!({"toolSummary":"Tool result"});
            self.tool(record, &step.to_string(), "tool", input)
        });
        let exit = record["exit_code"].as_i64();
        let status = match record["status"].as_str() {
            Some("RUNNING") => "running",
            Some("CANCELED" | "INTERRUPTED") => "interrupted",
            None | Some("DONE") if exit.is_none_or(|code| code == 0) => "ok",
            _ => "error",
        };
        let text = [&record["content"], &record["error"]]
            .into_iter()
            .filter_map(Value::as_str)
            .find(|text| !text.is_empty())
            .unwrap_or_default();
        finish(&mut event, status, Some(text), exit);
        let mut events = vec![event.clone()];
        if let Some(tool) = event.tool
            && (&tool["name"], &tool["input"]["Action"]) == (&json!("manage_task"), &json!("kill"))
            && status == "ok"
            && let Some(id) = tool["input"]["TaskId"].as_str()
            && let Some((_, offset)) = self.state.model_step
        {
            events.extend(self.ended(Some(id), offset, "interrupted", None, None));
        }
        events
    }

    fn ended(
        &mut self,
        task: Option<&str>,
        offset: u64,
        status: &str,
        text: Option<&str>,
        exit: Option<i64>,
    ) -> Vec<TranscriptEvent> {
        let mut events = self.open.clone();
        events.retain(|event| {
            background_task(event).is_some_and(|id| task.is_none_or(|task| same_task(id, task)))
        });
        for event in &mut events {
            finish(event, status, text, exit);
        }
        let State { settled, ended, .. } = &mut self.state;
        let Some(task) = task else {
            self.earlier = settled.replace(offset).is_none();
            ended.clear();
            return events;
        };
        if !ended.iter().any(|(id, _)| same_task(id, task)) {
            self.earlier = events.is_empty() && settled.is_none();
            ended.push_back((task.to_owned(), offset));
            if ended.len() > 256 {
                ended.pop_front();
            }
        }
        events
    }

    fn system(
        &mut self,
        record: &Value,
        step: u64,
        content: &str,
        offset: u64,
    ) -> Vec<TranscriptEvent> {
        let (sender, text) = message(content);
        let mut events = Vec::new();
        if sender == Some("system")
            && text.starts_with("[Notice] All your ")
            && text.contains("background tasks have been stopped")
        {
            events = self.ended(None, offset, "interrupted", None, None);
        } else if let Some(sender) = sender
            && let Some(outcome) = text.strip_prefix(&format!("Task id \"{sender}\" "))
        {
            let exit = exit_code(outcome);
            let status = outcome_status(outcome, exit);
            events = self.ended(Some(sender), offset, status, Some(outcome), exit);
        }
        events.extend(self.said(record, &step.to_string(), "notice", text));
        events
    }
}
