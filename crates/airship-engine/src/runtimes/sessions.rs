use super::{ReadAdapter, TranscriptEvent, antigravity, claude, codex};
use crate::operations::hash;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub enum Parser {
    Antigravity(Box<antigravity::transcript::Parser>),
    Claude(Box<claude::transcript::Parser>),
    Codex(Box<codex::transcript::Parser>),
}

impl Parser {
    pub(crate) fn chat_owner(&self, record: &Value, session: &str) -> Option<bool> {
        match self {
            Self::Claude(_) => record
                .get("sessionId")
                .map(|_| ReadAdapter::Claude.retained_header(record, session)),
            Self::Codex(_) => (record["type"] == "session_meta")
                .then(|| ReadAdapter::Codex.retained_header(record, session)),
            Self::Antigravity(_) => Some(antigravity::transcript::step(record).is_some()),
        }
    }

    pub(crate) fn pending_script(&self) -> bool {
        matches!(self, Self::Codex(parser) if parser.pending_script())
    }

    pub(crate) fn feed_chat(
        &mut self,
        record: &Value,
        offset: u64,
        submitted: Option<&mut crate::delivery::store::SubmittedInput<'_>>,
    ) -> crate::storage::Result<(Vec<TranscriptEvent>, bool)> {
        match (&mut *self, submitted) {
            (Self::Claude(_), Some(input)) => {
                if let Some(event) = ReadAdapter::Claude.submitted_example(record, offset, input)? {
                    return Ok((vec![event], false));
                }
            }
            (Self::Codex(parser), Some(input)) => {
                if let Some(verified) = parser.confirmed_prompt(record, offset, input)? {
                    let events = parser.feed_verified(record, offset, Some(verified));
                    return Ok((events, parser.index_checkpoint()));
                }
            }
            (Self::Antigravity(parser), Some(input)) => {
                if let Some(text) = antigravity::transcript::opening(record) {
                    for (brief, prompt) in input.launches()? {
                        let sent =
                            antigravity::launch::opening(brief.as_deref(), prompt.as_deref());
                        if sent.trim() == text {
                            let prompt = prompt.as_deref().unwrap_or_default();
                            let record = antigravity::transcript::with_request(record, prompt);
                            return Ok(parser.feed(&record, offset));
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(self.feed(record, offset))
    }

    pub(crate) fn replay_offset(&self, floor: u64) -> Option<u64> {
        match self {
            Self::Antigravity(parser) => parser.replay_offset(floor),
            Self::Codex(parser) => parser.replay_offset(floor),
            Self::Claude(_) => None,
        }
    }

    pub(crate) fn message_checkpoint(&self) -> serde_json::Result<Option<String>> {
        match self {
            Self::Antigravity(parser) => parser.checkpoint().map(Some),
            Self::Codex(parser) => parser.message_checkpoint(),
            Self::Claude(_) => Ok(None),
        }
    }

    pub(crate) fn restore_messages(&mut self, checkpoint: &str) -> serde_json::Result<()> {
        match self {
            Self::Antigravity(parser) => parser.restore(checkpoint),
            Self::Codex(parser) => parser.restore_messages(checkpoint),
            Self::Claude(_) => Ok(()),
        }
    }

    pub fn feed(&mut self, record: &Value, offset: u64) -> (Vec<TranscriptEvent>, bool) {
        match self {
            Self::Antigravity(parser) => parser.feed(record, offset),
            Self::Claude(parser) => {
                let events = parser.feed(record, offset);
                (events, parser.index_checkpoint())
            }
            Self::Codex(parser) => {
                let events = parser.feed(record, offset);
                (events, parser.index_checkpoint())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TokenSplit {
    pub input: Option<u64>,
    pub cache_write: Option<u64>,
    pub cache_write_5m: Option<u64>,
    pub cache_write_1h: Option<u64>,
    pub cache_read: Option<u64>,
    pub output: Option<u64>,
    pub reasoning: Option<u64>,
    pub requests: Option<u64>,
    pub cold_requests: Option<u64>,
}

impl TokenSplit {
    pub fn add(&mut self, other: &Self) {
        for (sum, value) in [
            (&mut self.input, other.input),
            (&mut self.cache_write, other.cache_write),
            (&mut self.cache_write_5m, other.cache_write_5m),
            (&mut self.cache_write_1h, other.cache_write_1h),
            (&mut self.cache_read, other.cache_read),
            (&mut self.output, other.output),
            (&mut self.reasoning, other.reasoning),
            (&mut self.requests, other.requests),
            (&mut self.cold_requests, other.cold_requests),
        ] {
            if let Some(value) = value {
                *sum = Some(sum.unwrap_or(0).saturating_add(value));
            }
        }
    }
}

pub struct Tokens {
    pub key: String,
    pub total: u64,
    pub observed: Option<f64>,
    pub split: TokenSplit,
    pub cumulative: bool,
}

impl ReadAdapter {
    pub(crate) fn check_chat_header(
        self,
        mut file: &std::fs::File,
        session: &str,
    ) -> crate::storage::Result<bool> {
        use crate::{delivery::transcript::LINE, storage::Error};
        use std::io::{BufRead, BufReader, Read, Seek};
        file.rewind()?;
        let mut line = Vec::new();
        BufReader::new(file.take(LINE)).read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            return Err(Error::DeliveryCode("invalid_value"));
        }
        let header: Value =
            serde_json::from_slice(&line).map_err(|_| Error::DeliveryCode("invalid_value"))?;
        if !header.is_object() || !self.retained_header(&header, session) {
            return Err(Error::DeliveryCode("invalid_value"));
        }
        Ok(!matches!(self, Self::Claude) || header.get("sessionId").is_some())
    }

    pub fn read_chat<'a>(
        self,
        path: &Path,
        session: &str,
        window: crate::delivery::transcript::Window<'a>,
        authority: Option<(&crate::paths::Paths, &str)>,
    ) -> crate::storage::Result<crate::delivery::transcript::Snapshot> {
        use crate::delivery::{store::SubmittedInput, transcript::Window};
        let seen = std::cell::Cell::new(None);
        let pending = std::rc::Rc::new(std::cell::Cell::new(None));
        let resume = |token: &'a str| -> crate::storage::Result<&'a str> {
            let (token, agents) = token
                .rsplit_once(claude::progress::MARK)
                .unwrap_or((token, ""));
            seen.set(Some(agents));
            let Some((cursor, revision)) = token.rsplit_once(".receipts-") else {
                return Ok(token);
            };
            if let Some((paths, unit)) = authority {
                let current = SubmittedInput::current(paths, unit, session)?;
                if revision.parse() == Ok(current) {
                    pending.set(Some(current));
                    return Ok(cursor);
                }
            }
            Ok("")
        };
        let window = match window {
            Window::Follow(token, count) => Window::Follow(resume(token)?, count),
            Window::After(token, count) => Window::After(resume(token)?, count),
            other => other,
        };
        let feed = |source| {
            let submitted = authority.map(|(paths, unit)| {
                SubmittedInput::new(paths, unit, session, source, pending.clone())
            });
            (self.index_parser(session, Vec::new()), submitted)
        };
        let mut snapshot = crate::delivery::transcript::read(self, path, session, window, feed)?;
        if let (Some(cursor), Some(revision)) = (&mut snapshot.cursor, pending.get()) {
            cursor.push_str(&format!(".receipts-{revision}"));
        }
        if matches!(self, Self::Claude) {
            claude::progress::attach(path, session, seen.get(), &mut snapshot);
        }
        Ok(snapshot)
    }

    pub fn chat_path(self, observed: PathBuf) -> Option<PathBuf> {
        match self {
            Self::Antigravity => antigravity::transcript::beside(&observed),
            Self::Claude | Self::Codex => Some(observed),
        }
    }

    pub(crate) fn transcript_revision(self) -> &'static str {
        match self {
            Self::Claude => "usage-v1:",
            Self::Codex => "usage-v1:",
            Self::Antigravity => "outcomes-v1:",
        }
    }

    pub fn retained(runtime: &str) -> Option<Self> {
        match runtime {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "antigravity" => Some(Self::Antigravity),
            _ => None,
        }
    }
    pub fn index_parser(self, session: &str, pending: Vec<TranscriptEvent>) -> Parser {
        match self {
            Self::Antigravity => Parser::Antigravity(Box::new(
                antigravity::transcript::Parser::for_index(session, pending),
            )),
            Self::Claude => Parser::Claude(Box::new(claude::transcript::Parser::for_index(
                session, pending,
            ))),
            Self::Codex => Parser::Codex(Box::new(codex::transcript::Parser::for_index(
                session, pending,
            ))),
        }
    }
    pub fn retained_tokens(self, record: &Value, session: &str) -> Option<Tokens> {
        match self {
            Self::Antigravity => None,
            Self::Claude => {
                if record["type"] != "assistant" || record["isSidechain"] == true {
                    return None;
                }
                let message = &record["message"];
                let id = message["id"].as_str().or_else(|| record["uuid"].as_str())?;
                if ![
                    "input_tokens",
                    "output_tokens",
                    "cache_read_input_tokens",
                    "cache_creation_input_tokens",
                ]
                .iter()
                .any(|field| message["usage"].get(*field).is_some())
                {
                    return None;
                }
                let total = claude::session::usage_tokens(&message["usage"], true)?;
                Some(Tokens {
                    key: hash(
                        format!("{}\0{id}", record["requestId"].as_str().unwrap_or_default())
                            .as_bytes(),
                    ),
                    total,
                    observed: claude::usage::epoch(&record["timestamp"]),
                    split: claude::usage::split(&message["usage"], total),
                    cumulative: false,
                })
            }
            Self::Codex => {
                let mut usage = codex::usage::Snapshot::default();
                usage.observe(
                    &json!({"type":"session_meta","payload":{"id":session}}),
                    session,
                );
                usage.observe(record, session);
                let total = usage.tokens?;
                Some(Tokens {
                    key: "total".into(),
                    total,
                    observed: usage.observed_at,
                    split: codex::usage::split(&record["payload"]["info"], total),
                    cumulative: true,
                })
            }
        }
    }
    pub fn retained_account(self, path: Option<&Path>, session: &str, statusline: &Value) -> Value {
        match self {
            Self::Antigravity => super::antigravity::usage::unavailable(),
            Self::Claude => {
                json!({"account":null,"plan":statusline["plan"],"observed_at":statusline["observed_at"],"source":"local_statusline","windows":statusline["windows"].as_array().cloned().unwrap_or_default()})
            }
            Self::Codex => {
                let snapshot = path
                    .map(|path| codex::usage::read_tail(path, session))
                    .unwrap_or_default();
                json!({"account":snapshot.account,"plan":snapshot.plan,"observed_at":snapshot.observed_at,"source":"local_rollout","windows":snapshot.windows})
            }
        }
    }
    pub fn retained_path(
        self,
        env: &BTreeMap<String, String>,
        cwd: &Path,
        session: &str,
        observed: Option<&Path>,
    ) -> Option<PathBuf> {
        if matches!(self, Self::Antigravity) {
            return antigravity::transcript::path(&self.config_home(env), session);
        }
        if !claude::session::valid_id(session) {
            return None;
        }
        if let Some(path) = observed.filter(|path| path.is_file()) {
            return Some(path.to_owned());
        }
        let config = self.config_home(env);
        let deadline = Instant::now() + Duration::from_millis(250);
        let mut remaining = 50_000usize;
        match self {
            Self::Antigravity => None,
            Self::Claude => {
                let filename = format!("{session}.jsonl");
                let projects = config.join("projects");
                if let Some(key) = claude::session::project_key(cwd) {
                    let path = projects.join(key).join(&filename);
                    if path.is_file() {
                        return Some(path);
                    }
                }
                let mut found = None;
                for entry in std::fs::read_dir(projects).ok()? {
                    if remaining == 0 || Instant::now() >= deadline {
                        return None;
                    }
                    remaining -= 1;
                    let entry = entry.ok()?;
                    if !entry.file_type().ok()?.is_dir() {
                        continue;
                    }
                    let path = entry.path().join(&filename);
                    if path.is_file() {
                        if found.is_some() {
                            return None;
                        }
                        found = Some(path);
                    }
                }
                found
            }
            Self::Codex => {
                let mut directories =
                    vec![config.join("sessions"), config.join("archived_sessions")];
                let mut found = None;
                while let Some(directory) = directories.pop() {
                    let Ok(entries) = std::fs::read_dir(directory) else {
                        continue;
                    };
                    for entry in entries {
                        if remaining == 0 || Instant::now() >= deadline {
                            return None;
                        }
                        remaining -= 1;
                        let Ok(entry) = entry else {
                            continue;
                        };
                        let Ok(kind) = entry.file_type() else {
                            continue;
                        };
                        if kind.is_dir() {
                            directories.push(entry.path());
                            continue;
                        }
                        if !kind.is_file() {
                            continue;
                        }
                        let path = entry.path();
                        let name = entry.file_name();
                        let name = name.to_string_lossy();
                        if !(name.ends_with(&format!("-{session}.jsonl"))
                            || name.ends_with(&format!("-{session}.jsonl.zst")))
                        {
                            continue;
                        }
                        if path.extension().is_some_and(|ext| ext == "zst") {
                            if found.is_none() {
                                found = Some(path);
                            }
                            continue;
                        }
                        let Some(meta) = codex::session::metadata(&path) else {
                            continue;
                        };
                        let source = meta
                            .get("thread_source")
                            .or_else(|| meta.get("source"))
                            .unwrap_or(&Value::Null);
                        if meta["id"] != session
                            || source == "subagent"
                            || source.get("subagent").is_some()
                            || source.get("sub_agent").is_some()
                        {
                            continue;
                        }
                        if found.as_ref().is_some_and(|old: &PathBuf| {
                            old.extension().is_none_or(|ext| ext != "zst")
                        }) {
                            return None;
                        }
                        found = Some(path);
                    }
                }
                found
            }
        }
    }
    pub fn retained_header(self, record: &Value, session: &str) -> bool {
        match self {
            Self::Antigravity => antigravity::transcript::step(record).is_some(),
            Self::Claude => self.retained_record(record, session),
            Self::Codex => {
                let source = record["payload"]
                    .get("thread_source")
                    .or_else(|| record["payload"].get("source"))
                    .unwrap_or(&Value::Null);
                record["type"] == "session_meta"
                    && record["payload"]["id"] == session
                    && source != "subagent"
                    && source.get("subagent").is_none()
                    && source.get("sub_agent").is_none()
            }
        }
    }
    pub fn retained_record(self, record: &Value, session: &str) -> bool {
        match self {
            Self::Antigravity => antigravity::transcript::step(record).is_some(),
            Self::Claude => {
                record["isSidechain"] != true
                    && record.get("sessionId").is_none_or(|value| value == session)
            }
            Self::Codex => record["type"] != "session_meta" || record["payload"]["id"] == session,
        }
    }
}
