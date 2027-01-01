use super::composer::{Composer, display_characters};
use super::{Observation, ReadAdapter, claude, codex};
use serde_json::Value;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    time::Duration,
};

#[derive(Debug, PartialEq, Eq)]
pub enum InputRender {
    Ready(String),
    Pending(String),
    Mismatch,
}

pub(crate) fn composer_region(
    frame: &str,
    prefix: fn(&str) -> Option<(&str, &str)>,
    footer: fn(&[&str]) -> bool,
) -> Option<Composer> {
    let lines: Vec<_> = frame.lines().collect();
    let start = lines.iter().rposition(|line| prefix(line).is_some())?;
    let (marker, first) = prefix(lines[start])?;
    let end = (start + 1..lines.len())
        .find(|index| {
            lines[*index..].iter().any(|line| !line.trim().is_empty()) && footer(&lines[*index..])
        })
        .unwrap_or(lines.len());
    let text = std::iter::once(first)
        .chain(lines[start + 1..end].iter().copied())
        .collect::<Vec<_>>()
        .join("\n");
    let cleared = lines[..start]
        .iter()
        .copied()
        .chain(std::iter::once(marker))
        .chain(lines[end..].iter().copied())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    Some(Composer {
        text,
        cleared,
        scrolled: None,
    })
}

impl ReadAdapter {
    pub fn receipt_rule(self) -> crate::delivery::ReceiptRule {
        crate::delivery::ReceiptRule::NativeWhitespaceV1
    }
    pub fn session_uncreated(
        self,
        config: &Path,
        session: Option<&str>,
        cwd: &Path,
        started: u64,
    ) -> crate::storage::Result<bool> {
        let (valid, mut directories) = match self {
            Self::Antigravity => return Ok(false),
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
                        Self::Claude | Self::Antigravity => false,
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
        if !(3..=4096).contains(&width) {
            return None;
        }
        match self.input_render(frame, text) {
            InputRender::Ready(frame) => Some(frame),
            _ => None,
        }
    }

    pub fn input_render_mismatch(self, frame: &str, text: &str) -> ([u8; 32], Option<[usize; 3]>) {
        use sha2::Digest;
        let Some(composer) = self.composer_input(frame) else {
            return (sha2::Sha256::digest(frame).into(), None);
        };
        let expected = display_characters(text);
        let actual = display_characters(&composer.text);
        let first_diff = expected
            .chars()
            .zip(actual.chars())
            .take_while(|(a, b)| a == b)
            .count();
        let counts = [expected.chars().count(), actual.chars().count(), first_diff];
        (
            sha2::Sha256::digest(&actual).into(),
            (expected != actual).then_some(counts),
        )
    }

    pub fn input_render(self, frame: &str, text: &str) -> InputRender {
        let Some(composer) = self.composer_input(frame) else {
            return InputRender::Mismatch;
        };
        let expected = display_characters(text);
        if expected.is_empty() {
            return InputRender::Mismatch;
        }
        let collapsed = match self {
            Self::Antigravity => false,
            Self::Claude => claude::screen::pasted_summary(composer.text.trim(), text),
            Self::Codex => codex::screen::pasted_summary(composer.text.trim(), text),
        };
        let actual = display_characters(&composer.text);
        if collapsed || actual == expected || composer.shows_tail_of(text) {
            InputRender::Ready(composer.cleared)
        } else if expected.starts_with(&actual) {
            InputRender::Pending(composer.cleared)
        } else {
            InputRender::Mismatch
        }
    }

    pub fn echoes(self, frame: &str, message: &crate::delivery::Message) -> bool {
        let text = self.attachment_text(&message.text, &message.attachments);
        matches!(self.input_render(frame, &text), InputRender::Ready(_))
    }

    pub(crate) fn composer_input(self, frame: &str) -> Option<Composer> {
        match self {
            Self::Claude => claude::composer::composer_input(frame),
            Self::Codex => codex::screen::composer_input(frame),
            Self::Antigravity => None,
        }
    }

    pub fn paste_render_pending(self, frame: &str) -> bool {
        match self {
            Self::Antigravity => false,
            Self::Claude => {
                claude::screen::input_draft(frame).is_empty()
                    && claude::screen::first_input_ready(frame)
            }
            Self::Codex => codex::screen::empty_composer(frame),
        }
    }

    pub fn first_input_ready(self, frame: &str, observation: &Observation) -> bool {
        if !observation.draft.is_empty() {
            return false;
        }
        match self {
            Self::Antigravity => false,
            Self::Claude => {
                observation.turn_active != Some(true)
                    && observation.activity == "idle"
                    && observation.blocked.is_none()
                    && claude::screen::first_input_ready(frame)
            }
            Self::Codex => {
                observation.turn_active != Some(true)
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
        if state["complete"] == true
            && input.expected_session.is_some()
            && state["observation"]["turn_active"] == false
            && matches!(
                state["observation"]["activity"].as_str(),
                Some("idle" | "asked")
            )
            && state["observation"]["blocked"].is_null()
            && state["observation"]["session_id"].as_str() == input.expected_session
            && self
                .composer_input(input.frame)
                .is_some_and(|composer| composer.text.trim().is_empty())
        {
            return Ok(Some(false));
        }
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
            Self::Antigravity => super::antigravity::session::valid_id(session),
            Self::Claude => claude::session::valid_id(session),
            Self::Codex => codex::session::valid_id(session),
        };
        if !valid {
            return Err(crate::storage::Error::DeliveryCode("invalid_value"));
        }
        match self {
            Self::Antigravity => Ok(super::antigravity::transcript::path(config, session)),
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
        window: crate::delivery::transcript::Window,
    ) -> crate::storage::Result<crate::delivery::transcript::Snapshot> {
        self.read_chat(path, session, window, None)
    }

    pub fn attachment_support(self) -> Value {
        match self {
            Self::Antigravity => {
                serde_json::json!({"files":false,"images":false,"delivery":"unsupported","max_count":0})
            }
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
            text.push_str(match self {Self::Claude=>" Use Read on these host paths.",Self::Codex if attachments.iter().any(|attachment|attachment.kind=="image")=>" Use the local-image tool for image references and native file tools for other paths.",Self::Antigravity=>"",Self::Codex=>" Use native file tools on these host paths."});
        }
        text
    }
    pub fn delivery_delay(self) -> Duration {
        match self {
            Self::Antigravity => Duration::from_millis(600),
            Self::Claude => Duration::from_millis(400),
            Self::Codex => Duration::from_millis(600),
        }
    }
    pub fn delivery_screen(self, frame: &str, observation: &mut Observation, now: i64) {
        match self {
            Self::Antigravity => {
                observation.activity = "unknown".into();
                observation.turn_active = None;
            }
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
}

#[cfg(test)]
mod receipt_tests {
    use super::*;
    use crate::delivery::Source;
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;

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
    fn native_hanging_indent_does_not_change_visible_payload() {
        let frame = "❯\u{a0}/fixture/abcdefghijk\n  lmnopqrstuvwxyz\n────────────────────────\n? for shortcuts\n";
        assert!(ReadAdapter::Claude.pasted_input_matches(
            frame,
            "/fixture/abcdefghijklmnopqrstuvwxyz",
            24
        ));
    }

    #[test]
    fn collapsed_paste_accepts_native_transient_footer_without_discarding_input()
    -> Result<(), String> {
        let text = "first\nsecond\nthird\nfourth\nfifth\nsixth";
        for hint in [
            "  paste again to expand",
            "  ● high · /effort",
            "  Updated synthetic status",
        ] {
            let frame =
                format!("❯\u{a0}[Pasted text #1 +5 lines]\n────────────────────────\n\n{hint}\n");
            let InputRender::Ready(clean) = ReadAdapter::Claude.input_render(&frame, text) else {
                return Err(format!("native footer refused: {frame}"));
            };
            assert!(claude::screen::first_input_ready(&clean));
            assert_eq!(
                ReadAdapter::Claude.input_render(&frame, "wrong\ncount"),
                InputRender::Mismatch
            );
            let edited = frame.replace(
                "\n────────────────────────",
                "\n  unexpected input\n────────────────────────",
            );
            assert_eq!(
                ReadAdapter::Claude.input_render(&edited, text),
                InputRender::Mismatch
            );
        }
        Ok(())
    }

    #[test]
    fn footer_shaped_input_before_native_footer_is_not_discarded() {
        for edited in ["? for shortcuts", "────────────────────────"]
        {
            let frame = format!(
                "❯ exact input\n  {edited}\n  additional input\n────────────────────────\n? for shortcuts\n"
            );
            assert!(!ReadAdapter::Claude.pasted_input_matches(&frame, "exact input", 80));
        }
    }

    #[test]
    fn prompt_shaped_continuation_cannot_replace_the_current_composer() {
        for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
            assert!(!adapter.pasted_input_matches(
                "❯ edited beginning\n  ❯ exact input\n",
                "exact input",
                80
            ));
            assert!(!adapter.pasted_input_matches(
                "❯ exact input\n\n❯ edited input\n",
                "exact input",
                80
            ));
        }
    }

    #[test]
    fn native_composer_separator_and_payload_spacing_are_display_equivalent() {
        let adapter = ReadAdapter::Claude;
        assert!(adapter.pasted_input_matches(
            "❯\u{a0}Reply with exactly FIXTURE_OK and nothing else.\n",
            "Reply with exactly FIXTURE_OK and nothing else.",
            80
        ));
        assert!(adapter.pasted_input_matches("❯\u{a0}alpha\u{a0}beta\n", "alpha\u{a0}beta", 80));
        assert!(adapter.pasted_input_matches("❯\u{a0}alpha\u{a0}beta\n", "alpha beta", 80));
        assert!(adapter.pasted_input_matches("❯\u{a0}alpha beta\n", "alpha\u{a0}beta", 80));
        assert!(adapter.pasted_input_matches(
            "❯\u{a0}\u{a0}alpha\u{a0}\n",
            "\u{a0}alpha\u{a0}",
            80
        ));
        assert!(adapter.pasted_input_matches("❯\u{a0}alpha\u{a0}\n", "\u{a0}alpha\u{a0}", 80));
        assert!(adapter.pasted_input_matches(
            "❯\u{a0}\u{a0}alpha\u{a0}\n  \u{a0}beta\u{a0}\n",
            "\u{a0}alpha\u{a0}\n\u{a0}beta\u{a0}",
            80
        ));
        assert!(adapter.pasted_input_matches("❯\u{a0}\u{a0}abcde\nf\n", "\u{a0}abcdef", 8));
    }

    #[test]
    fn mismatch_key_covers_the_entire_wrapped_composer() {
        for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
            let frame = "❯ unchanged first line\n  changing tail\n";
            let key = |frame: &str| adapter.input_render_mismatch(frame, "expected").0;
            assert_ne!(
                key(frame),
                key(&frame.replace("changing tail", "other tail"))
            );
            assert_eq!(
                key(frame),
                key(&frame.replace("changing tail", "changing  tail"))
            );
        }
    }

    #[test]
    fn busy_native_footer_preserves_exact_composer_text() {
        let adapter = ReadAdapter::Codex;
        let frame = "• Working (esc to interrupt)\n› exact input\n\n  fixture-model high · /fixture/workspace\n  tab to queue message\n";
        assert!(matches!(
            adapter.input_render(frame, "exact input"),
            InputRender::Ready(_)
        ));
        assert!(codex::screen::busy(
            &frame.replace("• Working (esc to interrupt)\n", "")
        ));
        assert!(!codex::screen::busy(
            "› tab to queue message\n\n  fixture-model high · /fixture/workspace\n"
        ));
        assert!(codex::screen::busy(&format!(
            "{}{}",
            frame.replace("• Working (esc to interrupt)\n", ""),
            "\n".repeat(32)
        )));
        assert_eq!(
            adapter.input_render(&frame.replace("exact input", "edited input"), "exact input"),
            InputRender::Mismatch
        );
        assert_eq!(
            adapter.input_render(
                &frame.replace("\n\n  fixture-model", "\n  extra input\n\n  fixture-model"),
                "exact input"
            ),
            InputRender::Mismatch
        );
        assert_eq!(
            adapter.input_render(
                &frame.replace("tab to queue message", "unrecognized input"),
                "exact input"
            ),
            InputRender::Mismatch
        );
    }

    #[test]
    fn native_status_footer_does_not_hide_additional_input() {
        let adapter = ReadAdapter::Codex;
        let frame = "\x1b[1m›\x1b[22m exact input\n\n  fixture-model high · /fixture/workspace\n                                    ⚠ 2 warnings · f2 to view\n";
        assert!(adapter.pasted_input_matches(frame, "exact input", 80));
        assert!(!adapter.pasted_input_matches(
            &frame.replace("exact input", "edited input"),
            "exact input",
            80
        ));
        assert!(!adapter.pasted_input_matches(
            &frame.replace(
                "\n\n  fixture-model",
                "\n  additional input\n\n  fixture-model"
            ),
            "exact input",
            80
        ));
        assert!(!adapter.pasted_input_matches(
            &frame.replace("2 warnings", "additional input"),
            "exact input",
            80
        ));
    }

    #[test]
    fn status_and_shortcut_footer_preserves_placeholder_and_input_boundaries() {
        let adapter = ReadAdapter::Codex;
        let frame = "› \x1b[2mAsk Codex to do anything\x1b[0m\n\n  fixture-model xhigh · /fixture/workspace\n  ? for shortcuts\n";
        assert!(matches!(
            adapter.input_render(frame, "payload"),
            InputRender::Pending(_)
        ));
        let pasted = frame.replace("\x1b[2mAsk Codex to do anything\x1b[0m", "payload");
        assert!(adapter.pasted_input_matches(&pasted, "payload", 80));
        for edited in [
            pasted.replace("payload", "changed payload"),
            pasted.replace(
                "\n\n  fixture-model",
                "\n  unsent continuation\n\n  fixture-model",
            ),
            pasted.replace("? for shortcuts", "unrecognized input"),
            format!("{pasted}  unsent continuation\n"),
            pasted.replace("\n\n  fixture-model", "\n  fixture-model"),
            pasted.replace("/fixture/workspace", "unrecognized location"),
        ] {
            assert_eq!(
                adapter.input_render(&edited, "payload"),
                InputRender::Mismatch,
                "{edited}"
            );
        }
    }

    #[test]
    fn status_segments_and_combined_shortcuts_preserve_composer_boundaries() {
        let adapter = ReadAdapter::Codex;
        for tail in ["", " · Return FIXTURE…", " · task · context · truncated…"] {
            for location in ["/fixture/workspace", "~/workspace", "./work…", "../work..."] {
                for hint in [
                    "? for shortcuts",
                    "? for shortcuts     ⚠ 3 warnings · f2 to view",
                    "? for shortcuts     ⚠ 1 warning · F2 to view",
                    "? for shortcuts     94% context left",
                    "tab to queue message",
                ] {
                    let footer = format!(
                        "\n\n  \x1b[38;5;223mfixture-model xhigh\x1b[39m · \x1b[38;5;151m{location}\x1b[39m\x1b[38;5;225m{tail}\n\x1b[39m  {hint}\n"
                    );
                    let frame = format!("\x1b[1m›\x1b[0m payload{footer}");
                    assert!(
                        adapter.pasted_input_matches(&frame, "payload", 80),
                        "{frame}"
                    );
                    let empty = frame.replace("payload", "\x1b[2mAsk Codex to do anything\x1b[0m");
                    assert!(
                        matches!(
                            adapter.input_render(&empty, "payload"),
                            InputRender::Pending(_)
                        ),
                        "{empty}"
                    );
                    for edited in [
                        frame.replace("payload", "changed payload"),
                        frame.replace("payload", "payload\n  unsent continuation"),
                        frame.replace(
                            "payload",
                            &format!("payload\n  fixture-model xhigh · {location}{tail}\n  {hint}"),
                        ),
                        format!("{frame}  unsent continuation\n"),
                        frame.replace("\n\n  ", "\n  "),
                        frame.replace(location, "unrecognized location"),
                        frame.replace(hint, "? for shortcuts extra input"),
                        frame.replace(hint, "? for shortcuts     ⚠ 3 warnings · extra input"),
                        frame.replace(hint, "? for shortcuts     101% context left"),
                        frame.replace(hint, "? for shortcuts     +94% context left"),
                        frame.replace("fixture-model xhigh", ""),
                        frame.replace("fixture-model xhigh", "fixture-model xhigh · "),
                        frame.replace(location, &format!("{location} · ")),
                    ] {
                        assert_eq!(
                            adapter.input_render(&edited, "payload"),
                            InputRender::Mismatch,
                            "{edited}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn extracted_prefix_waits_but_other_visible_text_refuses() {
        for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
            assert!(matches!(
                adapter.input_render("❯ exac\n", "exact input"),
                InputRender::Pending(_)
            ));
            assert!(matches!(
                adapter.input_render("❯ exacx\n", "exact input"),
                InputRender::Mismatch
            ));
            assert!(matches!(
                adapter.input_render("❯ exact input extra\n", "exact input"),
                InputRender::Mismatch
            ));
            assert!(matches!(
                adapter.input_render("❯ \n", " \t\n"),
                InputRender::Mismatch
            ));
        }
    }

    #[test]
    fn delayed_render_requires_an_empty_native_composer() {
        for (adapter, marker) in [(ReadAdapter::Claude, '❯'), (ReadAdapter::Codex, '›')] {
            for placeholder in ["Try a suggested task", "Ask about this workspace"] {
                let frame = format!(
                    "Startup notice\n{marker} \x1b[2;38;5;244m{placeholder}\x1b[0m\n\n? for shortcuts\n"
                );
                assert!(adapter.paste_render_pending(&frame), "{frame}");
                assert!(!adapter.pasted_input_matches(&frame, "payload", 80));
                assert!(!adapter.paste_render_pending(&format!("{marker} {placeholder}\n")));
            }
            assert!(!adapter.paste_render_pending("Startup notice\n"));
            assert!(!adapter.paste_render_pending(&format!("{marker} edited payload\n")));
            assert!(
                !adapter
                    .paste_render_pending(&format!("• Working (esc to interrupt)\n{marker} \n"))
            );
        }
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
                ReadAdapter::Antigravity => unreachable!(),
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
    fn receipt_reader_preserves_complete_large_user() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(crate::operations::random_hex(12)?);
        std::fs::create_dir(&root)?;
        let path = root.join("native.jsonl");
        let text = "long native input ".repeat(2048);
        let session = "87654321-4321-4321-8321-123456789abc";
        let header = serde_json::json!({"type":"session_meta","payload":{"id":session}});
        let user = serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
        std::fs::write(&path, format!("{header}\n{user}\n"))?;
        let metadata = std::fs::metadata(&path)?;
        let source = Source {
            path: path.display().to_string(),
            device: metadata.dev(),
            inode: metadata.ino(),
            offset: 0,
        };
        let events = ReadAdapter::Codex.receipt_events(&source, session)?;
        let user = events
            .events
            .iter()
            .find(|entry| entry.event.kind == "user")
            .ok_or("missing user")?;
        assert!(
            !user.event.truncated,
            "receipt evidence inherited display truncation"
        );
        assert_eq!(user.event.text, text);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn receipt_reader_combines_complete_multiblock_input() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = std::env::temp_dir().join(crate::operations::random_hex(12)?);
        std::fs::create_dir(&root)?;
        let path = root.join("native.jsonl");
        let user = serde_json::json!({"type":"user","uuid":"input","sessionId":"session","message":{"content":[{"type":"text","text":"matched first block"},{"type":"text","text":"different remainder"}]}});
        std::fs::write(&path, format!("{user}\n"))?;
        let metadata = std::fs::metadata(&path)?;
        let source = Source {
            path: path.display().to_string(),
            device: metadata.dev(),
            inode: metadata.ino(),
            offset: 0,
        };
        let events = ReadAdapter::Claude.receipt_events(&source, "session")?;
        let expected = "matched first block\ndifferent remainder";
        assert_eq!(events.events.len(), 1);
        assert_eq!(events.events[0].event.text, expected);
        std::fs::remove_dir_all(root)?;
        Ok(())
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
                .events
                .is_empty()
        );
        let mut file = std::fs::OpenOptions::new().append(true).open(&path)?;
        writeln!(file, "{input}")?;
        drop(file);
        let events = ReadAdapter::Codex.receipt_events(&source, session)?;
        assert_eq!(
            events
                .events
                .iter()
                .filter(|entry| entry.event.kind == "user"
                    && entry.event.text == "exact move continuation")
                .count(),
            1
        );
        assert!(
            events
                .events
                .iter()
                .all(|entry| entry.source.offset >= source.offset)
        );
        assert!(
            ReadAdapter::Codex
                .receipt_events(&source, "87654321-4321-4321-8321-000000000000")?
                .events
                .is_empty()
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
