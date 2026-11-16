use super::{ReadAdapter, TranscriptEvent, claude, codex};
use crate::delivery::Source;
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
    UnsupportedRecord,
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
            Self::UnsupportedRecord => {
                "Native receipt contains an unsupported whole-message representation"
            }
        }
    }
    pub fn terminal(self) -> bool {
        self != Self::PartialRecord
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
    pub issue: Option<ReceiptIssue>,
}
impl ReceiptRead {
    fn refused(issue: ReceiptIssue) -> Self {
        Self {
            events: vec![],
            issue: Some(issue),
        }
    }
}

fn same_source(metadata: &Metadata, source: &Source, minimum: u64) -> bool {
    metadata.is_file()
        && metadata.dev() == source.device
        && metadata.ino() == source.inode
        && metadata.len() >= minimum
}

fn submitted_user(record: &Value) -> Result<bool, ReceiptIssue> {
    let payload = &record["payload"];
    let blocks = payload["content"]
        .as_array()
        .ok_or(ReceiptIssue::UnsupportedRecord)?;
    let provenance = &payload["internal_chat_message_metadata_passthrough"];
    if !provenance.is_null() {
        let kinds = provenance["content_item_kinds"]
            .as_array()
            .ok_or(ReceiptIssue::UnsupportedRecord)?;
        let turn = provenance["turn_id"]
            .as_str()
            .filter(|turn| !turn.is_empty())
            .ok_or(ReceiptIssue::UnsupportedRecord)?;
        if kinds.len() != blocks.len()
            || blocks.is_empty()
            || !blocks
                .iter()
                .all(|block| block["type"] == "input_text" && block["text"].is_string())
        {
            return Err(ReceiptIssue::UnsupportedRecord);
        }
        if kinds.iter().all(|kind| {
            matches!(
                kind.as_str(),
                Some("agents_md.instructions" | "environments.environment_context")
            )
        }) {
            let metadata = &record["metadata"];
            let context_metadata = metadata.as_object().is_some_and(|fields| {
                fields.iter().all(|(key, value)| match key.as_str() {
                    "client_authored" => value == false,
                    "mcp_attribution" => value == &serde_json::json!({"status":"none"}),
                    _ => false,
                })
            });
            return if metadata.is_null() || context_metadata {
                Ok(false)
            } else {
                Err(ReceiptIssue::UnsupportedRecord)
            };
        }
        let native = &record["metadata"]["retained_source"];
        if kinds.as_slice() != [Value::String("user.text".into())]
            || record["metadata"]["user_input_order"].as_u64().is_none()
            || native["complete"] != true
            || native["id"]["role"] != "user"
            || native["id"]["turn_id"].as_str() != Some(turn)
            || payload["id"].as_str().is_none_or(str::is_empty)
            || native["id"]["message_id"] != payload["id"]
        {
            return Err(ReceiptIssue::UnsupportedRecord);
        }
    } else if !record["metadata"]["retained_source"].is_null()
        || !record["metadata"]["user_input_order"].is_null()
    {
        return Err(ReceiptIssue::UnsupportedRecord);
    }
    if blocks.len() == 1 && blocks[0]["type"] == "input_text" && blocks[0]["text"].is_string() {
        Ok(true)
    } else {
        Err(ReceiptIssue::UnsupportedRecord)
    }
}

fn submission_mirror(
    record: &Value,
    prior: &mut Option<(String, Option<String>)>,
) -> Result<bool, ReceiptIssue> {
    let payload = &record["payload"];
    let (text, turn) = if payload["type"] == "user_message" {
        (payload["message"].as_str(), payload["turn_id"].as_str())
    } else if payload["type"] == "item_completed" && payload["item"]["type"] == "UserMessage" {
        let content = payload["item"]["content"]
            .as_array()
            .filter(|blocks| blocks.len() == 1)
            .ok_or(ReceiptIssue::UnsupportedRecord)?;
        if content[0]["type"] != "text" {
            return Err(ReceiptIssue::UnsupportedRecord);
        }
        (content[0]["text"].as_str(), payload["turn_id"].as_str())
    } else {
        return Ok(false);
    };
    let Some((expected, expected_turn)) = prior.take() else {
        return Err(ReceiptIssue::UnsupportedRecord);
    };
    if text != Some(expected.as_str())
        || expected_turn
            .as_deref()
            .is_some_and(|expected| Some(expected) != turn)
    {
        return Err(ReceiptIssue::UnsupportedRecord);
    }
    Ok(true)
}

impl ReadAdapter {
    fn receipt_user(self, record: &Value, session: &str) -> Result<bool, ReceiptIssue> {
        let kind = record["type"].as_str().ok_or(ReceiptIssue::InvalidRecord)?;
        match self {
            Self::Claude => {
                if record
                    .get("sessionId")
                    .is_some_and(|value| value.as_str() != Some(session))
                {
                    return Err(ReceiptIssue::SessionChanged);
                }
                if record["isSidechain"] == true {
                    return Ok(false);
                }
                if kind != "user" {
                    return if [
                        "assistant",
                        "system",
                        "summary",
                        "error",
                        "progress",
                        "queue-operation",
                        "last-prompt",
                    ]
                    .contains(&kind)
                        || claude::observer_metadata(record)
                    {
                        Ok(false)
                    } else {
                        Err(ReceiptIssue::UnsupportedRecord)
                    };
                }
                if record["sessionId"].as_str() != Some(session) {
                    return Err(ReceiptIssue::SessionChanged);
                }
                if record["isCompactSummary"] == true || record["isApiErrorMessage"] == true {
                    return Ok(false);
                }
                if record["message"]
                    .get("role")
                    .is_some_and(|role| role.as_str() != Some("user"))
                {
                    return Err(ReceiptIssue::UnsupportedRecord);
                }
                let content = &record["message"]["content"];
                if content.is_string() {
                    return Ok(true);
                }
                let blocks = content.as_array().ok_or(ReceiptIssue::UnsupportedRecord)?;
                if !blocks.is_empty() && blocks.iter().all(|block| block["type"] == "tool_result") {
                    return Ok(false);
                }
                if blocks.len() == 1 && blocks[0]["type"] == "text" && blocks[0]["text"].is_string()
                {
                    Ok(true)
                } else {
                    Err(ReceiptIssue::UnsupportedRecord)
                }
            }
            Self::Codex => {
                let payload = &record["payload"];
                if !payload.is_object() {
                    return Err(ReceiptIssue::InvalidRecord);
                }
                if kind == "session_meta" {
                    return if payload["id"].as_str() == Some(session) {
                        Ok(false)
                    } else {
                        Err(ReceiptIssue::SessionChanged)
                    };
                }
                if [
                    "turn_context",
                    "compacted",
                    "world_state",
                    "token_usage_record",
                ]
                .contains(&kind)
                {
                    return Ok(false);
                }
                if kind == "event_msg" {
                    return if [
                        "task_started",
                        "task_complete",
                        "turn_aborted",
                        "token_count",
                        "agent_message",
                        "agent_reasoning",
                        "context_compacted",
                        "error",
                        "warning",
                        "thread_settings_applied",
                    ]
                    .contains(&payload["type"].as_str().unwrap_or_default())
                        || payload["type"] == "item_completed"
                            && ["AgentMessage", "Reasoning", "ToolCall"]
                                .contains(&payload["item"]["type"].as_str().unwrap_or_default())
                    {
                        Ok(false)
                    } else {
                        Err(ReceiptIssue::UnsupportedRecord)
                    };
                }
                if kind != "response_item" {
                    return Err(ReceiptIssue::UnsupportedRecord);
                }
                if payload["type"] != "message" {
                    return if [
                        "reasoning",
                        "function_call",
                        "custom_tool_call",
                        "local_shell_call",
                        "function_call_output",
                        "custom_tool_call_output",
                        "local_shell_call_output",
                        "web_search_call",
                        "image_generation_call",
                    ]
                    .contains(&payload["type"].as_str().unwrap_or_default())
                    {
                        Ok(false)
                    } else {
                        Err(ReceiptIssue::UnsupportedRecord)
                    };
                }
                if payload["role"] == "assistant"
                    || payload["role"] == "developer"
                    || payload["role"] == "system"
                {
                    return Ok(false);
                }
                if payload["role"] != "user" {
                    return Err(ReceiptIssue::UnsupportedRecord);
                }
                submitted_user(record)
            }
        }
    }

    pub fn receipt_events(self, source: &Source, session: &str) -> io::Result<ReceiptRead> {
        const BYTES: u64 = 4 * 1024 * 1024;
        const LINE: u64 = 512 * 1024;
        let mut file = File::open(&source.path)?;
        let metadata = file.metadata()?;
        if !same_source(&metadata, source, source.offset) {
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
        file.seek(SeekFrom::Start(source.offset))?;
        let mut reader = BufReader::new(file.take(BYTES));
        let mut line = Vec::new();
        let mut offset = source.offset;
        let mut result = ReceiptRead::default();
        let mut claude = claude::transcript::Parser::for_receipts(session);
        let mut last_user = None;
        for index in 0..1024 {
            line.clear();
            let count = (&mut reader).take(LINE + 1).read_until(b'\n', &mut line)?;
            if count == 0 {
                break;
            }
            if count as u64 > LINE {
                result.issue = Some(ReceiptIssue::OversizedRecord);
                break;
            }
            if line.last() != Some(&b'\n') {
                result.issue = Some(if offset - source.offset + count as u64 == BYTES {
                    ReceiptIssue::ByteLimit
                } else {
                    ReceiptIssue::PartialRecord
                });
                break;
            }
            let start = offset;
            offset += count as u64;
            let Ok(record) = serde_json::from_slice::<Value>(&line) else {
                result.issue = Some(ReceiptIssue::InvalidRecord);
                break;
            };
            let user = if matches!(self, Self::Codex) && record["type"] == "event_msg" {
                match submission_mirror(&record, &mut last_user) {
                    Ok(true) => Ok(false),
                    Ok(false) => self.receipt_user(&record, session),
                    Err(issue) => Err(issue),
                }
            } else {
                self.receipt_user(&record, session)
            };
            match user {
                Err(issue) => {
                    result.issue = Some(issue);
                    break;
                }
                Ok(false) => (),
                Ok(true) => {
                    let events = match self {
                        Self::Claude => claude.feed(&record, start),
                        Self::Codex => codex.feed(&record, start),
                    };
                    let mut events = events.into_iter().filter(|event| event.kind == "user");
                    let Some(event) = events.next() else {
                        result.issue = Some(ReceiptIssue::UnsupportedRecord);
                        break;
                    };
                    if event.truncated || events.next().is_some() {
                        result.issue = Some(ReceiptIssue::UnsupportedRecord);
                        break;
                    }
                    if matches!(self, Self::Codex) {
                        last_user =
                            Some(
                                (
                                    event.text.clone(),
                                    record["payload"]["internal_chat_message_metadata_passthrough"]
                                        ["turn_id"]
                                        .as_str()
                                        .map(String::from),
                                ),
                            );
                    }
                    let body_v1 = match self {
                        Self::Claude => {
                            let body = claude::transcript::native_body_v1(&event.text);
                            (body != event.text).then(|| body.to_owned())
                        }
                        Self::Codex => None,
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
            if offset - source.offset == BYTES && metadata.len() > offset {
                result.issue = Some(ReceiptIssue::ByteLimit);
                break;
            }
            if index == 1023 && metadata.len() > offset {
                result.issue = Some(ReceiptIssue::RecordLimit);
            }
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
    fn check(body: &str, issue: ReceiptIssue) -> Result<(), Box<dyn std::error::Error>> {
        let source = source(body)?;
        let read = ReadAdapter::Claude.receipt_events(&source, "session")?;
        assert_eq!(read.issue, Some(issue));
        assert!(read.events.is_empty());
        fs::remove_file(source.path)?;
        Ok(())
    }
    #[test]
    fn supplied_codex_0169_submission_passes_but_context_metadata_closes_receipts() {
        let submitted = json!({"timestamp":"2026-01-01T00:00:00Z","ordinal":11,"type":"response_item","payload":{"type":"message","id":"msg-fixture","role":"user","content":[{"type":"input_text","text":"describe the synthetic garden"}],"internal_chat_message_metadata_passthrough":{"turn_id":"turn-fixture","create_time":1767225600.0,"content_item_kinds":["user.text"],"content_item_metadata":[{"provenance":{"type":"user"}}]}},"metadata":{"history_sequence":7,"sampled_through_sequence":0,"retained_source":{"id":{"message_id":"msg-fixture","turn_id":"turn-fixture","role":"user"},"revision":"retained-fixture","complete":true},"client_authored":false,"user_input_order":0,"mcp_attribution":{"status":"none"}}});
        assert_eq!(submitted_user(&submitted), Ok(true));
        let mut context = submitted.clone();
        context["payload"]["internal_chat_message_metadata_passthrough"]["content_item_kinds"] =
            json!(["agents_md.instructions"]);
        context["metadata"] = json!({"client_authored":false,"mcp_attribution":{"status":"none"}});
        assert_eq!(submitted_user(&context), Ok(false));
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
            assert_eq!(
                submitted_user(&extended),
                Err(ReceiptIssue::UnsupportedRecord),
                "{key}"
            );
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
    fn unknown_input_shapes_cannot_hide_before_a_matching_native_input()
    -> Result<(), Box<dyn std::error::Error>> {
        for record in [
            json!({"type":"future-event","message":{"role":"user","content":"different input"}}),
            json!({"type":"future-event","payload":{"text":"different input"}}),
            json!({"type":"future-event","content":"different input"}),
            json!({"type":"future-event","uuid":"native-input","body":"different input"}),
            json!({"type":"future-user-submit","body":"different input"}),
            json!({"type":"user","sessionId":"session","message":{"role":"assistant","content":"matching input"}}),
            json!({"type":"","setting":true}),
        ] {
            check(
                &format!("{record}\n{}", user("matching input")),
                ReceiptIssue::UnsupportedRecord,
            )?;
        }
        check(
            &format!(
                "{}\n{}",
                json!({"type":"future-setting","sessionId":"different","enabled":true}),
                user("matching input")
            ),
            ReceiptIssue::SessionChanged,
        )?;
        Ok(())
    }
    #[test]
    fn native_bootstrap_provenance_precedes_the_first_submitted_user()
    -> Result<(), Box<dyn std::error::Error>> {
        let header = json!({"type":"session_meta","payload":{"id":"session"}});
        let context = json!({"type":"response_item","payload":{"type":"message","id":"context","role":"user","content":[{"type":"input_text","text":"synthetic project instructions"},{"type":"input_text","text":"synthetic environment context"}],"internal_chat_message_metadata_passthrough":{"turn_id":"turn-one","content_item_kinds":["agents_md.instructions","environments.environment_context"]}}});
        let submitted = json!({"type":"response_item","payload":{"type":"message","id":"native-input","role":"user","content":[{"type":"input_text","text":"actual input"}],"internal_chat_message_metadata_passthrough":{"turn_id":"turn-one","content_item_kinds":["user.text"]}},"metadata":{"user_input_order":0,"retained_source":{"complete":true,"id":{"message_id":"native-input","turn_id":"turn-one","role":"user"}}}});
        let start =
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-one"}});
        let world = json!({"type":"world_state","payload":{"full":true,"state":{}}});
        let turn = json!({"type":"turn_context","payload":{"turn_id":"turn-one"}});
        let mirror = json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-one","item":{"type":"UserMessage","content":[{"type":"text","text":"actual input"}]}}});
        let usage = json!({"type":"token_usage_record","payload":{"session_id":"session","turn_id":"turn-one","usage":{}}});
        let source = source(&format!(
            "{header}\n{start}\n{context}\n{world}\n{turn}\n{submitted}\n{mirror}\n{usage}\n"
        ))?;
        let read = ReadAdapter::Codex.receipt_events(&source, "session")?;
        assert!(
            read.issue.is_none(),
            "structured bootstrap context was treated as submitted input: {:?}",
            read.issue
        );
        assert_eq!(read.events.len(), 1);
        assert_eq!(read.events[0].event.text, "actual input");
        for index in 0..10 {
            let mut invalid = if index < 3 {
                context.clone()
            } else {
                submitted.clone()
            };
            match index {
                0 => {
                    invalid["payload"]["internal_chat_message_metadata_passthrough"]["content_item_kinds"]
                        [0] = json!("user.text")
                }
                1 => invalid["metadata"] = json!({"user_input_order":0}),
                2 => {
                    invalid["payload"]["internal_chat_message_metadata_passthrough"]["content_item_kinds"] =
                        json!(["agents_md.instructions"])
                }
                3 => {
                    invalid["metadata"]["retained_source"]["id"]["message_id"] = json!("different")
                }
                4 => invalid["metadata"]["retained_source"]["complete"] = json!(false),
                5 => invalid["metadata"]["retained_source"]["id"]["turn_id"] = json!("different"),
                6 => invalid["metadata"]["retained_source"]["id"]["role"] = json!("assistant"),
                7 => invalid["metadata"] = Value::Null,
                8 => invalid["metadata"]["user_input_order"] = json!("not-an-order"),
                _ => invalid["payload"]["internal_chat_message_metadata_passthrough"] = Value::Null,
            }
            fs::write(&source.path, format!("{header}\n{invalid}\n{submitted}\n"))?;
            let read = ReadAdapter::Codex.receipt_events(&source, "session")?;
            assert!(read.events.is_empty());
            assert_eq!(read.issue, Some(ReceiptIssue::UnsupportedRecord));
        }
        fs::write(&source.path, format!("{header}\n{mirror}\n{submitted}\n"))?;
        let read = ReadAdapter::Codex.receipt_events(&source, "session")?;
        assert!(read.events.is_empty());
        assert_eq!(read.issue, Some(ReceiptIssue::UnsupportedRecord));
        let mut literal = submitted.clone();
        literal["payload"]["content"][0]["text"] =
            json!("agents_md.instructions environments.environment_context");
        fs::write(&source.path, format!("{header}\n{literal}\n{submitted}\n"))?;
        let read = ReadAdapter::Codex.receipt_events(&source, "session")?;
        assert_eq!(read.events.len(), 2);
        assert_eq!(
            read.events[0].event.text,
            "agents_md.instructions environments.environment_context"
        );
        fs::remove_file(source.path)?;
        Ok(())
    }
    #[test]
    fn resumed_context_metadata_is_not_a_submitted_input() -> Result<(), Box<dyn std::error::Error>>
    {
        let header = json!({"type":"session_meta","payload":{"id":"session"}});
        let context = json!({"type":"response_item","payload":{"type":"message","id":"context","role":"user","content":[{"type":"input_text","text":"synthetic changed instructions"}],"internal_chat_message_metadata_passthrough":{"turn_id":"turn","content_item_kinds":["agents_md.instructions"]}},"metadata":{"client_authored":false,"mcp_attribution":{"status":"none"}}});
        let input = json!({"type":"response_item","payload":{"type":"message","id":"native-input","role":"user","content":[{"type":"input_text","text":"actual destination input"}],"internal_chat_message_metadata_passthrough":{"turn_id":"turn","content_item_kinds":["user.text"]}},"metadata":{"user_input_order":2,"retained_source":{"complete":true,"id":{"message_id":"native-input","turn_id":"turn","role":"user"}}}});
        let source = source(&format!("{header}\n{context}\n{input}\n"))?;
        let read = ReadAdapter::Codex.receipt_events(&source, "session")?;
        assert!(read.issue.is_none(), "{:?}", read.issue);
        assert_eq!(read.events.len(), 1);
        assert_eq!(read.events[0].event.text, "actual destination input");
        for index in 0..6 {
            let mut invalid = context.clone();
            match index {
                0 => invalid["metadata"]["user_input_order"] = json!(0),
                1 => invalid["metadata"]["retained_source"] = json!({"complete":true}),
                2 => invalid["metadata"]["client_authored"] = json!(true),
                3 => invalid["metadata"]["mcp_attribution"]["status"] = json!("attributed"),
                4 => invalid["metadata"]["unknown"] = json!(false),
                _ => {
                    invalid["payload"]["internal_chat_message_metadata_passthrough"]["content_item_kinds"] =
                        json!(["user.text"])
                }
            }
            fs::write(&source.path, format!("{header}\n{invalid}\n{input}\n"))?;
            let read = ReadAdapter::Codex.receipt_events(&source, "session")?;
            assert!(read.events.is_empty());
            assert_eq!(read.issue, Some(ReceiptIssue::UnsupportedRecord));
        }
        fs::remove_file(source.path)?;
        Ok(())
    }
    #[test]
    fn record_and_byte_limits_refuse_unreachable_later_input()
    -> Result<(), Box<dyn std::error::Error>> {
        let notice = format!(
            "{}\n",
            json!({"type":"system","subtype":"session_start","sessionId":"session"})
        );
        check(
            &(notice.repeat(1024) + &user("later match")),
            ReceiptIssue::RecordLimit,
        )?;
        let large = format!(
            "{}\n",
            json!({"type":"assistant","sessionId":"session","message":{"content":"a".repeat(500_000)}})
        );
        check(
            &(large.repeat(9) + &user("later match")),
            ReceiptIssue::ByteLimit,
        )?;
        check(
            &(user(&"a".repeat(524_288)) + &user("later match")),
            ReceiptIssue::OversizedRecord,
        )?;
        Ok(())
    }
    #[test]
    fn invalid_and_unsupported_records_never_disappear_before_later_input()
    -> Result<(), Box<dyn std::error::Error>> {
        for (prefix, issue) in [
            ("not json\n", ReceiptIssue::InvalidRecord),
            ("{}\n", ReceiptIssue::InvalidRecord),
            (
                "{\"type\":\"unknown_input_representation\"}\n",
                ReceiptIssue::UnsupportedRecord,
            ),
        ] {
            check(&(prefix.to_string() + &user("later match")), issue)?;
        }
        let multi = format!(
            "{}\n",
            json!({"type":"user","sessionId":"session","message":{"content":[{"type":"text","text":"\n\n<pasted_content id=\"c1\">\nmatched\n</pasted_content id=\"c1\">\n"},{"type":"text","text":"extra input"}]}})
        );
        check(&(multi + &user("matched")), ReceiptIssue::UnsupportedRecord)?;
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
    fn whole_message_wrapper_has_versioned_body_and_unchanged_native_evidence()
    -> Result<(), Box<dyn std::error::Error>> {
        let raw = "\n\n<pasted_content id=\"c1\">\nbody   \n</pasted_content id=\"c1\">\n";
        let source = source(&(user(raw) + &user(&("prefix".to_owned() + raw))))?;
        let read = ReadAdapter::Claude.receipt_events(&source, "session")?;
        assert!(read.issue.is_none());
        assert_eq!(read.events[0].event.text, raw);
        assert_eq!(read.events[0].body_v1.as_deref(), Some("body   "));
        assert!(read.events[1].body_v1.is_none());
        fs::remove_file(source.path)?;
        Ok(())
    }
}
