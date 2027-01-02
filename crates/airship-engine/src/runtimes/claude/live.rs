use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

use super::{string, transcript::Parser};
use crate::delivery::transcript::{Snapshot, bound};

pub const TOOL_LIMIT: usize = 32;
pub const IDLE_LIMIT: Duration = Duration::from_secs(60);
const KEY_LIMIT: usize = 256;
const SEEN_LIMIT: usize = 256;

pub fn starts(event: &str) -> bool {
    event == "PreToolUse"
}

pub fn ends(event: &str) -> bool {
    matches!(event, "Stop" | "StopFailure" | "PreCompact" | "SessionEnd")
}

pub struct Overlay {
    session: String,
    tools: Vec<(Instant, Value)>,
    seen: VecDeque<String>,
}

fn key(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|key| !key.is_empty() && key.len() <= KEY_LIMIT)
}

impl Overlay {
    pub fn new(session: &str) -> Self {
        Self {
            session: session.into(),
            tools: Vec::new(),
            seen: VecDeque::new(),
        }
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn start(&mut self, payload: &Value, now: Instant) {
        let (Some(call), Some(name)) = (key(&payload["tool_use_id"]), key(&payload["tool_name"]))
        else {
            return;
        };
        if !payload["agent_id"].is_null() {
            return;
        }
        let record = json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":call,"name":name,"input":payload["tool_input"]}
        ]}});
        let Some(mut event) = Parser::for_transcript(&self.session).feed(&record, 0).pop() else {
            return;
        };
        event.ts = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        if self.seen.contains(&event.id) {
            return;
        }
        let Ok(mut event) = serde_json::to_value(event) else {
            return;
        };
        event["tool"]["result"]["diff"] = Value::Null;
        bound(&mut event, false);
        self.tools.retain(|(_, open)| open["id"] != event["id"]);
        if self.tools.len() >= TOOL_LIMIT {
            self.tools.remove(0);
        }
        self.tools.push((now, event));
    }

    pub fn commit(&mut self, read: &Snapshot) {
        let stopped = read.events.iter().rfind(|event| {
            event["kind"] == "notice" && string(&event["text"]).starts_with("[Request interrupted")
        });
        let stopped = stopped.and_then(|event| event["ts"].as_f64());
        self.tools.retain(|(_, open)| {
            let started = open["ts"].as_f64();
            !read.offsets.contains_key(string(&open["id"]))
                && started >= read.since
                && started >= stopped
        });
        let mut rows: Vec<_> = read.offsets.iter().map(|(id, at)| (at, id)).collect();
        rows.sort_unstable();
        for (_, id) in rows.iter().skip(rows.len().saturating_sub(SEEN_LIMIT)) {
            if !self.seen.contains(id) {
                self.seen.push_back((*id).clone());
            }
        }
        let extra = self.seen.len().saturating_sub(SEEN_LIMIT);
        self.seen.drain(..extra);
    }

    pub fn end(&mut self) {
        self.tools.clear();
    }

    pub fn shown(&mut self, now: Instant) -> Value {
        self.tools
            .retain(|(at, _)| now.duration_since(*at) < IDLE_LIMIT);
        json!({"tools":self.tools.iter().map(|(_, tool)| tool).collect::<Vec<_>>()})
    }
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
