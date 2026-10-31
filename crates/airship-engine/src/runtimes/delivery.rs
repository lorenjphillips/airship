use super::{Observation, ReadAdapter, TranscriptEvent, claude, codex};
use crate::delivery::Source;
use serde_json::Value;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::Path,
    time::Duration,
};

impl ReadAdapter {
    pub fn first_input_ready(self, frame: &str, observation: &Observation) -> bool {
        match self {
            Self::Claude => false,
            Self::Codex => {
                observation.session_id.is_none()
                    && observation.transcript.is_none()
                    && observation.turn_active.is_none()
                    && observation.last_message.is_empty()
                    && observation.activity == "idle"
                    && observation.blocked.is_none()
                    && codex::screen::first_input_ready(frame)
            }
        }
    }

    pub(super) fn recorded_turn_active(
        self,
        input: &super::ReadInput<'_>,
    ) -> Result<Option<bool>, super::AdapterError> {
        let state = input.state;
        if matches!(self, Self::Claude) && state["hooks_disabled"] != true {
            match state["state"].as_str() {
                Some("idle") => return Ok(Some(false)),
                Some("working" | "compacting" | "ended") => return Ok(Some(true)),
                Some("waiting") => {
                    return Err(crate::moves::session::error(
                        "move waits for the runtime dialog to close",
                    ));
                }
                _ => {}
            }
        }
        if matches!(self, Self::Codex) {
            let active = state["observation"]["turn_active"].as_bool();
            return Ok(active
                .map(|active| active || state["complete"] != true)
                .or_else(|| state["observation"]["transcript"].as_str().map(|_| true)));
        }
        let Some(path) = state["observation"]["transcript"].as_str() else {
            return Ok(None);
        };
        let config = input
            .config
            .canonicalize()
            .map_err(crate::moves::session::error)?;
        let path = Path::new(path)
            .canonicalize()
            .map_err(crate::moves::session::error)?;
        if !path.starts_with(config.join("projects")) {
            return Err(crate::moves::session::error(
                "transcript escapes runtime home",
            ));
        }
        let mut file = File::open(&path).map_err(crate::moves::session::error)?;
        let before = file.metadata().map_err(crate::moves::session::error)?;
        let stamp = super::SourceStamp::new(&before);
        let offset = before.len().saturating_sub(256 * 1024);
        file.seek(SeekFrom::Start(offset))
            .map_err(crate::moves::session::error)?;
        let mut bytes = Vec::new();
        file.take(256 * 1024)
            .read_to_end(&mut bytes)
            .map_err(crate::moves::session::error)?;
        if super::SourceStamp::at(&path).as_ref() != Some(&stamp) {
            return Ok(Some(true));
        }
        let mut lines: Vec<_> = bytes
            .split(|byte| *byte == b'\n')
            .skip(usize::from(offset > 0))
            .collect();
        if bytes.last() != Some(&b'\n') {
            return Ok(Some(true));
        }
        lines.pop();
        for line in lines.into_iter().rev() {
            let Ok(record) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            if record["sessionId"].as_str() != input.expected_session
                || record["isSidechain"] == true
            {
                continue;
            }
            match record["type"].as_str() {
                Some("assistant") => {
                    return Ok(Some(record["message"]["stop_reason"] != "end_turn"));
                }
                Some("user") => return Ok(Some(true)),
                _ => {}
            }
        }
        Ok(Some(true))
    }

    pub fn retained_transcript(
        self,
        config: &Path,
        cwd: &Path,
        session: &str,
    ) -> crate::storage::Result<Option<std::path::PathBuf>> {
        let valid = match self {
            Self::Claude => claude::session::valid_id(session),
            Self::Codex => codex::session::valid_id(session),
        };
        if !valid {
            return Err(crate::storage::Error::DeliveryCode("invalid_value"));
        }
        match self {
            Self::Claude => Ok(claude::session::transcript(config, session, cwd, None)),
            Self::Codex => {
                let deadline = std::time::Instant::now() + Duration::from_millis(250);
                let mut remaining = 50_000usize;
                let mut directories = vec![config.join("sessions")];
                let mut found = None;
                while let Some(directory) = directories.pop() {
                    let entries = match std::fs::read_dir(&directory) {
                        Ok(entries) => entries,
                        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(failure) => return Err(failure.into()),
                    };
                    for entry in entries {
                        if remaining == 0 || std::time::Instant::now() >= deadline {
                            return Err(crate::storage::Error::StoreBusy);
                        }
                        remaining -= 1;
                        let entry = entry?;
                        let kind = entry.file_type()?;
                        if kind.is_symlink() {
                            continue;
                        }
                        if kind.is_dir() {
                            directories.push(entry.path());
                            continue;
                        }
                        if !kind.is_file()
                            || !entry
                                .file_name()
                                .to_str()
                                .is_some_and(|name| name.contains(session))
                        {
                            continue;
                        }
                        let path = entry.path();
                        let Some(metadata) = codex::session::metadata(&path) else {
                            continue;
                        };
                        if metadata["id"].as_str() != Some(session) {
                            continue;
                        }
                        if !path.extension().is_some_and(|extension| extension == "zst")
                            && metadata["cwd"]
                                .as_str()
                                .and_then(|path| Path::new(path).canonicalize().ok())
                                != cwd.canonicalize().ok()
                        {
                            continue;
                        }
                        if found.is_some() {
                            return Err(crate::storage::Error::DeliveryCode("invalid_value"));
                        }
                        found = Some(path);
                    }
                }
                Ok(found)
            }
        }
    }
    pub fn read_transcript(
        self,
        path: &Path,
        session: &str,
    ) -> crate::storage::Result<crate::delivery::transcript::Snapshot> {
        match self {
            Self::Claude => {
                let mut parser = claude::transcript::Parser::for_transcript(session);
                crate::delivery::transcript::read(path, session, |record, offset| {
                    parser.feed(record, offset)
                })
            }
            Self::Codex => {
                let mut parser = codex::transcript::Parser::for_transcript(session);
                crate::delivery::transcript::read(path, session, |record, offset| {
                    parser.feed(record, offset)
                })
            }
        }
    }
    pub fn attachment_support(self) -> Value {
        match self {
            Self::Claude | Self::Codex => {
                serde_json::json!({"files":true,"images":true,"delivery":"host_reference","max_file_bytes":20*1024*1024,"max_total_bytes":50*1024*1024,"max_count":10})
            }
        }
    }
    pub fn attachment_text(
        self,
        original: &str,
        attachments: &[crate::delivery::attachments::Attachment],
    ) -> String {
        let mut text = crate::delivery::attachments::native_text(original, attachments);
        if !attachments.is_empty() {
            text.push_str(match self {Self::Claude=>" Use Read on these host paths.",Self::Codex if attachments.iter().any(|attachment|attachment.kind=="image")=>" Use the local-image tool for image references and native file tools for other paths.",Self::Codex=>" Use native file tools on these host paths."});
        }
        text
    }
    pub fn delivery_delay(self) -> Duration {
        match self {
            Self::Claude => Duration::from_millis(400),
            Self::Codex => Duration::from_millis(600),
        }
    }
    pub fn delivery_screen(self, frame: &str, observation: &mut Observation, now: i64) {
        match self {
            Self::Claude => {
                observation.blocked = claude::screen::detect(frame, now);
                observation.draft = claude::screen::input_draft(frame);
            }
            Self::Codex => {
                observation.blocked = codex::screen::detect(frame, now);
                observation.draft = codex::screen::input_draft(frame);
                if codex::screen::busy(frame) {
                    observation.turn_active = Some(true);
                }
            }
        }
    }
    pub fn dialog_position(self, frame: &str, count: usize) -> Option<usize> {
        (1..=count.min(32)).find(|choice| self.dialog_key(frame, *choice) == Some("Enter"))
    }
    pub fn interrupt_complete(self, frame: &str) -> bool {
        let (busy, marker) = match self {
            Self::Claude => (claude::screen::busy(frame), "❯"),
            Self::Codex => (codex::screen::busy(frame), "›"),
        };
        !busy
            && frame
                .lines()
                .rev()
                .take(25)
                .any(|line| line.trim_start().starts_with(marker))
    }
    pub fn dialog_key(self, frame: &str, choice: usize) -> Option<&'static str> {
        match self {
            Self::Claude => claude::screen::dialog_key(frame, choice),
            Self::Codex => codex::screen::dialog_key(frame, choice),
        }
    }
    pub fn receipt_events(
        self,
        source: &Source,
        session: &str,
    ) -> std::io::Result<Vec<(Source, TranscriptEvent)>> {
        let mut file = File::open(Path::new(&source.path))?;
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.dev() != source.device
            || metadata.ino() != source.inode
            || metadata.len() < source.offset
        {
            return Ok(vec![]);
        }
        let session_header = if matches!(self, Self::Codex) {
            let mut header = Vec::new();
            (&mut BufReader::new(&file))
                .take(512 * 1024 + 1)
                .read_until(b'\n', &mut header)?;
            let record = serde_json::from_slice::<Value>(&header).ok();
            if record.as_ref().is_none_or(|record| {
                record["type"] != "session_meta"
                    || record["payload"]["id"].as_str() != Some(session)
            }) {
                return Ok(vec![]);
            }
            record
        } else {
            None
        };
        file.seek(SeekFrom::Start(source.offset))?;
        let mut reader = BufReader::new(file.take(4 * 1024 * 1024));
        let mut line = Vec::new();
        let mut offset = source.offset;
        let mut events = Vec::new();
        let mut claude = claude::transcript::Parser::new(session);
        let mut codex = codex::transcript::Parser::new(session);
        if let Some(header) = session_header {
            let _ = codex.feed(&header, 0);
        }
        for _ in 0..1024 {
            line.clear();
            let count = (&mut reader)
                .take(512 * 1024 + 1)
                .read_until(b'\n', &mut line)?;
            if count == 0 {
                break;
            }
            if count > 512 * 1024 || line.last() != Some(&b'\n') {
                break;
            }
            let start = offset;
            offset += count as u64;
            let Ok(record) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            if matches!(self, Self::Claude) && record["sessionId"].as_str() != Some(session) {
                continue;
            }
            let native = match self {
                Self::Claude => claude.feed(&record, start),
                Self::Codex => codex.feed(&record, start),
            };
            for event in native {
                let mut observed = source.clone();
                observed.offset = start;
                events.push((observed, event));
            }
        }
        let after = reader.get_ref().get_ref().metadata()?;
        if after.dev() != source.device || after.ino() != source.inode || after.len() < offset {
            return Ok(vec![]);
        }
        Ok(events)
    }
}

#[cfg(test)]
mod receipt_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn codex_tail_receipts_bind_the_validated_header_and_exclude_prior_input()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-receipt-{}",
            crate::operations::random_hex(8)?
        ));
        std::fs::create_dir(&root)?;
        let path = root.join("rollout.jsonl");
        let session = "87654321-4321-4321-8321-123456789abc";
        let header = serde_json::json!({"type":"session_meta","payload":{"id":session}});
        let input = serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"exact move continuation"}]}});
        let prefix = format!("{header}\n{input}\n");
        std::fs::write(&path, &prefix)?;
        let metadata = std::fs::metadata(&path)?;
        let source = Source {
            path: path.display().to_string(),
            device: metadata.dev(),
            inode: metadata.ino(),
            offset: prefix.len() as u64,
        };
        assert!(
            ReadAdapter::Codex
                .receipt_events(&source, session)?
                .is_empty()
        );
        let mut file = std::fs::OpenOptions::new().append(true).open(&path)?;
        writeln!(file, "{input}")?;
        drop(file);
        let events = ReadAdapter::Codex.receipt_events(&source, session)?;
        assert_eq!(events.iter().filter(|(_,event)|event.kind=="user" && event.text=="exact move continuation").count(), 1);
        assert!(
            events
                .iter()
                .all(|(receipt, _)| receipt.offset >= source.offset)
        );
        assert!(
            ReadAdapter::Codex
                .receipt_events(&source, "87654321-4321-4321-8321-000000000000")?
                .is_empty()
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
