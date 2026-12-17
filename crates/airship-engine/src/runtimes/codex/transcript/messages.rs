use super::{Parser, Value, cap, digest, text};
use crate::runtimes::{TranscriptEvent, receipts::content_text};
use std::collections::VecDeque;

const PROMPT_LIMIT: usize = 128;
const RESPONSE: u8 = 1;
const COMPLETE: u8 = 2;
const FINAL: u8 = 4;

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Messages {
    prompts: VecDeque<Prompt>,
    answer: Option<Answer>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Prompt {
    turn: String,
    body: String,
    completed: bool,
    paired: bool,
    offset: u64,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Answer {
    turn: Option<String>,
    body: String,
    sources: u8,
    offset: u64,
}

fn turn(record: &Value) -> Option<String> {
    let p = &record["payload"];
    p["turn_id"]
        .as_str()
        .or_else(|| p["internal_chat_message_metadata_passthrough"]["turn_id"].as_str())
        .or_else(|| record["metadata"]["retained_source"]["id"]["turn_id"].as_str())
        .filter(|id| !id.is_empty())
        .map(digest)
}

impl Messages {
    fn prompt(&mut self, record: &Value, value: &str, completed: bool, offset: u64) -> bool {
        let Some(turn) = turn(record) else {
            self.answer = None;
            return true;
        };
        let body = digest(value);
        if let Some(prompt) = self.prompts.iter_mut().find(|old| {
            !old.paired && old.completed != completed && old.turn == turn && old.body == body
        }) {
            prompt.paired = true;
            if self.prompts.iter().all(|prompt| prompt.paired) {
                self.prompts.clear();
            }
            return false;
        }
        if self
            .answer
            .as_ref()
            .is_some_and(|answer| answer.turn.as_ref() != Some(&turn))
        {
            self.answer = None;
        }
        if self.prompts.len() == PROMPT_LIMIT {
            self.prompts.pop_front();
        }
        self.prompts.push_back(Prompt {
            turn,
            body,
            completed,
            paired: false,
            offset,
        });
        true
    }

    fn answer(&mut self, record: &Value, value: &str, source: u8, offset: u64) -> bool {
        let turn = turn(record);
        let body = digest(value);
        if let Some(old) = &mut self.answer
            && old.sources & source == 0
            && old.body == body
            && (old.turn.is_none() || turn.is_none() || old.turn == turn)
        {
            old.sources |= source;
            if turn.is_some() {
                old.turn = turn;
            }
            return false;
        }
        self.answer = Some(Answer {
            turn,
            body,
            sources: source,
            offset,
        });
        true
    }
}

impl Parser {
    pub(crate) fn message_replay(&self, floor: u64) -> Option<u64> {
        self.messages
            .prompts
            .iter()
            .map(|p| p.offset)
            .chain(self.messages.answer.as_ref().map(|a| a.offset))
            .filter(|offset| *offset >= floor)
            .min()
    }

    pub(crate) fn message_checkpoint(&self) -> serde_json::Result<Option<String>> {
        if self.messages.prompts.is_empty() && self.messages.answer.is_none() {
            return Ok(None);
        }
        serde_json::to_string(&self.messages).map(Some)
    }

    pub(crate) fn restore_messages(&mut self, checkpoint: &str) -> serde_json::Result<()> {
        self.messages = serde_json::from_str(checkpoint)?;
        Ok(())
    }

    pub(super) fn message(&mut self, record: &Value, offset: u64) -> Option<Vec<TranscriptEvent>> {
        let p = &record["payload"];
        let outer = record["type"].as_str()?;
        let typ = p["type"].as_str()?;
        if outer == "event_msg" && matches!(typ, "task_started" | "turn_aborted") {
            self.messages = Messages::default();
        }
        let completed =
            outer == "event_msg" && typ == "item_completed" && p["item"]["type"] == "UserMessage";
        let response = outer == "response_item" && typ == "message";
        let key = || {
            p["id"]
                .as_str()
                .or_else(|| p["item"]["id"].as_str())
                .map(String::from)
                .unwrap_or_else(|| offset.to_string())
        };
        if completed || (response && p["role"] == "user") {
            let (value, images) = if completed {
                if p.get("thread_id").is_some_and(|id| id != &self.sid) {
                    return Some(Vec::new());
                }
                (content_text(&p["item"]["content"])?, Vec::new())
            } else {
                spoken(p)?
            };
            if (value.trim().is_empty() && images.is_empty())
                || !self.messages.prompt(record, &value, completed, offset)
            {
                return Some(Vec::new());
            }
            let mut event = self.event(record, &key(), "user", value);
            if !images.is_empty() {
                event.attachments = Some(Value::Array(images));
            }
            return Some(vec![self.retain(event)]);
        }
        let (value, source) = match (outer, typ) {
            ("response_item", "message") if p["role"] == "assistant" => {
                (text(&p["content"]), RESPONSE)
            }
            ("event_msg", "task_complete") => {
                (p["last_agent_message"].as_str()?.to_owned(), COMPLETE)
            }
            ("event_msg", "agent_message") if p["phase"] == "final_answer" => {
                (p["message"].as_str()?.to_owned(), FINAL)
            }
            _ => return None,
        };
        if value.trim().is_empty() || !self.messages.answer(record, &value, source, offset) {
            return Some(Vec::new());
        }
        let mut event = self.event(record, &key(), "assistant", value);
        event.model = self.state.model.clone();
        self.state.last_message = cap(&event.text, 16384).0;
        Some(vec![self.retain(event)])
    }
}

fn injected(body: &str) -> bool {
    const INJECTED: [&str; 3] = [
        "# AGENTS.md instructions",
        "<environment_context>",
        "<user_instructions>",
    ];
    INJECTED
        .iter()
        .any(|prefix| body.trim_start().starts_with(prefix))
}

impl Parser {
    pub(crate) fn confirmed_prompt(
        &self,
        record: &Value,
        offset: u64,
        submitted: &mut crate::delivery::store::SubmittedInput<'_>,
    ) -> crate::storage::Result<Option<Value>> {
        let p = &record["payload"];
        if record["type"] != "response_item" || p["type"] != "message" || p["role"] != "user" {
            return Ok(None);
        }
        let metadata = "internal_chat_message_metadata_passthrough";
        let kinds = &p[metadata]["content_item_kinds"];
        let candidate = |i: usize, body: &str| {
            matches!(kinds[i].as_str(), None | Some("unknown")) && injected(body)
        };
        let content = &p["content"];
        let ambiguous = match content {
            Value::String(body) => candidate(0, body),
            Value::Array(parts) => parts
                .iter()
                .enumerate()
                .any(|(i, part)| part["text"].as_str().is_some_and(|body| candidate(i, body))),
            _ => false,
        };
        if !ambiguous || !(p[metadata].is_null() || p[metadata].is_object()) {
            return Ok(None);
        }
        let Some(body) = crate::runtimes::receipts::submitted_user(record) else {
            return Ok(None);
        };
        let key = p["id"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| offset.to_string());
        if !submitted.matches(&self.event_id(&key), offset, &body, &body)? {
            return Ok(None);
        }
        let mut verified = record.clone();
        verified["payload"]["content"] = Value::String(body);
        verified["payload"][metadata]["content_item_kinds"] = serde_json::json!(["user.text"]);
        Ok(Some(verified))
    }
}

fn spoken(payload: &Value) -> Option<(String, Vec<Value>)> {
    let kinds = &payload["internal_chat_message_metadata_passthrough"]["content_item_kinds"];
    let kept = |index: usize, part: &Value| match kinds[index].as_str() {
        Some(kind) if kind != "unknown" => kind.starts_with("user."),
        _ => !injected(&text(part)),
    };
    let Some(parts) = payload["content"].as_array() else {
        return kept(0, &payload["content"]).then(|| (text(&payload["content"]), Vec::new()));
    };
    let parts: Vec<Value> = parts
        .iter()
        .enumerate()
        .filter(|(index, part)| kept(*index, part))
        .map(|(_, part)| part.clone())
        .collect();
    let images: Vec<Value> = parts
        .iter()
        .filter(|part| part["type"] == "input_image")
        .enumerate()
        .map(|(index, part)| {
            let payload = part["image_url"].as_str().and_then(|url| {
                let (header, data) = url.split_once(',')?;
                let (scheme, metadata) = header.split_once(':')?;
                (scheme.eq_ignore_ascii_case("data")
                    && metadata.rsplit_once(';')?.1.eq_ignore_ascii_case("base64"))
                .then_some(data)
            });
            crate::runtimes::images::descriptor(index, payload)
        })
        .collect();
    let value = text(&Value::Array(parts));
    (!value.trim().is_empty() || !images.is_empty()).then_some((value, images))
}
