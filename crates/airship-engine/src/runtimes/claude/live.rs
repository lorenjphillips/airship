use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

use super::{string, transcript::Parser};
use crate::delivery::transcript::bound;

pub const TOOL_LIMIT: usize = 32;
pub const REPLY_LIMIT: usize = 64 * 1024;
pub const IDLE_LIMIT: Duration = Duration::from_secs(60);
const LATE: Duration = Duration::from_secs(2);
const KEY_LIMIT: usize = 256;
const SEEN_LIMIT: usize = 256;
const ROW_LIMIT: usize = 8;
const EARLY_LIMIT: usize = 8;

pub fn starts(event: &str) -> bool {
    matches!(event, "PreToolUse" | "MessageDisplay")
}

pub fn ends(event: &str) -> bool {
    matches!(event, "Stop" | "StopFailure" | "SessionEnd")
}

struct Reply {
    message: String,
    next: u64,
    early: BTreeMap<u64, String>,
    text: String,
    truncated: bool,
    at: Instant,
}

pub struct Overlay {
    session: String,
    tools: Vec<(Instant, Value)>,
    reply: Option<Reply>,
    rows: VecDeque<String>,
    seen: VecDeque<String>,
    ended: Option<(String, Instant)>,
}

fn key(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|key| !key.is_empty() && key.len() <= KEY_LIMIT)
}

fn keep_end(text: &mut String) -> bool {
    if text.len() <= REPLY_LIMIT {
        return false;
    }
    let mut cut = text.len() - REPLY_LIMIT;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    text.drain(..cut);
    true
}

impl Overlay {
    pub fn new(session: &str) -> Self {
        Self {
            session: session.into(),
            tools: Vec::new(),
            reply: None,
            rows: VecDeque::new(),
            seen: VecDeque::new(),
            ended: None,
        }
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn update(&mut self, event: &str, payload: &Value, now: Instant) {
        let late = self.ended.as_ref().is_some_and(|(prompt, at)| {
            string(&payload["prompt_id"]) == prompt && now.duration_since(*at) < LATE
        });
        if late || !payload["agent_id"].is_null() {
            return;
        }
        match event {
            "PreToolUse" => self.start(payload, now),
            "MessageDisplay" => self.display(payload, now),
            _ => {}
        }
    }

    fn start(&mut self, payload: &Value, now: Instant) {
        let (Some(call), Some(name)) = (key(&payload["tool_use_id"]), key(&payload["tool_name"]))
        else {
            return;
        };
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

    fn display(&mut self, payload: &Value, now: Instant) {
        let (Some(message), Some(index), Some(delta)) = (
            key(&payload["message_id"]),
            payload["index"].as_u64(),
            payload["delta"].as_str(),
        ) else {
            return;
        };
        if index == 0 && self.reply.as_ref().is_none_or(|r| r.message != message) {
            self.reply = Some(Reply {
                message: message.into(),
                next: 0,
                early: BTreeMap::new(),
                text: String::new(),
                truncated: false,
                at: now,
            });
        }
        let Some(reply) = self.reply.as_mut().filter(|r| r.message == message) else {
            return;
        };
        if index < reply.next || index > reply.next && reply.early.len() >= EARLY_LIMIT {
            return;
        }
        reply.at = now;
        reply.early.insert(index, delta.into());
        while let Some(delta) = reply.early.remove(&reply.next) {
            reply.text.push_str(&delta);
            reply.next += 1;
        }
        self.settle();
        if let Some(reply) = &mut self.reply {
            reply.truncated |= keep_end(&mut reply.text);
        }
    }

    fn settle(&mut self) {
        let Some(reply) = &mut self.reply else {
            return;
        };
        self.rows.retain_mut(|row| {
            let shown = reply.text.trim();
            if shown.is_empty() {
                return true;
            }
            if let Some(rest) = reply.text.trim_start().strip_prefix(row.as_str()) {
                reply.text = rest.trim_start().into();
                return false;
            }
            let at = match reply.truncated {
                true => row.find(shown),
                false => row.starts_with(shown).then_some(0),
            };
            if let Some(at) = at {
                *row = row[at + shown.len()..].trim_start().into();
                reply.text.clear();
            }
            !row.is_empty()
        });
    }

    pub fn commit(&mut self, events: &[Value]) {
        let prompt = events.iter().rposition(|event| event["kind"] == "user");
        let skipped = events.len().saturating_sub(SEEN_LIMIT);
        for (index, event) in events.iter().enumerate().skip(skipped) {
            self.tools.retain(|(_, open)| open["id"] != event["id"]);
            let id = string(&event["id"]);
            if self.seen.iter().any(|seen| seen == id) {
                continue;
            }
            if self.seen.len() >= SEEN_LIMIT {
                self.seen.pop_front();
            }
            self.seen.push_back(id.into());
            let text = string(&event["text"]).trim();
            if event["kind"] == "assistant" && !text.is_empty() {
                if self.rows.len() >= ROW_LIMIT {
                    self.rows.pop_front();
                }
                self.rows.push_back(text.into());
            } else if event["kind"] == "notice"
                && text.starts_with("[Request interrupted")
                && prompt.is_none_or(|prompt| prompt < index)
            {
                self.clear();
            }
        }
        self.settle();
    }

    fn clear(&mut self) {
        self.tools.clear();
        self.reply = None;
        self.rows.clear();
    }

    pub fn end(&mut self, payload: &Value, now: Instant) {
        self.clear();
        self.ended = key(&payload["prompt_id"]).map(|prompt| (prompt.into(), now));
    }

    pub fn shown(&mut self, now: Instant) -> Value {
        let fresh = |at: Instant| now.duration_since(at) < IDLE_LIMIT;
        self.tools.retain(|(at, _)| fresh(*at));
        self.reply = self.reply.take().filter(|reply| fresh(reply.at));
        let mut shown =
            json!({"tools":self.tools.iter().map(|(_, tool)| tool).collect::<Vec<_>>()});
        if let Some(reply) = &self.reply
            && !reply.text.trim().is_empty()
        {
            shown["reply"] =
                json!({"message_id":reply.message,"text":reply.text,"truncated":reply.truncated});
        }
        shown
    }
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
