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

fn rendered_rows(text: &str, width: u32) -> Option<Vec<String>> {
    let width = u16::try_from(width)
        .ok()
        .filter(|width| (3..=4096).contains(width))?;
    let mut parser = vt100::Parser::new(120, width, 0);
    parser.process(text.as_bytes());
    let mut rows: Vec<_> = parser
        .screen()
        .rows(0, width)
        .map(|row| row.trim_end_matches(' ').to_owned())
        .collect();
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    Some(rows)
}

fn rendered_input(text: &str, marker: char, width: u32, indent: &str) -> Option<Vec<String>> {
    let rows = rendered_rows(
        &format!("{marker} {}", text.replace('\n', &format!("\r\n{indent}"))),
        width,
    )?;
    rows.first()
        .is_some_and(|row| row.starts_with(marker))
        .then_some(rows)
}

impl ReadAdapter {
    pub fn session_uncreated(
        self,
        config: &Path,
        session: Option<&str>,
        cwd: &Path,
        started: u64,
    ) -> crate::storage::Result<bool> {
        let (valid, mut directories) = match self {
            Self::Claude => (
                session.is_none_or(claude::session::valid_id),
                vec![config.join("projects")],
            ),
            Self::Codex => (
                session.is_none_or(codex::session::valid_id),
                vec![config.join("sessions"), config.join("archived_sessions")],
            ),
        };
        if !valid {
            return Err(crate::storage::Error::DeliveryCode("invalid_value"));
        }
        let deadline = std::time::Instant::now() + Duration::from_millis(250);
        let cwd = cwd.canonicalize()?;
        let mut remaining = 50_000usize;
        while let Some(directory) = directories.pop() {
            match std::fs::symlink_metadata(&directory) {
                Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
                Ok(_) => return Ok(false),
                Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => continue,
                Err(failure) => return Err(failure.into()),
            }
            for entry in std::fs::read_dir(directory)? {
                if remaining == 0 || std::time::Instant::now() >= deadline {
                    return Err(crate::storage::Error::StoreBusy);
                }
                remaining -= 1;
                let entry = entry?;
                if entry
                    .file_name()
                    .to_str()
                    .is_none_or(|name| session.is_some_and(|session| name.contains(session)))
                {
                    return Ok(false);
                }
                let kind = entry.file_type()?;
                if kind.is_symlink() {
                    return Ok(false);
                }
                if kind.is_dir() {
                    directories.push(entry.path());
                } else if session.is_none() {
                    if !kind.is_file() {
                        return Ok(false);
                    }
                    let modified = entry
                        .metadata()?
                        .modified()?
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_err(|_| crate::storage::Error::InvalidRequest("native_timestamp"))?
                        .as_secs();
                    if modified < started {
                        continue;
                    }
                    let unrelated = match self {
                        Self::Claude => false,
                        Self::Codex => codex::session::metadata(&entry.path())
                            .and_then(|metadata| {
                                metadata["cwd"].as_str().map(std::path::PathBuf::from)
                            })
                            .and_then(|path| path.canonicalize().ok())
                            .is_some_and(|path| path != cwd),
                    };
                    if !unrelated {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    pub fn pasted_input_matches(self, frame: &str, text: &str, width: u32) -> bool {
        self.pasted_input_frame(frame, text, width).is_some()
    }

    pub fn pasted_input_frame(self, frame: &str, text: &str, width: u32) -> Option<String> {
        let visible = match self {
            Self::Claude => claude::screen::visible(frame, true),
            Self::Codex => codex::screen::visible(frame, true),
        };
        let Some(rows) = rendered_rows(&visible.replace('\n', "\r\n"), width) else {
            return None;
        };
        let lines: Vec<_> = rows.iter().map(String::as_str).collect();
        for start in (0..lines.len()).rev().filter(|index| {
            lines[*index]
                .trim_start_matches([' ', '│'])
                .starts_with(['❯', '›', '>'])
        }) {
            let line = lines[start].trim_start_matches([' ', '│']);
            let Some(marker) = line.chars().next() else {
                return None;
            };
            for indent in ["  ", ""] {
                let displayed = line
                    .strip_prefix(marker)
                    .and_then(|line| line.strip_prefix(' '))
                    .unwrap_or("");
                let collapsed = match self {
                    Self::Claude => displayed
                        .strip_prefix("[Pasted text #")
                        .and_then(|value| value.strip_suffix(']'))
                        .is_some_and(|value| {
                            let (id, count) = value
                                .split_once(" +")
                                .map_or((value, None), |(id, count)| (id, Some(count)));
                            id.parse::<u32>().is_ok_and(|id| id > 0)
                                && match count {
                                    Some(count) => {
                                        count
                                            .strip_suffix(" lines")
                                            .and_then(|count| count.parse::<usize>().ok())
                                            == Some(
                                                text.bytes().filter(|byte| *byte == b'\n').count(),
                                            )
                                    }
                                    None => !text.contains('\n'),
                                }
                        }),
                    Self::Codex => displayed
                        .strip_prefix("[Pasted Content ")
                        .and_then(|value| value.strip_suffix(" chars]"))
                        .and_then(|value| value.parse::<usize>().ok())
                        .is_some_and(|count| count == text.chars().count()),
                };
                let Some(expected) = rendered_input(
                    if collapsed { displayed } else { text },
                    marker,
                    width,
                    indent,
                ) else {
                    continue;
                };
                let end = start + expected.len();
                if end > lines.len()
                    || !expected.iter().enumerate().all(|(offset, expected)| {
                        if offset == 0 {
                            line == expected
                        } else {
                            lines[start + offset] == expected
                        }
                    })
                {
                    continue;
                }
                if lines[end..].iter().any(|line| {
                    line.trim_start_matches([' ', '│'])
                        .starts_with(['❯', '›', '>'])
                }) {
                    continue;
                }
                if lines[end..].iter().all(|line| line.trim().is_empty())
                    || lines[end..]
                        .iter()
                        .find(|line| !line.trim().is_empty())
                        .is_some_and(|line| {
                            line.trim_start().starts_with("? for shortcuts")
                                || line
                                    .trim()
                                    .chars()
                                    .all(|character| "─━═└┘╰╯│ ".contains(character))
                        })
                {
                    let mut remaining = lines[..start].join("\n");
                    if !remaining.is_empty() {
                        remaining.push('\n');
                    }
                    remaining.push(marker);
                    remaining.push_str(" \n");
                    remaining.push_str(&lines[end..].join("\n"));
                    return Some(remaining);
                }
            }
        }
        None
    }

    pub fn first_input_ready(self, frame: &str, observation: &Observation) -> bool {
        if !observation.draft.is_empty() {
            return false;
        }
        match self {
            Self::Claude => {
                observation.transcript.is_none()
                    && observation.turn_active != Some(true)
                    && observation.activity == "idle"
                    && observation.blocked.is_none()
                    && claude::screen::first_input_ready(frame)
            }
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
                if claude::screen::busy(frame) {
                    observation.turn_active = Some(true);
                    observation.activity = "working".into();
                }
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
    fn unused_session_requires_absence_across_native_storage()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-unused-{}",
            crate::operations::random_hex(8)?
        ));
        let session = "87654321-4321-4321-8321-123456789abc";
        std::fs::create_dir(&root)?;
        for (adapter, directory) in [
            (ReadAdapter::Claude, "projects"),
            (ReadAdapter::Codex, "sessions"),
        ] {
            assert!(adapter.session_uncreated(&root, Some(session), &root, 0)?);
            assert!(
                adapter
                    .session_uncreated(&root, Some("../invalid"), &root, 0)
                    .is_err()
            );
            let nested = root.join(directory).join("nested");
            std::fs::create_dir_all(&nested)?;
            assert!(adapter.session_uncreated(&root, Some(session), &root, 0)?);
            assert!(adapter.session_uncreated(&root, None, &root, 0)?);
            let native = nested.join(format!("native-{session}.jsonl"));
            std::fs::write(&native, "incomplete native output")?;
            assert!(!adapter.session_uncreated(&root, Some(session), &root, 0)?);
            assert!(!adapter.session_uncreated(&root, None, &root, 0)?);
            std::fs::remove_file(native)?;
            let link = nested.join("unverifiable");
            std::os::unix::fs::symlink(&root, &link)?;
            assert!(!adapter.session_uncreated(&root, Some(session), &root, 0)?);
            assert!(!adapter.session_uncreated(&root, None, &root, 0)?);
            std::fs::remove_file(link)?;
            assert!(adapter.session_uncreated(&root, Some(session), &root, 0)?);
            if matches!(adapter, ReadAdapter::Codex) {
                let archive = root.join("archived_sessions");
                std::fs::create_dir(&archive)?;
                std::fs::write(
                    archive.join(format!("rollout-{session}.jsonl")),
                    "incomplete archived native output",
                )?;
                assert!(!adapter.session_uncreated(&root, Some(session), &root, 0)?);
                assert!(!adapter.session_uncreated(&root, None, &root, 0)?);
            }
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn pasted_composer_projection_preserves_native_rendering() {
        for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
            assert!(adapter.pasted_input_matches("❯ exact input\n", "exact input", 80));
            assert!(adapter.pasted_input_matches("❯ first\n  second\n", "first\nsecond", 80));
            assert!(adapter.pasted_input_matches("❯ abcdef\nghijkl\n", "abcdefghijkl", 8));
            assert!(adapter.pasted_input_matches("❯ quote\n  > quoted\n", "quote\n> quoted", 80));
            assert!(adapter.pasted_input_matches("❯ 界界界\n界界界界\n", "界界界界界界界", 8));
            assert!(adapter.pasted_input_matches("❯   input\n", "  input  \n", 80));
            assert!(adapter.pasted_input_matches("❯       code\n", "\tcode", 80));
            assert!(adapter.pasted_input_matches("❯ \tcode\n", "\tcode", 80));
            assert!(adapter.pasted_input_matches("› exact input\n\n  ? for shortcuts                                  94% context left\n", "exact input", 80));
            let collapsed = match adapter {
                ReadAdapter::Claude => "❯ [Pasted text #1 +1 lines]\n",
                ReadAdapter::Codex => "› [Pasted Content 12 chars]\n",
            };
            assert!(adapter.pasted_input_matches(collapsed, "first\nsecond", 80));
            if matches!(adapter, ReadAdapter::Claude) {
                assert!(adapter.pasted_input_matches(
                    "❯ [Pasted text #2]\n",
                    "long single line",
                    80
                ));
                assert!(!adapter.pasted_input_matches(
                    "❯ [Pasted text #1 +2 lines]\n",
                    "first\nsecond",
                    80
                ));
            }
            for frame in [
                "❯ changed input\n",
                "❯ \n",
                "❯ exact input\n  extra input\n",
                "❯ exact input suffix\n",
            ] {
                assert!(
                    !adapter.pasted_input_matches(frame, "exact input", 80),
                    "{frame}"
                );
            }
            assert!(!adapter.pasted_input_matches("❯ first\n  altered\n", "first\nsecond", 80));
            assert!(!adapter.pasted_input_matches("❯ [Pasted text]\n", "first\nsecond", 80));
            let long = "alpha\nbeta\ngamma\ndelta\nepsilon\nzeta\neta";
            let frame = "❯ alpha\n  beta\n  gamma\n  delta\n  epsilon\n  zeta\n  eta\n";
            assert_eq!(
                adapter.pasted_input_frame(frame, long, 80).as_deref(),
                Some("❯ \n")
            );
        }
    }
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
