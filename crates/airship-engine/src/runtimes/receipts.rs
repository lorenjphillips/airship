use super::{ReadAdapter, TranscriptEvent, claude, codex};
use crate::delivery::{ReceiptCursor, Source};
use serde_json::Value;
use std::{
    fs::{self, File, Metadata},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiptIssue {
    SourceChanged,
    SessionChanged,
    PartialRecord,
    RecordLimit,
    ByteLimit,
    OversizedRecord,
    InvalidRecord,
}
impl ReceiptIssue {
    pub fn reason(self) -> &'static str {
        match self {
            Self::SourceChanged => "Native receipt source changed or was truncated",
            Self::SessionChanged => "Native receipt session evidence does not match",
            Self::PartialRecord => "Native receipt is waiting for a complete record",
            Self::RecordLimit => "Native receipt exceeds the 1024-record inspection limit",
            Self::ByteLimit => "Native receipt exceeds the 4 MiB inspection limit",
            Self::OversizedRecord => "Native receipt record exceeds the 512 KiB inspection limit",
            Self::InvalidRecord => "Native receipt contains an invalid record",
        }
    }

    pub fn catching_up(self) -> bool {
        matches!(self, Self::RecordLimit | Self::ByteLimit)
    }
}

#[derive(Debug)]
pub struct ReceiptEvent {
    pub source: Source,
    pub end_offset: u64,
    pub event: TranscriptEvent,
    pub body_v1: Option<String>,
}
#[derive(Debug, Default)]
pub struct ReceiptRead {
    pub events: Vec<ReceiptEvent>,
    pub cursor: Option<ReceiptCursor>,
    pub issue: Option<ReceiptIssue>,
}
impl ReceiptRead {
    fn refused(issue: ReceiptIssue) -> Self {
        Self {
            events: vec![],
            cursor: None,
            issue: Some(issue),
        }
    }

    pub fn used_the_pass(&self, from: ReceiptCursor) -> bool {
        self.issue.is_some_and(ReceiptIssue::catching_up)
            || self
                .cursor
                .is_some_and(|cursor| cursor.offset.saturating_sub(from.offset) > PASS)
    }
}

const BYTES: u64 = 4 * 1024 * 1024;
const PASS: u64 = 256 * 1024;

fn same_source(metadata: &Metadata, source: &Source, minimum: u64) -> bool {
    metadata.is_file()
        && metadata.dev() == source.device
        && metadata.ino() == source.inode
        && metadata.len() >= minimum
}

pub(super) fn content_text(content: &Value) -> Option<String> {
    if let Some(text) = content.as_str() {
        return Some(text.into());
    }
    let blocks = content.as_array()?;
    let text = blocks
        .iter()
        .map(|block| {
            matches!(block["type"].as_str(), Some("input_text" | "text"))
                .then(|| block["text"].as_str())
                .flatten()
        })
        .collect::<Option<Vec<_>>>()?;
    (!text.is_empty()).then(|| text.join("\n"))
}

pub(super) fn submitted_user(record: &Value) -> Option<String> {
    let payload = &record["payload"];
    let provenance = &payload["internal_chat_message_metadata_passthrough"];
    if provenance["content_item_kinds"]
        .as_array()
        .is_some_and(|kinds| {
            kinds.iter().any(|kind| {
                matches!(
                    kind.as_str(),
                    Some("agents_md.instructions" | "environments.environment_context")
                )
            })
        })
        || provenance["content_item_metadata"]
            .as_array()
            .is_some_and(|items| {
                items.iter().any(|item| {
                    matches!(
                        item["provenance"]["type"].as_str(),
                        Some("system" | "developer" | "tool" | "agent")
                    )
                })
            })
    {
        return None;
    }
    content_text(&payload["content"])
}

impl ReadAdapter {
    pub(super) fn submitted_example(
        self,
        record: &Value,
        offset: u64,
        submitted: &mut crate::delivery::store::SubmittedInput<'_>,
    ) -> crate::storage::Result<Option<TranscriptEvent>> {
        if record["type"] != "user"
            || record["isMeta"] == true
            || record["origin"].is_object()
            || record["promptSource"] == "system"
        {
            return Ok(None);
        }
        let content = &record["message"]["content"];
        let candidate = |value: &Value| {
            value
                .as_str()
                .is_some_and(|text| text.contains("<system-reminder>"))
        };
        if !candidate(content)
            && !content
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(|b| candidate(&b["text"])))
        {
            return Ok(None);
        }
        let Ok(Some(normalized)) = self.receipt_record(record, submitted.session()) else {
            return Ok(None);
        };
        let Some(mut event) = claude::transcript::Parser::for_receipts(submitted.session())
            .feed(&normalized, offset)
            .into_iter()
            .next()
        else {
            return Ok(None);
        };
        let body = claude::paste::submitted_body(&event.text).unwrap_or_else(|| event.text.clone());
        if event.kind != "user" || !submitted.matches(&event.id, offset, &event.text, &body)? {
            return Ok(None);
        }
        event.text = body;
        Ok(Some(event))
    }

    fn receipt_record(self, record: &Value, session: &str) -> Result<Option<Value>, ReceiptIssue> {
        let during_turn = self.turn_record(record);
        let record = during_turn.as_ref().unwrap_or(record);
        let kind = record["type"].as_str().unwrap_or_default();
        match self {
            Self::Antigravity => Err(ReceiptIssue::InvalidRecord),
            Self::Claude => {
                if record
                    .get("sessionId")
                    .is_some_and(|value| value.as_str() != Some(session))
                {
                    return Err(ReceiptIssue::SessionChanged);
                }
                if kind != "user"
                    || record["isSidechain"] == true
                    || record["isCompactSummary"] == true
                    || record["isApiErrorMessage"] == true
                    || record["message"]
                        .get("role")
                        .is_some_and(|role| role != "user")
                {
                    return Ok(None);
                }
                if record["sessionId"].as_str() != Some(session) {
                    return Err(ReceiptIssue::SessionChanged);
                }
                let Some(text) = content_text(&record["message"]["content"]) else {
                    return Ok(None);
                };
                let mut normalized = record.clone();
                normalized["message"]["content"] = Value::String(text);
                Ok(Some(normalized))
            }
            Self::Codex => {
                let payload = &record["payload"];
                if kind == "session_meta" && payload["id"].as_str() != Some(session) {
                    return Err(ReceiptIssue::SessionChanged);
                }
                let text = if kind == "response_item"
                    && payload["type"] == "message"
                    && payload["role"] == "user"
                {
                    submitted_user(record)
                } else if kind == "event_msg"
                    && payload["type"] == "item_completed"
                    && payload["item"]["type"] == "UserMessage"
                {
                    if payload
                        .get("thread_id")
                        .is_some_and(|id| id.as_str() != Some(session))
                    {
                        return Err(ReceiptIssue::SessionChanged);
                    }
                    content_text(&payload["item"]["content"])
                } else if kind == "event_msg" && payload["type"] == "user_message" {
                    payload["message"].as_str().map(String::from)
                } else {
                    None
                };
                let Some(text) = text else {
                    return Ok(None);
                };
                let mut normalized = record.clone();
                normalized["type"] = Value::String("response_item".into());
                normalized["payload"] = serde_json::json!({"type":"message","role":"user","content":[{"type":"input_text","text":text}],"internal_chat_message_metadata_passthrough":{"content_item_kinds":["user.text"]}});
                if let Some(id) = payload["id"]
                    .as_str()
                    .or_else(|| payload["item"]["id"].as_str())
                {
                    normalized["payload"]["id"] = Value::String(id.into());
                }
                Ok(Some(normalized))
            }
        }
    }

    fn native_user(self, record: &Value) -> bool {
        let payload = &record["payload"];
        match self {
            Self::Antigravity => true,
            Self::Claude => {
                (record["type"] == "user" || self.turn_record(record).is_some())
                    && record["isSidechain"] != true
            }
            Self::Codex => {
                payload["role"] == "user"
                    || payload["type"] == "user_message"
                    || payload["item"]["type"] == "UserMessage"
            }
        }
    }

    pub fn proves_no_user_input(self, source: &Source) -> io::Result<bool> {
        let mut file = File::open(&source.path)?;
        let length = file.metadata()?.len();
        if length.saturating_sub(source.offset) > BYTES {
            return Ok(false);
        }
        file.seek(SeekFrom::Start(source.offset))?;
        for line in BufReader::new(file.take(BYTES)).split(b'\n') {
            let record = serde_json::from_slice::<Value>(&line?);
            if record.map_or(true, |record| self.native_user(&record)) {
                return Ok(false);
            }
        }
        let current = fs::metadata(&source.path)?;
        Ok(same_source(&current, source, source.offset) && current.len() == length)
    }

    pub fn receipt_events(self, source: &Source, session: &str) -> io::Result<ReceiptRead> {
        self.receipt_page(source, session, ReceiptCursor::at(source.offset, false))
    }

    pub fn receipt_page(
        self,
        source: &Source,
        session: &str,
        cursor: ReceiptCursor,
    ) -> io::Result<ReceiptRead> {
        if matches!(self, Self::Antigravity) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Antigravity has no native delivery receipts",
            ));
        }
        const LINE: u64 = 512 * 1024;
        let mut file = File::open(&source.path)?;
        let metadata = file.metadata()?;
        if !same_source(&metadata, source, cursor.offset.max(source.offset)) {
            return Ok(ReceiptRead::refused(ReceiptIssue::SourceChanged));
        }
        let mut codex = codex::transcript::Parser::for_transcript(session);
        if matches!(self, Self::Codex) {
            let mut header = Vec::new();
            BufReader::new(&file)
                .take(LINE + 1)
                .read_until(b'\n', &mut header)?;
            if header.len() as u64 > LINE {
                return Ok(ReceiptRead::refused(ReceiptIssue::OversizedRecord));
            }
            if header.last() != Some(&b'\n') {
                return Ok(ReceiptRead::refused(ReceiptIssue::PartialRecord));
            }
            let Ok(record) = serde_json::from_slice::<Value>(&header) else {
                return Ok(ReceiptRead::refused(ReceiptIssue::InvalidRecord));
            };
            if record["type"] != "session_meta" || record["payload"]["id"].as_str() != Some(session)
            {
                return Ok(ReceiptRead::refused(ReceiptIssue::SessionChanged));
            }
            let _ = codex.feed(&record, 0);
        }
        file.seek(SeekFrom::Start(cursor.offset.max(source.offset)))?;
        let mut reader = BufReader::new(file.take(BYTES));
        let mut line = Vec::new();
        let mut offset = cursor.offset.max(source.offset);
        let initial = offset;
        let mut skipping = cursor.skipping;
        let mut result = ReceiptRead::default();
        let mut claude = claude::transcript::Parser::for_receipts(session);
        for _ in 0..1024 {
            line.clear();
            let count = (&mut reader).take(LINE + 1).read_until(b'\n', &mut line)?;
            if count == 0 {
                break;
            }
            let start = offset;
            offset += count as u64;
            if skipping || count as u64 > LINE {
                skipping = line.last() != Some(&b'\n');
                result.cursor = Some(ReceiptCursor::at(offset, skipping));
                continue;
            }
            if line.last() != Some(&b'\n') {
                if offset - initial < BYTES || offset >= metadata.len() {
                    result.issue = Some(ReceiptIssue::PartialRecord);
                }
                break;
            }
            result.cursor = Some(ReceiptCursor::at(offset, false));
            let Ok(record) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            let normalized = match self.receipt_record(&record, session) {
                Ok(Some(record)) => record,
                Ok(None) => continue,
                Err(issue) => {
                    result.issue = Some(issue);
                    break;
                }
            };
            let events = match self {
                Self::Claude => claude.feed(&normalized, start),
                Self::Codex => codex.feed(&normalized, start),
                Self::Antigravity => Vec::new(),
            };
            for event in events
                .into_iter()
                .filter(|event| event.kind == "user" && !event.truncated)
            {
                let body_v1 = match self {
                    Self::Claude => {
                        let text = &event.text;
                        let command = if text.starts_with("<command-name>")
                            || text.starts_with("<command-message>")
                        {
                            claude::transcript::command_markup(text)
                                .flatten()
                                .filter(|body| body.starts_with('/'))
                        } else {
                            None
                        };
                        command.or_else(|| claude::paste::submitted_body(text))
                    }
                    Self::Codex | Self::Antigravity => None,
                };
                let mut observed = source.clone();
                observed.offset = start;
                result.events.push(ReceiptEvent {
                    source: observed,
                    end_offset: offset,
                    event,
                    body_v1,
                });
            }
        }
        if result.issue.is_none() && offset < metadata.len() {
            result.issue = Some(if offset - initial == BYTES {
                ReceiptIssue::ByteLimit
            } else {
                ReceiptIssue::RecordLimit
            });
        }
        let after = reader.get_ref().get_ref().metadata()?;
        let current = fs::metadata(&source.path)?;
        if !same_source(&after, source, offset) || !same_source(&current, source, offset) {
            return Ok(ReceiptRead::refused(ReceiptIssue::SourceChanged));
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn source(body: &str) -> Result<Source, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(crate::operations::random_hex(12)?);
        fs::write(&path, body)?;
        let metadata = fs::metadata(&path)?;
        Ok(Source {
            path: path.display().to_string(),
            device: metadata.dev(),
            inode: metadata.ino(),
            offset: 0,
        })
    }
    fn user(text: &str) -> String {
        format!(
            "{}\n",
            json!({"type":"user","uuid":"native","sessionId":"session","message":{"content":text}})
        )
    }
    #[test]
    fn unsent_proof_refuses_any_user_input_or_unreadable_source()
    -> Result<(), Box<dyn std::error::Error>> {
        let row = |payload: Value| format!("{}\n", json!({"type":"event_msg","payload":payload}));
        let image = json!({"type":"message","role":"user","content":[{"type":"input_image"}]});
        let quiet = row(json!({"type":"token_count"}));
        for (adapter, body, proven) in [
            (ReadAdapter::Codex, String::new(), true),
            (ReadAdapter::Codex, quiet.clone(), true),
            (ReadAdapter::Codex, quiet.clone() + &row(image), false),
            (
                ReadAdapter::Codex,
                row(json!({"type":"user_message"})),
                false,
            ),
            (ReadAdapter::Codex, quiet + "{\"partial", false),
            (ReadAdapter::Claude, user("typed"), false),
            (ReadAdapter::Claude, " ".repeat(BYTES as usize + 1), false),
        ] {
            let mut source = source(&("earlier\n".to_owned() + &body))?;
            source.offset = 8;
            assert_eq!(adapter.proves_no_user_input(&source)?, proven, "{body:.80}");
            source.inode += 1;
            assert!(!adapter.proves_no_user_input(&source)?);
            fs::remove_file(&source.path)?;
            assert!(adapter.proves_no_user_input(&source).is_err());
        }
        Ok(())
    }
    #[test]
    fn codex_0169_accepts_submission_and_rejects_context_with_extra_metadata() {
        let submitted = json!({"timestamp":"2026-01-01T00:00:00Z","ordinal":11,"type":"response_item","payload":{"type":"message","id":"msg-fixture","role":"user","content":[{"type":"input_text","text":"describe the synthetic garden"}],"internal_chat_message_metadata_passthrough":{"turn_id":"turn-fixture","create_time":1767225600.0,"content_item_kinds":["user.text"],"content_item_metadata":[{"provenance":{"type":"user"}}]}},"metadata":{"history_sequence":7,"sampled_through_sequence":0,"retained_source":{"id":{"message_id":"msg-fixture","turn_id":"turn-fixture","role":"user"},"revision":"retained-fixture","complete":true},"client_authored":false,"user_input_order":0,"mcp_attribution":{"status":"none"}}});
        assert_eq!(
            submitted_user(&submitted),
            Some("describe the synthetic garden".into())
        );
        let mut context = submitted.clone();
        context["payload"]["internal_chat_message_metadata_passthrough"]["content_item_kinds"] =
            json!(["agents_md.instructions"]);
        context["metadata"] = json!({"client_authored":false,"mcp_attribution":{"status":"none"}});
        assert_eq!(submitted_user(&context), None);
        for (key, value) in [
            ("history_sequence", json!(7)),
            ("sampled_through_sequence", json!(0)),
            (
                "retained_source",
                submitted["metadata"]["retained_source"].clone(),
            ),
        ] {
            let mut extended = context.clone();
            extended["metadata"][key] = value;
            assert_eq!(submitted_user(&extended), None, "{key}");
        }
    }
    #[test]
    fn native_metadata_prefix_does_not_close_first_input_attribution()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::io::Write;
        let metadata = [
            json!({"type":"custom-title","sessionId":"session","customTitle":"synthetic title"}),
            json!({"type":"agent-name","sessionId":"session","agentName":"synthetic agent"}),
            json!({"type":"mode","sessionId":"session","mode":"synthetic"}),
            json!({"type":"permission-mode","sessionId":"session","permissionMode":"synthetic"}),
            json!({"type":"atis-latch","sessionId":"session","atis":"synthetic-latch"}),
            json!({"type":"bridge-session","sessionId":"session","bridgeSessionId":"synthetic-bridge","lastSequenceNum":0,"ownerAccountUuid":"synthetic-account","ownerOrganizationUuid":"synthetic-organization"}),
            json!({"type":"file-history-snapshot","messageId":"snapshot","snapshot":{},"isSnapshotUpdate":false}),
            json!({"type":"api-request-blob","sessionId":"session","hash":"synthetic-hash","message":{"role":"user","content":"context snapshot, not a submitted event"}}),
            json!({"type":"future-setting","sessionId":"session","enabled":true}),
        ].into_iter().map(|record| format!("{record}\n")).collect::<String>();
        let source = source(&metadata)?;
        let pending = ReadAdapter::Claude.receipt_events(&source, "session")?;
        assert!(
            pending.events.is_empty() && pending.issue.is_none(),
            "{:?}",
            pending.issue
        );
        let native = json!({"type":"user","uuid":"native","sessionId":"session","isSidechain":false,"parentUuid":null,"promptId":"prompt","promptSource":"synthetic","turnOrigin":"synthetic","turnPosition":0,"message":{"role":"user","content":"actual plain input"}});
        fs::OpenOptions::new()
            .append(true)
            .open(&source.path)?
            .write_all(format!("{native}\n{metadata}").as_bytes())?;
        let read = ReadAdapter::Claude.receipt_events(&source, "session")?;
        assert!(read.issue.is_none(), "{:?}", read.issue);
        assert_eq!(read.events.len(), 1);
        assert_eq!(read.events[0].event.text, "actual plain input");
        fs::remove_file(source.path)?;
        Ok(())
    }

    #[test]
    fn partial_record_waits_for_whole_line_without_synthetic_completion()
    -> Result<(), Box<dyn std::error::Error>> {
        let record = user("complete input");
        let source = source(record.trim_end_matches('\n'))?;
        let read = ReadAdapter::Claude.receipt_events(&source, "session")?;
        assert_eq!(read.issue, Some(ReceiptIssue::PartialRecord));
        assert!(read.events.is_empty());
        fs::write(&source.path, &record)?;
        let read = ReadAdapter::Claude.receipt_events(&source, "session")?;
        assert!(read.issue.is_none());
        assert_eq!(read.events.len(), 1);
        assert_eq!(read.events[0].end_offset, record.len() as u64);
        assert_eq!(read.events[0].source.offset, 0);
        fs::remove_file(source.path)?;
        Ok(())
    }
    #[test]
    fn source_identity_and_unavailable_reads_remain_explicit()
    -> Result<(), Box<dyn std::error::Error>> {
        let source = source(&user("input"))?;
        let mut changed = source.clone();
        changed.inode += 1;
        assert_eq!(
            ReadAdapter::Claude
                .receipt_events(&changed, "session")?
                .issue,
            Some(ReceiptIssue::SourceChanged)
        );
        changed = source.clone();
        changed.offset = fs::metadata(&source.path)?.len() + 1;
        assert_eq!(
            ReadAdapter::Claude
                .receipt_events(&changed, "session")?
                .issue,
            Some(ReceiptIssue::SourceChanged)
        );
        assert_eq!(
            ReadAdapter::Claude
                .receipt_events(&source, "different")?
                .issue,
            Some(ReceiptIssue::SessionChanged)
        );
        fs::remove_file(&source.path)?;
        assert_eq!(
            ReadAdapter::Claude
                .receipt_events(&source, "session")
                .err()
                .ok_or("missing IO failure")?
                .kind(),
            io::ErrorKind::NotFound
        );
        Ok(())
    }
    #[test]
    fn claude_receipts_only_derive_slash_commands_from_leading_command_markup()
    -> Result<(), Box<dyn std::error::Error>> {
        for (raw, expected) in [
            (
                "<command-name>/compact</command-name><command-message>compact</command-message><command-args></command-args>",
                Some("/compact"),
            ),
            (
                "<command-message>handoff</command-message><command-name>/handoff</command-name><command-args>wave two</command-args>",
                Some("/handoff wave two"),
            ),
            (
                "<local-command-stdout>/compact</local-command-stdout>",
                None,
            ),
            ("Explain <command-name>/compact</command-name>", None),
            ("<command-message>compact</command-message>", None),
        ] {
            let source = source(&user(raw))?;
            let read = ReadAdapter::Claude.receipt_events(&source, "session")?;
            fs::remove_file(source.path)?;
            assert!(read.issue.is_none());
            assert_eq!(read.events[0].event.text, raw);
            assert_eq!(read.events[0].body_v1.as_deref(), expected, "{raw}");
        }
        Ok(())
    }

    #[test]
    fn whole_message_wrapper_has_versioned_body_and_unchanged_native_evidence()
    -> Result<(), Box<dyn std::error::Error>> {
        let raw = "\n\n<pasted_content id=\"c1\">\nbody   \n</pasted_content id=\"c1\">\n";
        let source = source(&(user(raw) + &user(&("prefix".to_owned() + raw))))?;
        let read = ReadAdapter::Claude.receipt_events(&source, "session")?;
        assert!(read.issue.is_none());
        assert_eq!(read.events[0].event.text, raw);
        assert_eq!(read.events[0].body_v1.as_deref(), Some("body   "));
        let around = read.events[1].body_v1.as_deref();
        assert_eq!(around, Some("prefix\n\nbody   \n"));
        fs::remove_file(source.path)?;
        Ok(())
    }
    #[test]
    fn a_message_recorded_during_a_turn_is_read_through_its_paste_tags()
    -> Result<(), Box<dyn std::error::Error>> {
        let paste = |id: &str, body: &str| {
            format!("<pasted_content id=\"{id}\">\n{body}\n</pasted_content id=\"{id}\">")
        };
        let part = format!("typed \n\n{}\n\n rest", paste("a1", "one\ntwo"));
        for (prompt, sent) in [
            (paste("a1", "one\ntwo"), Some("one\ntwo")),
            (part.clone(), Some("typed one\ntwo rest")),
            (
                part + &paste("b2", "three"),
                Some("typed one\ntwo rest three"),
            ),
            (
                format!("\n\n{}\n\n{}\n", paste("a1", "one"), paste("a1", "two")),
                Some("one two"),
            ),
            (
                format!("\n\n{}\n", paste("a1", "one\n</pasted_content id=\"a1\">")),
                Some("one\n</pasted_content id=\"a1\">"),
            ),
            (paste("a1", &paste("b2", "one")), Some(&*paste("b2", "one"))),
            (
                paste("a1", "one").replace("/pasted_content id=\"a1", "/pasted_content id=\"b2"),
                None,
            ),
            ("about <pasted_content id=\"a1\"> tags".into(), None),
        ] {
            let record = json!({"type":"attachment","uuid":"native","sessionId":"session","attachment":{"type":"queued_command","commandMode":"prompt","prompt":prompt}});
            let source = source(&format!("{record}\n"))?;
            let read = ReadAdapter::Claude.receipt_events(&source, "session")?;
            fs::remove_file(source.path)?;
            assert_eq!(read.events[0].event.text, prompt);
            let solid = |text: &str| text.split_whitespace().collect::<String>();
            let body = read.events[0].body_v1.as_deref().map(solid);
            assert_eq!(body, sent.map(solid), "{prompt}");
        }
        Ok(())
    }
    #[test]
    fn codex_0169_response_and_completed_event_are_independent_receipts()
    -> Result<(), Box<dyn std::error::Error>> {
        let header = json!({"type":"session_meta","payload":{"id":"session"}});
        let response = json!({"timestamp":"2026-01-01T00:00:00Z","ordinal":11,"type":"response_item","payload":{"type":"message","id":"msg-fixture","role":"user","content":[{"type":"input_text","text":"describe the synthetic garden"}],"internal_chat_message_metadata_passthrough":{"turn_id":"turn-fixture","create_time":1767225600.0,"content_item_kinds":["user.text"],"content_item_metadata":[{"provenance":{"type":"user"}}]}},"metadata":{"history_sequence":7,"sampled_through_sequence":0,"retained_source":{"id":{"message_id":"msg-fixture","turn_id":"turn-fixture","role":"user"},"revision":"retained-fixture","complete":true},"client_authored":false,"user_input_order":0,"mcp_attribution":{"status":"none"}}});
        let completed = json!({"timestamp":"2026-01-01T00:00:00Z","ordinal":12,"type":"event_msg","payload":{"type":"item_completed","thread_id":"session","turn_id":"turn-fixture","item":{"type":"UserMessage","id":"item-fixture","client_id":"client-fixture","content":[{"type":"text","text":"describe the synthetic garden","text_elements":[]}]},"started_at_ms":1767225600000_u64,"completed_at_ms":1767225600000_u64}});
        let mut context = response.clone();
        context["payload"]["internal_chat_message_metadata_passthrough"]["content_item_kinds"] =
            json!(["agents_md.instructions"]);
        for records in [
            vec![response.clone(), completed.clone()],
            vec![completed],
            vec![response],
        ] {
            let body = format!(
                "{header}\n{context}\n{}",
                records
                    .iter()
                    .map(|record| format!("{record}\n"))
                    .collect::<String>()
            );
            let source = source(&body)?;
            let read = ReadAdapter::Codex.receipt_events(&source, "session")?;
            assert!(read.issue.is_none());
            assert_eq!(read.events.len(), records.len());
            assert!(
                read.events
                    .iter()
                    .all(|entry| entry.event.text == "describe the synthetic garden")
            );
            fs::remove_file(source.path)?;
        }
        Ok(())
    }

    #[test]
    fn unknown_records_and_metadata_do_not_hide_later_user_evidence()
    -> Result<(), Box<dyn std::error::Error>> {
        for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
            let header = if matches!(adapter, ReadAdapter::Codex) {
                format!(
                    "{}\n",
                    json!({"type":"session_meta","payload":{"id":"session"}})
                )
            } else {
                String::new()
            };
            let message = if matches!(adapter, ReadAdapter::Codex) {
                format!(
                    "{}\n",
                    json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"future garden"}],"internal_chat_message_metadata_passthrough":{"future":true}},"metadata":{"new":true}})
                )
            } else {
                user("future garden")
            };
            let unknown = json!({"type":"future_event","payload":{"kind":"future"}});
            let source = source(&format!("{header}{{}}\nnot json\n{unknown}\n{message}"))?;
            let read = adapter.receipt_events(&source, "session")?;
            assert!(read.issue.is_none());
            assert_eq!(read.events.len(), 1);
            assert_eq!(read.events[0].event.text, "future garden");
            fs::remove_file(source.path)?;
        }
        Ok(())
    }

    #[test]
    fn bounded_pages_advance_past_unknown_and_oversized_records()
    -> Result<(), Box<dyn std::error::Error>> {
        let body = format!(
            "{}{}\n{}",
            "{}\n".repeat(1100),
            "x".repeat(5 * 1024 * 1024),
            user("later garden")
        );
        let source = source(&body)?;
        let mut cursor = ReceiptCursor::default();
        let mut found = false;
        for _ in 0..8 {
            let read = ReadAdapter::Claude.receipt_page(&source, "session", cursor)?;
            if let Some(event) = read.events.first() {
                assert_eq!(event.event.text, "later garden");
                found = true;
                break;
            }
            let next = read.cursor.ok_or("no read progress")?;
            assert!(next.offset > cursor.offset);
            cursor = next;
        }
        assert!(found);
        fs::remove_file(source.path)?;
        Ok(())
    }

    #[test]
    fn only_a_long_read_ends_the_pass_and_a_page_cut_mid_record_is_not_a_partial_record()
    -> Result<(), Box<dyn std::error::Error>> {
        let filler = format!("{}\n", json!({"type":"mode","mode":"x".repeat(300_000)}));
        let start = ReceiptCursor::default();
        for (body, issue, ends) in [
            (user("garden"), None, false),
            (filler.clone(), None, true),
            ("{}\n".repeat(1100), Some(ReceiptIssue::RecordLimit), true),
            (filler.repeat(20), Some(ReceiptIssue::ByteLimit), true),
        ] {
            let source = source(&body)?;
            let read = ReadAdapter::Claude.receipt_page(&source, "session", start)?;
            fs::remove_file(source.path)?;
            assert_eq!(read.issue, issue);
            assert_eq!(read.used_the_pass(start), ends);
        }
        Ok(())
    }
}
