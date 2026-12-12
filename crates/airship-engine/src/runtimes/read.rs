use super::*;

impl ReadAdapter {
    pub fn move_trust_choice(self, frame: &str, directory: &std::path::Path) -> Option<usize> {
        match self {
            Self::Antigravity | Self::Claude => None,
            Self::Codex => codex::screen::move_trust_choice(frame, directory),
        }
    }
    pub fn refresh_mode(self) -> &'static str {
        match self {
            Self::Antigravity => "unsupported",
            Self::Claude => "handoff",
            Self::Codex => "compact",
        }
    }
    pub fn refresh_input(self, text: &str) -> String {
        match self {
            Self::Antigravity => String::new(),
            Self::Claude => text.into(),
            Self::Codex => "/compact".into(),
        }
    }
    pub fn input_control(
        self,
        text: &str,
    ) -> Result<Option<crate::delivery::InputControl>, AdapterError> {
        let command = text.split_whitespace().next().unwrap_or_default();
        let unsupported = || {
            AdapterError {
            code: "invalid_value".into(),
            message: "This native conversation change cannot be authenticated through Send; use an explicit session lifecycle command".into(),
        }
        };
        match self {
            Self::Claude if matches!(command, "/clear" | "/reset" | "/new") => {
                Ok(Some(crate::delivery::InputControl::Clear))
            }
            Self::Claude if matches!(command, "/resume" | "/fork") => Err(unsupported()),
            Self::Codex if matches!(command, "/clear" | "/new" | "/resume" | "/fork") => {
                Err(unsupported())
            }
            _ => Ok(None),
        }
    }
    pub fn clear_input(self) -> Option<&'static str> {
        match self {
            Self::Claude => Some("/clear"),
            Self::Antigravity | Self::Codex => None,
        }
    }

    pub fn clearing_session(
        self,
        config: &std::path::Path,
        processes: &[crate::host::process::ProcessIdentity],
        pane: &str,
        session: &str,
        budget: &mut ReadBudget,
    ) -> bool {
        match self {
            Self::Antigravity => false,
            Self::Claude => {
                let records: Vec<_> = processes
                    .iter()
                    .filter_map(|process| {
                        claude::session::pid_session_with_budget(config, process.pid, pane, budget)
                    })
                    .collect();
                budget.available()
                    && !records.is_empty()
                    && records
                        .iter()
                        .all(|row| row["sessionId"].as_str() == Some(session))
            }
            Self::Codex => false,
        }
    }
    pub fn live_context_limit(self) -> bool {
        matches!(self, Self::Claude)
    }
    pub fn ready(self, observation: &Observation, state: &Value) -> bool {
        match self {
            Self::Antigravity => false,
            Self::Claude => claude::screen::ready_reason(observation, true).is_empty(),
            Self::Codex => codex::screen::ready_reason(observation, true, state, false).is_empty(),
        }
    }
    pub fn requires_open_files(self) -> bool {
        matches!(self, Self::Codex | Self::Antigravity)
    }
    pub fn mcp_config_files(self, config: &std::path::Path) -> Vec<std::path::PathBuf> {
        match self {
            Self::Antigravity => Vec::new(),
            Self::Claude => vec![
                config.join("settings.json"),
                config.join(".claude.json"),
                config.parent().unwrap_or(config).join(".claude.json"),
            ],
            Self::Codex => vec![config.join("config.toml")],
        }
    }

    pub fn reader(self, session: Option<&str>) -> Reader {
        match self {
            Self::Antigravity => Reader::Antigravity,
            Self::Claude => Reader::Claude {
                reader: Box::new(claude::transcript::Reader::new(session.unwrap_or_default())),
                path: None,
                context: None,
                context_due: false,
                source: None,
            },
            Self::Codex => Reader::Codex {
                reader: Box::new(codex::transcript::Reader::new(session.unwrap_or_default())),
                path: None,
            },
        }
    }

    pub fn hook(self, event: &str, payload: &Value, expected: &str, now: i64) -> Option<Value> {
        match self {
            Self::Antigravity | Self::Codex => None,
            Self::Claude => {
                if payload["session_id"].as_str() != Some(expected) || expected.is_empty() {
                    return None;
                }
                if event == "StatusLine" {
                    let observed = claude::usage::statusline(
                        &serde_json::to_vec(payload).ok()?,
                        expected,
                        now,
                    );
                    let mut data = serde_json::json!({});
                    if let Some(usage) = observed.usage_snapshot {
                        data["usage"] = serde_json::to_value(usage).ok()?;
                    }
                    if let Some(context) = observed.context_snapshot {
                        data["ctx_window"] = serde_json::json!(context.window);
                        data["window_source"] = serde_json::json!("observed");
                        data["context_snapshot"] = serde_json::to_value(context).ok()?;
                    }
                    return Some(data);
                }
                let limited = event == "StopFailure"
                    && [&payload["error_type"], &payload["error"]]
                        .into_iter()
                        .any(|kind| kind == "rate_limit");
                let state = match event {
                    "SessionStart" | "Stop" | "StopFailure" => "idle",
                    "UserPromptSubmit" => "working",
                    "Notification"
                        if ["idle_prompt", "auth_success"].contains(
                            &payload["notification_type"].as_str().unwrap_or_default(),
                        ) =>
                    {
                        "idle"
                    }
                    "Notification" => "waiting",
                    "PreCompact" => "compacting",
                    "SessionEnd" => "ended",
                    _ => return None,
                };
                let mut data =
                    serde_json::json!({"state":state,"updated":now,"session_id":expected});
                if let Some(path) = payload["transcript_path"]
                    .as_str()
                    .filter(|path| path.len() <= 4096)
                {
                    data["transcript"] = serde_json::json!(path);
                }
                if let Some(notification) = payload["notification_type"]
                    .as_str()
                    .filter(|value| value.len() <= 128)
                {
                    data["notify_type"] = serde_json::json!(notification);
                }
                if limited {
                    data["limit"] = serde_json::json!({"at":now});
                }
                if event == "UserPromptSubmit" {
                    data["limit"] = Value::Null;
                    data["notify_type"] = serde_json::json!("");
                    data["blocked"] = Value::Null;
                    data["submitted_at"] = serde_json::json!(now);
                }
                for field in ["last_assistant_message", "message"] {
                    if let Some(message) = payload[field]
                        .as_str()
                        .filter(|message| message.len() <= 16384)
                    {
                        data["last_message"] = serde_json::json!(message);
                        if matches!(event, "Stop" | "StopFailure" | "Notification")
                            && claude::usage::limit_message(message)
                        {
                            data["limit"] = serde_json::json!({"at":now});
                        }
                        break;
                    }
                }
                Some(data)
            }
        }
    }

    pub fn launch_adapter(
        self,
        runtime: &dyn Runtime,
        spec: &LaunchSpec,
        limits: &Value,
    ) -> Result<LaunchPlan, AdapterError> {
        match self {
            Self::Antigravity => {
                if spec.resume_id.is_some() {
                    runtime.resume(spec)
                } else {
                    runtime.launch(spec)
                }
            }
            Self::Claude => {
                let mut plan = if spec.resume_id.is_some() {
                    runtime.resume(spec)?
                } else {
                    runtime.launch(spec)?
                };
                let settings = claude::statusline_settings(
                    &self.config_home(&spec.env),
                    std::path::Path::new(&spec.cwd),
                    &[],
                );
                if settings["command"].is_string() {
                    for body in plan.files.values_mut() {
                        if let Ok(mut value) = serde_json::from_str::<Value>(body)
                            && value.get("hooks").is_some()
                            && let Some(command) = value["statusLine"]["command"].as_str()
                        {
                            value["statusLine"]["command"] = serde_json::json!(format!(
                                "{} {}",
                                command,
                                format!(
                                    "'--statusline-command={}'",
                                    settings["command"]
                                        .as_str()
                                        .unwrap_or_default()
                                        .replace('\'', "'\"'\"'")
                                )
                            ));
                            if let Some(display) = settings.as_object() {
                                for (key, option) in display {
                                    if key != "command" {
                                        value["statusLine"][key] = option.clone();
                                    }
                                }
                            }
                            *body = serde_json::to_string(&value).map_err(|_| AdapterError {
                                code: "internal".into(),
                                message: "launch settings serialization failed".into(),
                            })?;
                        }
                    }
                }
                Ok(plan)
            }
            Self::Codex => {
                let capabilities = limits["runtime_capabilities"].as_array();
                let has = |name: &str| {
                    capabilities.is_some_and(|values| {
                        values.iter().any(|value| value.as_str() == Some(name))
                    })
                };
                let adapter = codex::Codex {
                    capabilities: codex::Capabilities {
                        approve_for_me: has("approve_for_me"),
                        trust_override: has("trust_override"),
                    },
                    effort_source: if limits["effort_source"] == "explicit" {
                        codex::EffortSource::Explicit
                    } else {
                        codex::EffortSource::Derived
                    },
                    context: codex::launch::Context {
                        limit: limits["ctx_limit"].as_u64(),
                        window: limits["ctx_window"].as_u64(),
                        ..Default::default()
                    },
                    ..Default::default()
                };
                if spec.resume_id.is_some() {
                    adapter.resume(spec)
                } else {
                    adapter.launch(spec)
                }
            }
        }
    }
}

impl Reader {
    pub fn needs_followup(&self) -> bool {
        matches!(
            self,
            Self::Claude {
                context_due: true,
                ..
            }
        )
    }

    pub fn poll(&mut self, input: &ReadInput<'_>) -> ReadTurn {
        self.poll_with_budget(input, &mut ReadBudget::default())
    }
    pub fn poll_with_budget(&mut self, input: &ReadInput<'_>, budget: &mut ReadBudget) -> ReadTurn {
        let mut turn = self.read_turn(input, budget);
        if !budget.available() {
            turn.complete = false;
            turn.continuation = true;
            turn.observation.ctx_tokens = None;
            turn.window = None;
            turn.tokens = None;
            turn.retained = None;
            turn.diagnostic
                .get_or_insert_with(|| "observation budget exhausted".into());
        }
        turn.title = self.title(input);
        self.reconcile_activity(input, &mut turn);
        turn
    }
    fn read_turn(&mut self, input: &ReadInput<'_>, budget: &mut ReadBudget) -> ReadTurn {
        match self {
            Self::Antigravity => antigravity::screen::observe(input, budget),
            Self::Claude {
                reader,
                path,
                context,
                context_due,
                source,
            } => {
                let records: Vec<_> = input
                    .processes
                    .iter()
                    .filter_map(|process| {
                        claude::session::pid_session_with_budget(
                            input.config,
                            process.pid,
                            input.pane,
                            budget,
                        )
                    })
                    .collect();
                let mut ids: Vec<_> = records
                    .iter()
                    .filter_map(|row| row["sessionId"].as_str())
                    .collect();
                ids.sort();
                ids.dedup();
                let exact = budget.available()
                    && input.expected_session.is_some()
                    && (ids.is_empty()
                        || ids.as_slice() == [input.expected_session.unwrap_or_default()]);
                let identity_error = (!ids.is_empty() && !exact && budget.available())
                    .then(|| "native session evidence does not match".to_owned());
                let records: Vec<_> = records
                    .into_iter()
                    .filter(|row| {
                        Some(row["sessionId"].as_str().unwrap_or_default())
                            == input.expected_session
                    })
                    .collect();
                let observed = input.state["transcript"].as_str().map(std::path::Path::new);
                let selected = if exact {
                    input.expected_session.and_then(|session| {
                        claude::session::transcript_with_budget(
                            input.config,
                            session,
                            input.cwd,
                            observed,
                            budget,
                        )
                    })
                } else {
                    None
                };
                if path.as_ref() != selected.as_ref() {
                    **reader =
                        claude::transcript::Reader::new(input.expected_session.unwrap_or_default());
                    *path = selected.clone();
                    *context = None;
                    *context_due = false;
                    *source = None;
                }
                let before = selected.as_deref().and_then(SourceStamp::at);
                let context_turn = *context_due && before.is_some() && *source == before;
                let batch = selected
                    .as_ref()
                    .map(|path| reader.read_with_budget(path, budget));
                let after = selected.as_deref().and_then(SourceStamp::at);
                let mut complete = before.is_some()
                    && before == after
                    && after
                        .as_ref()
                        .is_some_and(|stamp| stamp.size == reader.offset)
                    && batch
                        .as_ref()
                        .is_some_and(|batch| !batch.continuation && !batch.reconciliation_required)
                    && !reader.parser.reconciliation_required
                    && !reader.parser.usage.reconciliation_required;
                if context_turn && complete {
                    match selected
                        .as_deref()
                        .zip(after.as_ref())
                        .and_then(|(path, stamp)| context_tail(path, stamp, budget))
                    {
                        Some(tokens) => *context = tokens,
                        None => complete = false,
                    }
                } else if !complete || *source != after {
                    *context = None;
                }
                *source = complete.then_some(after.clone()).flatten();
                let mut observation = claude::screen::observe_with_source(
                    &claude::screen::PaneEvidence {
                        frame: input.frame,
                        running: input.running,
                        record: records.first(),
                        records: &[],
                        recent: input.recent,
                        now: input.now,
                    },
                    input.state,
                    exact && complete,
                );
                if selected.is_none()
                    && observation.activity == "idle"
                    && !claude::screen::has_composer(input.frame)
                {
                    observation.activity = "unknown".into();
                    observation.reason = "waiting for input box".into();
                    observation.turn_active = None;
                }
                if !exact && observation.blocked.is_none() {
                    observation.activity = "unknown".into();
                    observation.reason = "waiting for exact session".into();
                    observation.session_id = None;
                }
                observation.transcript = selected.as_ref().map(|path| path.display().to_string());
                let first_input_ready = exact
                    && budget.available()
                    && input.running
                    && !input.processes.is_empty()
                    && (selected.is_none() || complete && !reader.parser.history_seen)
                    && !matches!(
                        input.state["state"].as_str(),
                        Some("working" | "compacting" | "ended")
                    )
                    && records.iter().all(|record| record["status"] != "busy")
                    && observation.draft.is_empty()
                    && claude::screen::first_input_ready(input.frame);
                if first_input_ready {
                    observation.activity = "idle".into();
                    observation.reason = "Ready for first message".into();
                    observation.turn_active = Some(false);
                    observation.last_message.clear();
                }
                observation.ctx_tokens = complete.then_some(*context).flatten();
                *context_due = complete && !context_turn;
                {
                    observation.last_message = reader
                        .parser
                        .events
                        .iter()
                        .rev()
                        .find(|event| event.kind == "assistant")
                        .map(|event| event.text.clone())
                        .unwrap_or(observation.last_message);
                    observation.model_seen = reader
                        .parser
                        .events
                        .iter()
                        .rev()
                        .find_map(|event| event.model.clone());
                }
                let reset = batch.as_ref().is_some_and(|batch| batch.reset);
                let (events, continuation, reconciliation, diagnostic) = batch
                    .map(|batch| {
                        (
                            batch.events,
                            batch.continuation
                                || after
                                    .as_ref()
                                    .is_some_and(|stamp| reader.offset < stamp.size),
                            batch.reconciliation_required || before != after,
                            batch.reason,
                        )
                    })
                    .unwrap_or((
                        Vec::new(),
                        false,
                        !context_turn,
                        if context_turn {
                            None
                        } else {
                            Some("transcript unavailable".into())
                        },
                    ));
                ReadTurn {
                    title: None,
                    first_input_ready,
                    source_present: before.is_some() || after.is_some(),
                    input_error: identity_error.or_else(|| reader.input_error().map(str::to_owned)),
                    history_seen: reader.parser.history_seen,
                    observation,
                    events: if complete {
                        reader.parser.events.clone()
                    } else {
                        events
                    },
                    retained: complete.then(|| {
                        reader
                            .parser
                            .events
                            .iter()
                            .map(|event| event.id.clone())
                            .collect()
                    }),
                    continuation,
                    complete,
                    reconciliation,
                    reset,
                    diagnostic,
                    window: None,
                    tokens: complete.then(|| reader.parser.usage.tokens()).flatten(),
                    usage: None,
                    offset: reader.offset,
                }
            }
            Self::Codex { reader, path } => {
                let mut identity_error = None;
                let selected = match codex::session::select_for_pane(input, budget) {
                    codex::session::Discovery::Selected(selection)
                        if input
                            .expected_session
                            .is_none_or(|session| session == selection.session_id) =>
                    {
                        Some(selection)
                    }
                    codex::session::Discovery::Selected(_) => {
                        identity_error = Some("native session evidence does not match".to_owned());
                        None
                    }
                    codex::session::Discovery::Unknown(_) => None,
                };
                let source_present = selected.is_some()
                    || input
                        .opened
                        .iter()
                        .any(|file| file.path.starts_with(input.config.join("sessions")));
                let selected_path = selected.as_ref().map(|selection| selection.path.clone());
                if selected_path.as_ref() != path.as_ref() {
                    **reader = codex::transcript::Reader::new(
                        selected
                            .as_ref()
                            .map(|selection| selection.session_id.as_str())
                            .unwrap_or_default(),
                    );
                    *path = selected_path;
                }
                let batch = selected
                    .as_ref()
                    .map(|selection| reader.read_with_budget(&selection.path, budget));
                let offset = batch.as_ref().map_or(0, |batch| batch.offset);
                let bound = selected.as_ref().and_then(|selection| {
                    codex::session::BoundRollout::new(selection, &selection.binding, reader)
                });
                let mut observation = codex::screen::observe(
                    &codex::screen::PaneEvidence {
                        frame: input.frame,
                        running: input.running,
                        binding: selected.as_ref().map(|selection| &selection.binding),
                        rollout: bound.as_ref(),
                        recent: input.recent,
                        now: input.now,
                    },
                    input.state,
                );
                if bound.is_none()
                    && input.expected_session.is_some()
                    && observation.blocked.is_none()
                {
                    observation.activity = "unknown".into();
                    observation.reason = if identity_error.is_some() {
                        "Native conversation changed; the known session is retained. Restart returns to it; Close preserves queued work"
                    } else {
                        "Native conversation source unavailable; the runtime may have changed conversations. Restart resumes the known session; Close preserves queued work"
                    }.into();
                }
                let complete = bound.is_some()
                    && batch
                        .as_ref()
                        .is_some_and(|batch| !batch.pending && !batch.reconcile)
                    && reader.buffered_bytes() == 0
                    && !reader.parser.reconcile
                    && !reader.parser.usage.reconcile;
                let empty_source = complete && !reader.parser.history_seen;
                if empty_source
                    && codex::screen::first_input_ready(input.frame)
                    && observation.blocked.is_none()
                    && observation.draft.is_empty()
                {
                    observation.activity = "idle".into();
                    observation.reason = "Ready for first message".into();
                }
                let first_input_ready = input.running
                    && !input.processes.is_empty()
                    && budget.available()
                    && (empty_source
                        || input.expected_session.is_none()
                            && input.state["session_id"].is_null()
                            && selected.is_none()
                            && !input
                                .opened
                                .iter()
                                .any(|file| file.path.starts_with(input.config.join("sessions"))))
                    && ReadAdapter::Codex.first_input_ready(input.frame, &observation);
                let reset = batch.as_ref().is_some_and(|batch| batch.reset);
                let (events, continuation, reconciliation, diagnostic) = batch
                    .map(|batch| {
                        (
                            batch.events,
                            batch.pending,
                            batch.reconcile,
                            batch.diagnostics.first().cloned().or_else(|| {
                                (reader.parser.reconcile || reader.parser.usage.reconcile)
                                    .then(|| "rollout state requires reconciliation".into())
                            }),
                        )
                    })
                    .unwrap_or((
                        Vec::new(),
                        false,
                        true,
                        Some("verified open rollout unavailable".into()),
                    ));
                let compressed = selected
                    .as_ref()
                    .is_some_and(|selection| selection.compressed);
                let diagnostic = if selected
                    .as_ref()
                    .is_some_and(|selection| selection.compressed)
                {
                    Some(
                        "Compressed history unavailable: install zstd to read this session.".into(),
                    )
                } else {
                    diagnostic
                };
                ReadTurn {
                    title: None,
                    first_input_ready,
                    source_present,
                    input_error: identity_error.or_else(|| {
                        (reader.parser.reconcile || reader.parser.usage.reconcile).then(|| {
                            diagnostic.clone().unwrap_or_else(|| {
                                "native rollout evidence requires reconciliation".into()
                            })
                        })
                    }),
                    history_seen: reader.parser.history_seen,
                    observation,
                    events: if complete {
                        reader.parser.snapshot()
                    } else {
                        events
                    },
                    retained: complete.then(|| {
                        reader
                            .parser
                            .snapshot()
                            .into_iter()
                            .map(|event| event.id)
                            .collect()
                    }),
                    continuation,
                    complete,
                    reconciliation: reconciliation || compressed,
                    reset,
                    diagnostic,
                    window: if complete
                        && input.state["context_identity"]["provider_alias_collision"] == true
                    {
                        None
                    } else if complete && input.state["context_identity"].is_object() {
                        codex::session::observed_window_for_landing(
                            &reader.parser.state,
                            input
                                .expected_session
                                .or_else(|| {
                                    selected
                                        .as_ref()
                                        .map(|selection| selection.session_id.as_str())
                                })
                                .unwrap_or_default(),
                            input.state["context_identity"]["model"].as_str(),
                            input.state["context_identity"]["provider"].as_str(),
                        )
                    } else {
                        complete.then_some(reader.parser.state.window).flatten()
                    },
                    tokens: complete.then_some(reader.parser.usage.tokens).flatten(),
                    usage: (complete && !reader.parser.usage.windows.is_empty())
                        .then(|| reader.parser.usage.public()),
                    offset,
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceStamp {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl SourceStamp {
    pub(super) fn new(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    pub(super) fn at(path: &std::path::Path) -> Option<Self> {
        path.metadata().ok().map(|metadata| Self::new(&metadata))
    }
}

fn context_tail(
    path: &std::path::Path,
    expected: &SourceStamp,
    budget: &mut ReadBudget,
) -> Option<Option<u64>> {
    use std::{
        fs::File,
        io::{Read, Seek, SeekFrom},
    };
    let mut file = File::open(path).ok()?;
    let before = file.metadata().ok()?;
    if SourceStamp::new(&before) != *expected {
        return None;
    }
    if !budget.available() {
        return None;
    }
    let offset = before
        .len()
        .saturating_sub((512 * 1024).min(budget.remaining()) as u64);
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut bytes = Vec::new();
    (&mut file)
        .take((512 * 1024).min(budget.remaining()) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    budget.consume(bytes.len());
    let after = file.metadata().ok()?;
    if SourceStamp::new(&after) != *expected || SourceStamp::at(path).as_ref() != Some(expected) {
        return None;
    }
    let mut lines: Vec<_> = bytes
        .split(|byte| *byte == b'\n')
        .skip(usize::from(offset > 0))
        .collect();
    if bytes.last() != Some(&b'\n') {
        lines.pop();
    }
    for line in lines.into_iter().rev() {
        if !budget.available() {
            return None;
        }
        if let Ok(record) = serde_json::from_slice::<Value>(line)
            && record["type"] == "assistant"
            && record["isSidechain"] != true
        {
            return Some(claude::session::usage_tokens(
                &record["message"]["usage"],
                false,
            ));
        }
    }
    Some(None)
}
