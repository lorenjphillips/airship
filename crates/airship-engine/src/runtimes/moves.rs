use super::{AdapterError, ReadAdapter, ReadInput};
use crate::moves::session::{self, SessionBlob, SessionRef, error};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, AdapterError>;

impl ReadAdapter {
    pub fn move_ready(self, input: &ReadInput<'_>) -> Result<bool> {
        let blocked = self.move_blocked(input.frame, input.now);
        if blocked.is_some() {
            return Err(AdapterError {
                code: "dialog_open".into(),
                message: "move waits for the runtime dialog to close".into(),
            });
        }
        if match self {
            Self::Antigravity => return Err(super::antigravity::unsupported()),
            Self::Claude => super::claude::screen::busy(input.frame),
            Self::Codex => super::codex::screen::busy(input.frame),
        } {
            return Ok(false);
        }
        if self
            .composer_input(input.frame)
            .is_some_and(|composer| !composer.text.trim().is_empty())
        {
            return Err(AdapterError {
                code: "draft_in_input".into(),
                message: "move waits for unsent text in the runtime input box".into(),
            });
        }
        if let Some(active) = self.recorded_turn_active(input)? {
            return Ok(!active);
        }
        if matches!(self, Self::Claude) {
            let mut budget = super::ReadBudget::default();
            let records: Vec<_> = input
                .processes
                .iter()
                .filter_map(|process| {
                    super::claude::session::process_session_with_budget(
                        input.config,
                        process,
                        input.pane,
                        &mut budget,
                    )
                })
                .collect();
            if !budget.available() {
                return Ok(false);
            }
            if !records.is_empty() {
                let Some(record) = records.iter().find(|record| {
                    input.expected_session.is_some()
                        && record["sessionId"].as_str() == input.expected_session
                }) else {
                    return Ok(false);
                };
                if record["status"] != "idle" {
                    return Ok(false);
                }
                let observation = super::claude::screen::observe(
                    &super::claude::screen::PaneEvidence {
                        frame: input.frame,
                        running: input.running,
                        record: Some(record),
                        records: &[],
                        recent: input.recent,
                        now: input.now,
                    },
                    input.state,
                );
                return Ok(self.ready(&observation, input.state));
            }
        }
        let frame = match self {
            Self::Antigravity => return Err(super::antigravity::unsupported()),
            Self::Claude => super::claude::screen::visible(input.frame, false),
            Self::Codex => super::codex::screen::visible(input.frame, false),
        };
        Ok(self.interrupt_complete(&frame))
    }
    pub fn session_ref(self, input: &ReadInput<'_>) -> Result<SessionRef> {
        let config = input.config.canonicalize().map_err(error)?;
        let id = input
            .expected_session
            .ok_or_else(|| error("exact session id is unavailable"))?;
        let mut warnings = Vec::new();
        let mut files = Vec::new();
        let (locks, live_records) = match self {
            Self::Antigravity => return Err(super::antigravity::unsupported()),
            Self::Claude => {
                if !super::claude::session::valid_id(id) {
                    return Err(error("invalid exact session id"));
                }
                let owned: Vec<_> = input
                    .processes
                    .iter()
                    .filter_map(|process| {
                        let record =
                            super::claude::session::process_session(&config, process, input.pane)?;
                        Some((process.pid, record["sessionId"].as_str() == Some(id)))
                    })
                    .collect();
                let exact = owned.iter().any(|(_, exact)| *exact);
                let pids: Vec<_> = owned
                    .iter()
                    .filter(|(_, matches)| *matches || !exact)
                    .map(|(pid, _)| *pid)
                    .collect();
                let selected =
                    super::claude::session::discover_session(&config, &pids, input.pane, Some(id));
                if selected.as_deref() != Some(id) {
                    return Err(error("ambiguous native session"));
                }
                let key = super::claude::session::project_key(input.cwd)
                    .ok_or_else(|| error("workspace unavailable"))?;
                let project = Path::new("projects").join(key);
                let transcript = project.join(format!("{id}.jsonl"));
                session::read(&config, &transcript)?;
                files.push(transcript);
                for sidecar in [project.join(id), project.join(format!("{id}.session.json"))] {
                    if config.join(&sidecar).try_exists().map_err(error)? {
                        session::collect(&config, &sidecar, &mut files, &mut warnings)?;
                    }
                }
                (vec![], Some(config.join("sessions")))
            }
            Self::Codex => {
                if !super::codex::session::valid_id(id) {
                    return Err(error("invalid exact session id"));
                }
                let mut candidates = Vec::new();
                let root = config.join("sessions").canonicalize().map_err(error)?;
                for opened in input.opened {
                    if !input.processes.contains(&opened.process) {
                        continue;
                    }
                    let path = opened.path.canonicalize().map_err(error)?;
                    if !path.starts_with(&root) {
                        continue;
                    }
                    let Some(meta) = super::codex::session::metadata(&path) else {
                        continue;
                    };
                    if meta["id"].as_str() != Some(id)
                        || meta["thread_source"] == "subagent"
                        || meta["source"].get("subagent").is_some()
                    {
                        continue;
                    }
                    if !super::codex::session::rollout_cwd_matches(
                        &meta,
                        input.cwd,
                        input.expected_session,
                        &opened.process,
                    ) {
                        return Err(error("rollout cwd cannot be verified"));
                    }
                    candidates.push(path.strip_prefix(&config).map_err(error)?.to_path_buf());
                }
                candidates.sort();
                candidates.dedup();
                if candidates.len() != 1 {
                    return Err(error("exact open rollout is unavailable or ambiguous"));
                }
                files.extend(candidates);
                let mut all = Vec::new();
                session::collect(&config, Path::new("sessions"), &mut all, &mut warnings)?;
                for path in all {
                    if files.contains(&path) {
                        continue;
                    }
                    if let Some(meta) = super::codex::session::metadata(&config.join(&path))
                        && meta["parent_thread_id"].as_str() == Some(id)
                    {
                        files.push(path);
                    }
                }
                (
                    vec![
                        config
                            .join("thread-writer-locks")
                            .join(format!("{id}.lock")),
                    ],
                    None,
                )
            }
        };
        let mut bytes = 0u64;
        for path in &files {
            bytes = bytes
                .checked_add(session::read(&config, path)?.len() as u64)
                .ok_or_else(|| error("session byte count overflow"))?;
        }
        Ok(SessionRef {
            id: Some(id.into()),
            config,
            files,
            locks,
            live_records,
            bytes,
            warnings,
            runtime_version: None,
        })
    }

    fn session_target(self, path: &Path, cwd: &Path) -> Result<PathBuf> {
        session::relative(path)?;
        match self {
            Self::Codex if path.starts_with("sessions") => Ok(path.into()),
            Self::Claude if path.starts_with("projects") => {
                let mut parts = path.components();
                parts.next();
                parts
                    .next()
                    .ok_or_else(|| error("missing source project slug"))?;
                let suffix = parts.as_path();
                session::relative(suffix)?;
                let slug = super::claude::session::project_key(cwd)
                    .ok_or_else(|| error("destination workspace unavailable"))?;
                Ok(Path::new("projects").join(slug).join(suffix))
            }
            _ => Err(error("unexpected runtime session path")),
        }
    }

    fn move_runtime(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    pub fn export_session(self, reference: &SessionRef, out: &Path) -> Result<SessionBlob> {
        let mut blob = session::export(reference, self.move_runtime(), out)?;
        if matches!(self, Self::Codex)
            && reference
                .config
                .join("session_index.jsonl")
                .try_exists()
                .map_err(error)?
        {
            let bytes = session::read(&reference.config, Path::new("session_index.jsonl"))?;
            let mut selected = None;
            for line in bytes
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
            {
                let row: Value = serde_json::from_slice(line).map_err(error)?;
                if row["id"].as_str() == reference.id.as_deref() {
                    selected = Some(String::from_utf8(line.to_vec()).map_err(error)?);
                }
            }
            blob.index_line = selected;
        }
        Ok(blob)
    }

    pub fn import_session(
        self,
        blob: &SessionBlob,
        bundle: &Path,
        config: &Path,
        cwd: &Path,
    ) -> Result<Vec<PathBuf>> {
        if blob.runtime != self.move_runtime() {
            return Err(error("session adapter mismatch"));
        }
        let created = session::import(blob, bundle, config, |path| self.session_target(path, cwd))?;
        if let Some(line) = &blob.index_line {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let row: Value = serde_json::from_str(line).map_err(error)?;
            if line.contains(['\n', '\r']) || row["id"].as_str() != blob.id.as_deref() {
                return Err(error("session index identity mismatch"));
            }
            let path = Path::new("session_index.jsonl");
            let bytes = if config.join(path).try_exists().map_err(error)? {
                session::read(config, path)?
            } else {
                Vec::new()
            };
            if !bytes.is_empty() && bytes.last() != Some(&b'\n') {
                return Err(error("session index has an incomplete native write"));
            }
            let present = bytes
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
                .try_fold(false, |found, line| -> Result<bool> {
                    let native: Value = serde_json::from_slice(line).map_err(error)?;
                    Ok(found || native["id"].as_str() == blob.id.as_deref())
                })?;
            if !present {
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .mode(0o600)
                    .custom_flags(nix::libc::O_NOFOLLOW)
                    .open(config.join(path))
                    .map_err(error)?;
                let line = format!("{line}\n");
                if file.write(line.as_bytes()).map_err(error)? != line.len() {
                    return Err(error("session index append outcome is unknown"));
                }
                file.sync_all().map_err(error)?;
            }
        }
        Ok(created)
    }

    pub fn verify_session_files(self, blob: &SessionBlob, config: &Path, cwd: &Path) -> Result<()> {
        if blob.runtime != self.move_runtime() {
            return Err(error("session adapter mismatch"));
        }
        session::verify(blob, config, |path| self.session_target(path, cwd))
    }

    pub fn move_blocked(self, frame: &str, now: i64) -> Option<super::Blocked> {
        match self {
            Self::Antigravity => None,
            Self::Claude => super::claude::screen::detect(frame, now),
            Self::Codex => super::codex::screen::detect(frame, now),
        }
    }

    pub fn verify_resumed(self, input: &ReadInput<'_>, expected: &str) -> Result<()> {
        if !input.running || input.processes.is_empty() {
            return Err(error("resumed runtime is not running"));
        }
        let blocked = match self {
            Self::Antigravity => return Err(super::antigravity::unsupported()),
            Self::Claude => super::claude::screen::detect(input.frame, input.now),
            Self::Codex => super::codex::screen::detect(input.frame, input.now),
        };
        if let Some(blocked) = blocked
            .as_ref()
            .filter(|blocked| blocked.kind != "permission")
        {
            return Err(error(format!(
                "resumed session is blocked by {}; open the destination terminal to resolve it before retrying the move",
                blocked.kind
            )));
        }
        let reference = self.session_ref(input)?;
        if reference.id.as_deref() != Some(expected) {
            return Err(error("resumed runtime opened a different session"));
        }
        if matches!(self, Self::Claude)
            && !input.processes.iter().any(|process| {
                super::claude::session::process_session(input.config, process, input.pane)
                    .is_some_and(|row| row["sessionId"] == expected)
            })
        {
            return Err(error(
                "resumed session has no current native process receipt",
            ));
        }
        if blocked.is_none() && !self.move_ready(input)? {
            return Err(error("resumed runtime is not ready for input"));
        }
        Ok(())
    }

    pub fn interrupt(
        self,
        server: &crate::host::tmux::ManagedServer,
        pane: &crate::host::tmux::OwnedPane,
    ) -> Result<Value> {
        server.send_key(pane, "Escape", || Ok(())).map_err(error)?;
        std::thread::sleep(std::time::Duration::from_secs(4));
        Ok(json!({"key":"Escape","accepted":true,"settle_ms":4000}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(adapter: ReadAdapter, state: &Value, frame: &str) -> Result<bool> {
        adapter.move_ready(&ReadInput {
            config: Path::new("/unavailable-runtime-fixture"),
            cwd: Path::new("/fixture-work"),
            launch: "fixture-launch",
            pane: "%42",
            pane_pid: 42,
            processes: &[],
            opened: &[],
            expected_session: Some("fixture-session"),
            frame,
            running: true,
            recent: true,
            now: 1000,
            state,
        })
    }

    #[test]
    fn recorded_turn_end_still_respects_busy_screen() -> Result<()> {
        let start = std::time::Instant::now();
        assert!(!ready(
            ReadAdapter::Claude,
            &json!({"state":"idle"}),
            "Working… esc to interrupt"
        )?);
        assert!(!ready(
            ReadAdapter::Codex,
            &json!({"complete":true,"observation":{"turn_active":false}}),
            "Working… esc to interrupt"
        )?);
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn recorded_active_or_incomplete_turn_never_uses_idle_screen() -> Result<()> {
        assert!(!ready(
            ReadAdapter::Claude,
            &json!({"state":"working"}),
            "❯ "
        )?);
        assert!(!ready(
            ReadAdapter::Codex,
            &json!({"complete":true,"observation":{"turn_active":true}}),
            "› "
        )?);
        assert!(!ready(
            ReadAdapter::Codex,
            &json!({"complete":false,"observation":{"turn_active":false}}),
            "› "
        )?);
        assert!(!ready(
            ReadAdapter::Codex,
            &json!({"complete":true,"observation":{"transcript":"fixture-rollout"}}),
            "› "
        )?);
        assert!(ready(ReadAdapter::Claude, &json!({"state":"waiting"}), "❯ ").is_err());
        Ok(())
    }

    #[test]
    fn screen_fallback_requires_absence_of_recorded_turn() -> Result<()> {
        assert!(ready(ReadAdapter::Codex, &json!({}), "› ")?);
        assert!(!ready(ReadAdapter::Codex, &json!({}), "")?);
        assert!(ready(
            ReadAdapter::Claude,
            &json!({"hooks_disabled":true,"state":"working"}),
            "❯ "
        )?);
        Ok(())
    }
}
