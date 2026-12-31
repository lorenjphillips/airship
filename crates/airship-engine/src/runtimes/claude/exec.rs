use super::{error, json_spaced, session, string, text, usage};
use crate::runtimes::{AdapterError, ExecEvent, sessions::TokenSplit};
use nix::sys::signal::Signal;
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Terminal {
    Completed,
    Failed,
    Cancelled,
    Incomplete,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Started,
    Progress,
    Succeeded,
    Failed,
}

#[derive(Debug, Serialize)]
pub struct Tool {
    pub call_id: String,
    pub name: Option<String>,
    pub phase: Phase,
}

pub struct Frame {
    pub event: ExecEvent,
    pub parent_tool_use_id: Option<String>,
    pub tools: Vec<Tool>,
    pub message_id: Option<String>,
    pub usage: Option<TokenSplit>,
    pub terminal: Option<Terminal>,
}

pub struct Stream<'a> {
    session_id: &'a str,
    terminal: Terminal,
    invalid: bool,
    cancel_requested: bool,
    messages: usage::TokenUsage,
    result_tokens: Option<u64>,
}

impl<'a> Stream<'a> {
    pub fn new(session_id: &'a str) -> Self {
        Self {
            session_id,
            terminal: Terminal::Incomplete,
            invalid: !session::valid_id(session_id),
            cancel_requested: false,
            messages: usage::TokenUsage::default(),
            result_tokens: None,
        }
    }

    pub fn request_cancel(&mut self) -> Option<Signal> {
        if self.cancel_requested || self.terminal == Terminal::Cancelled {
            return None;
        }
        self.cancel_requested = true;
        Some(Signal::SIGINT)
    }

    pub fn observe(&mut self, line: &str) -> Result<Option<Frame>, AdapterError> {
        if self.terminal == Terminal::Cancelled || line.trim().is_empty() {
            return Ok(None);
        }
        let observed = self.record(line);
        if observed.is_err() {
            self.invalid = true;
        }
        observed
    }

    fn record(&mut self, line: &str) -> Result<Option<Frame>, AdapterError> {
        let value: Value = serde_json::from_str(line)
            .map_err(|_| error("invalid_value", "Invalid Claude stream record"))?;
        let kind = value["type"]
            .as_str()
            .ok_or_else(|| error("invalid_value", "Missing Claude stream record type"))?;
        let frame = parse(&value, self.cancel_requested);
        let bound = frame.is_some() || value.get("session_id").is_some();
        if self.invalid || bound && value["session_id"] != self.session_id {
            return Err(error("invalid_value", "Claude stream session mismatch"));
        }
        if let Some(status) = frame.as_ref().and_then(|f| f.terminal) {
            if status == Terminal::Completed && value["subtype"] != "success" {
                return Err(error("invalid_value", "Missing Claude result subtype"));
            }
            self.terminal = status;
            self.result_tokens = total_tokens(&value["usage"]);
        } else if value["parent_tool_use_id"].is_null()
            && value["isReplay"] != true
            && (kind == "assistant" || kind == "system" && value["subtype"] == "init")
        {
            if self.terminal != Terminal::Incomplete {
                self.terminal = Terminal::Incomplete;
                self.messages = usage::TokenUsage::default();
                self.result_tokens = None;
            }
            self.messages.consume(&value);
        }
        Ok(frame)
    }

    pub fn turn_tokens(&self) -> Option<u64> {
        self.result_tokens.or_else(|| self.messages.tokens())
    }

    pub fn finish(self, exit: i32) -> Terminal {
        match exit {
            130 | 143 => Terminal::Cancelled,
            _ if self.cancel_requested || self.terminal == Terminal::Cancelled => {
                Terminal::Cancelled
            }
            _ if self.invalid => Terminal::Failed,
            0 => self.terminal,
            _ => Terminal::Failed,
        }
    }
}

fn total_tokens(usage: &Value) -> Option<u64> {
    if usage::has_tokens(usage) {
        session::usage_tokens(usage, true)
    } else {
        None
    }
}

fn tool(block: &Value) -> Option<Tool> {
    let (id, name, phase) = match string(&block["type"]) {
        "tool_use" => (&block["id"], &block["name"], Phase::Started),
        "tool_progress" => (&block["tool_use_id"], &block["tool_name"], Phase::Progress),
        "tool_result" => (
            &block["tool_use_id"],
            &Value::Null,
            if block.get("is_error").is_some_and(|v| v != false) {
                Phase::Failed
            } else {
                Phase::Succeeded
            },
        ),
        _ => return None,
    };
    Some(Tool {
        call_id: id.as_str().filter(|s| !s.is_empty())?.into(),
        name: name.as_str().map(String::from),
        phase,
    })
}

fn failure(value: &Value) -> String {
    [
        &value["error"]["message"],
        &value["error"],
        &value["message"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .find(|s| !s.trim().is_empty())
    .unwrap_or("Claude stream error")
    .into()
}

fn result(value: &Value, cancel_requested: bool) -> (Terminal, String) {
    let terminal = value.get("terminal_reason").map_or("completed", string);
    if matches!(terminal, "aborted_streaming" | "aborted_tools") {
        return (Terminal::Cancelled, terminal.into());
    }
    if cancel_requested {
        return (Terminal::Cancelled, "Claude turn cancelled".into());
    }
    if !value["error"].is_null() {
        return (Terminal::Failed, failure(value));
    }
    let result = string(&value["result"]);
    let subtype = value.get("subtype").map_or("success", string);
    let stop = &value["stop_reason"];
    let errors = text(&value["errors"]);
    let reason = if !errors.trim().is_empty() {
        errors.as_str()
    } else if subtype != "success" {
        subtype
    } else if terminal != "completed" {
        terminal
    } else if value["is_error"] == true {
        result
    } else if !value["api_error_status"].is_null() {
        "api_error"
    } else if !value["deferred_tool_use"].is_null() {
        "tool_deferred"
    } else if !stop.is_null() && stop != "end_turn" && stop != "stop_sequence" {
        string(stop)
    } else if (value["is_error"] == false
        || value.get("is_error").is_none() && value.get("subtype").is_none())
        && value
            .get("errors")
            .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
        && value
            .get("num_turns")
            .is_none_or(|n| n.as_u64().is_some_and(|n| n > 0))
        && value.get("permission_denials").is_none_or(Value::is_array)
        && !result.trim().is_empty()
    {
        return (Terminal::Completed, result.into());
    } else {
        ""
    };
    if reason.trim().is_empty() {
        return (Terminal::Failed, "Invalid Claude result".into());
    }
    (Terminal::Failed, reason.into())
}

fn parse(value: &Value, cancel_requested: bool) -> Option<Frame> {
    let kind = string(&value["type"]);
    let parent = value["parent_tool_use_id"].as_str();
    let message = &value["message"];
    let content = &message["content"];
    let mut tools = Vec::new();
    let mut terminal = None;
    let mut usage = &value["usage"];
    let (kind, body) = match kind {
        "system" if value["subtype"] == "init" => ("session", String::new()),
        "result" if parent.is_none() => {
            let (status, body) = result(value, cancel_requested);
            terminal = Some(status);
            (
                if status == Terminal::Completed {
                    "done"
                } else {
                    "error"
                },
                body,
            )
        }
        "error" if parent.is_none() => {
            terminal = Some(Terminal::Failed);
            ("error", failure(value))
        }
        "tool_progress" => {
            tools.push(tool(value)?);
            ("tool", String::new())
        }
        "assistant" | "user" if value["isReplay"] != true => {
            let assistant = kind == "assistant";
            if assistant && message["usage"].is_object() {
                usage = &message["usage"];
            }
            let block_type = if assistant { "tool_use" } else { "tool_result" };
            let mut has_tool = false;
            for block in content.as_array().into_iter().flatten() {
                if block["type"] == block_type {
                    has_tool = true;
                    tools.extend(tool(block));
                }
            }
            let body = (assistant && parent.is_none())
                .then(|| session::assistant_text(content))
                .flatten()
                .unwrap_or_default();
            if assistant && parent.is_none() && !value["error"].is_null() {
                ("error", failure(value))
            } else if !body.trim().is_empty() {
                ("message", body)
            } else if has_tool {
                ("tool", String::new())
            } else if usage::has_tokens(usage) {
                ("tokens", String::new())
            } else {
                return None;
            }
        }
        _ if usage::has_tokens(usage) => ("tokens", String::new()),
        _ => return None,
    };
    let denials = &value["permission_denials"];
    let (kind, body, outcome) =
        if value["type"] == "result" && denials.as_array().is_some_and(|a| !a.is_empty()) {
            ("denied", json_spaced(denials), Some((kind, body)))
        } else {
            (kind, body, None)
        };
    let mut split = total_tokens(usage).map(|total| usage::split(usage, total));
    if let Some(split) = &mut split
        && value["type"] != "assistant"
    {
        split.requests = None;
        split.cold_requests = None;
    }
    Some(Frame {
        event: ExecEvent {
            session_id: value["session_id"].as_str().map(String::from),
            kind: kind.into(),
            text: body,
            tokens: split.and_then(|_| session::usage_tokens(usage, false)),
            outcome,
        },
        parent_tool_use_id: parent.map(String::from),
        tools,
        message_id: message["id"].as_str().map(String::from),
        usage: split,
        terminal,
    })
}

pub(super) fn parse_line(line: &str) -> Option<ExecEvent> {
    let mut frame = parse(&serde_json::from_str(line).ok()?, false)?;
    if frame.event.kind == "tool" && !frame.tools.is_empty() {
        frame.event.text = serde_json::to_string(&frame.tools).ok()?;
    }
    Some(frame.event)
}
