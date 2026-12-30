use super::{Parser, Value, cap, digest, text};
use crate::runtimes::{TranscriptEvent, receipts::content_text};
use std::collections::VecDeque;

const PROMPT_LIMIT: usize = 128;
const RESPONSE: u8 = 1;
const COMPLETE: u8 = 2;
const FINAL: u8 = 4;
const USER_MESSAGE: u8 = 8;

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Checkpoint {
    pub(super) script: Option<(String, bool, u64)>,
    pub(super) orphan: Option<(String, u64)>,
    prompts: VecDeque<Message>,
    answer: Option<Message>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Message {
    turn: Option<String>,
    body: String,
    sources: u8,
    offset: u64,
}

fn message_key(p: &Value, offset: u64) -> String {
    p["id"]
        .as_str()
        .or_else(|| p["item"]["id"].as_str())
        .map(String::from)
        .unwrap_or_else(|| offset.to_string())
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

impl Checkpoint {
    fn pair_prompt(&mut self, turn: &Option<String>, body: &str, source: u8, hidden: bool) -> bool {
        if let Some(prompt) = self.prompts.iter_mut().find(|old| {
            (!hidden || old.sources & USER_MESSAGE != 0)
                && old.sources & source == 0
                && old.body == body
                && match (&old.turn, turn) {
                    (Some(a), Some(b)) => a == b,
                    _ => old.sources & USER_MESSAGE != 0,
                }
        }) {
            prompt.sources |= source;
            if turn.is_some() {
                prompt.turn.clone_from(turn);
            }
            if self
                .prompts
                .iter()
                .all(|prompt| prompt.sources & (RESPONSE | COMPLETE) == RESPONSE | COMPLETE)
            {
                self.prompts.clear();
            }
            return true;
        }
        false
    }

    fn prompt(&mut self, record: &Value, value: &str, source: u8, offset: u64) -> bool {
        let turn = turn(record);
        let body = digest(value);
        if self.pair_prompt(&turn, &body, source, false) {
            return false;
        }
        if turn.is_none()
            || self
                .answer
                .as_ref()
                .is_some_and(|answer| answer.turn != turn)
        {
            self.answer = None;
        }
        if turn.is_none() && source != USER_MESSAGE {
            return true;
        }
        if self.prompts.len() == PROMPT_LIMIT {
            self.prompts.pop_front();
        }
        self.prompts.push_back(Message {
            turn,
            body,
            sources: source,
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
        self.answer = Some(Message {
            turn,
            body,
            sources: source,
            offset,
        });
        true
    }
}

impl Parser {
    pub(crate) fn pending_script(&self) -> bool {
        self.checkpoint.script.is_some() || self.checkpoint.orphan.is_some()
    }

    pub(crate) fn replay_offset(&self, floor: u64) -> Option<u64> {
        self.checkpoint
            .prompts
            .iter()
            .map(|p| p.offset)
            .chain(self.checkpoint.answer.as_ref().map(|a| a.offset))
            .chain(
                self.checkpoint
                    .script
                    .as_ref()
                    .map(|(_, _, offset)| *offset),
            )
            .chain(self.checkpoint.orphan.as_ref().map(|(_, offset)| *offset))
            .filter(|offset| *offset >= floor)
            .min()
    }

    pub(crate) fn message_checkpoint(&self) -> serde_json::Result<Option<String>> {
        if self.checkpoint.prompts.is_empty()
            && self.checkpoint.answer.is_none()
            && self.checkpoint.script.is_none()
            && self.checkpoint.orphan.is_none()
        {
            return Ok(None);
        }
        serde_json::to_string(&self.checkpoint).map(Some)
    }

    pub(crate) fn restore_messages(&mut self, checkpoint: &str) -> serde_json::Result<()> {
        self.checkpoint = serde_json::from_str(checkpoint)?;
        Ok(())
    }

    pub(super) fn message(
        &mut self,
        record: &Value,
        offset: u64,
        verified: Option<String>,
    ) -> Option<Vec<TranscriptEvent>> {
        let p = &record["payload"];
        let outer = record["type"].as_str()?;
        let typ = p["type"].as_str()?;
        if outer == "event_msg" && matches!(typ, "task_started" | "turn_aborted") {
            self.checkpoint.prompts.clear();
            self.checkpoint.answer = None;
        }
        let completed =
            outer == "event_msg" && typ == "item_completed" && p["item"]["type"] == "UserMessage";
        let response = outer == "response_item" && typ == "message";
        let user_message = outer == "event_msg" && typ == "user_message";
        if completed || user_message || (response && p["role"] == "user") {
            let (value, images) = if completed {
                if p.get("thread_id").is_some_and(|id| id != &self.sid) {
                    return Some(Vec::new());
                }
                (content_text(&p["item"]["content"])?, Vec::new())
            } else if let Some(body) = verified {
                (body, Vec::new())
            } else if user_message {
                return Some(Vec::new());
            } else {
                let Some(spoken) = spoken(p) else {
                    if !self.checkpoint.prompts.is_empty()
                        && let Some(body) = ambiguous_prompt(record)
                    {
                        self.checkpoint
                            .pair_prompt(&turn(record), &digest(&body), RESPONSE, true);
                    }
                    return Some(Vec::new());
                };
                spoken
            };
            let source = if completed {
                COMPLETE
            } else if user_message {
                USER_MESSAGE
            } else {
                RESPONSE
            };
            if (value.trim().is_empty() && images.is_empty())
                || !self.checkpoint.prompt(record, &value, source, offset)
            {
                return Some(Vec::new());
            }
            let mut event = self.event(record, &message_key(p, offset), "user", value);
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
        if value.trim().is_empty() || !self.checkpoint.answer(record, &value, source, offset) {
            return Some(Vec::new());
        }
        let mut event = self.event(record, &message_key(p, offset), "assistant", value);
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
    ) -> crate::storage::Result<Option<String>> {
        let p = &record["payload"];
        let body = if record["type"] == "event_msg" && p["type"] == "user_message" {
            p["message"].as_str().map(String::from)
        } else if record["type"] == "response_item" && p["type"] == "message" && p["role"] == "user"
        {
            ambiguous_prompt(record)
        } else {
            None
        };
        let Some(body) = body else {
            return Ok(None);
        };
        let key = message_key(p, offset);
        Ok(submitted
            .matches(&self.event_id(&key), offset, &body, &body)?
            .then_some(body))
    }
}

fn ambiguous_prompt(record: &Value) -> Option<String> {
    let p = &record["payload"];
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
        return None;
    }
    crate::runtimes::receipts::submitted_user(record)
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
