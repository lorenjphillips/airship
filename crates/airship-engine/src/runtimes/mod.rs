mod activity;
#[cfg(test)]
mod activity_tests;
pub mod adoption;
pub mod claude;
pub mod codex;
mod delivery;
pub use delivery::InputRender;
pub mod move_trust;
mod moves;
mod receipts;
pub use receipts::{ReceiptEvent, ReceiptIssue, ReceiptRead};
pub mod providers;
pub mod roster;
pub mod sessions;
pub mod signin;
pub mod stub;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LaunchSpec {
    pub unit: String,
    pub cwd: String,
    pub unit_dir: String,
    pub mode: String,
    pub model: Option<String>,
    #[serde(default)]
    pub provider: Option<Value>,
    pub effort: Option<String>,
    pub permission: String,
    pub allow: Vec<String>,
    pub brief: Option<String>,
    pub prompt: Option<String>,
    pub session_id: Option<String>,
    pub resume_id: Option<String>,
    pub skills_dir: Option<String>,
    pub extra_dirs: Vec<String>,
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_trust: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LaunchPlan {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub files: BTreeMap<String, String>,
    pub stdin: Option<String>,
    pub session_id: Option<String>,
    pub notes: Vec<String>,
    pub secret_env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AdapterError {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for AdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AdapterError {}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Blocked {
    pub kind: String,
    pub text: String,
    pub options: Vec<String>,
    pub fingerprint: String,
    pub since: i64,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub activity: String,
    pub reason: String,
    pub since: Option<i64>,
    pub blocked: Option<Blocked>,
    pub draft: String,
    pub turn_active: Option<bool>,
    pub session_id: Option<String>,
    pub transcript: Option<String>,
    pub ctx_tokens: Option<u64>,
    pub last_message: String,
    pub model_seen: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ExecEvent {
    pub session_id: Option<String>,
    pub kind: String,
    pub text: String,
    pub tokens: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TranscriptEvent {
    pub id: String,
    pub ts: f64,
    pub kind: String,
    pub text: String,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<Value>,
}

pub trait Runtime: RuntimeRead {
    fn move_trust_dialog(&self) -> bool {
        false
    }
    fn move_trust_probe(
        &self,
        env: &BTreeMap<String, String>,
        cwd: &std::path::Path,
        created: bool,
    ) -> Result<(), AdapterError> {
        move_trust::probe(self.read_adapter(), env, cwd, created)
    }
    fn move_trust_prepare(
        &self,
        env: &BTreeMap<String, String>,
        cwd: &std::path::Path,
        created: bool,
        journal: &std::path::Path,
    ) -> Result<Vec<Value>, AdapterError> {
        move_trust::prepare(self.read_adapter(), env, cwd, created, journal)
    }
    fn probe_argv(&self, kind: &str) -> Vec<String> {
        roster::native_argv(self.read_adapter(), kind)
    }
    fn configure_environment(&self, _: &std::path::Path, _: &mut BTreeMap<String, String>) {}
    fn allocate_session(&self) -> Result<Option<String>, AdapterError> {
        Ok(None)
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<LaunchPlan, AdapterError>;
    fn resume(&self, spec: &LaunchSpec) -> Result<LaunchPlan, AdapterError>;
    fn parse_exec_line(&self, line: &str) -> Option<ExecEvent>;
    fn idle_resume(&self) -> bool {
        true
    }
    fn session_ref(
        &self,
        input: &ReadInput<'_>,
    ) -> Result<crate::moves::session::SessionRef, AdapterError> {
        self.read_adapter().session_ref(input)
    }
    fn session_quiescent(
        &self,
        reference: &crate::moves::session::SessionRef,
    ) -> Result<(), AdapterError> {
        crate::moves::session::quiescent(reference)
    }
    fn export_session(
        &self,
        reference: &crate::moves::session::SessionRef,
        out: &std::path::Path,
    ) -> Result<crate::moves::session::SessionBlob, AdapterError> {
        self.read_adapter().export_session(reference, out)
    }
    fn import_session(
        &self,
        blob: &crate::moves::session::SessionBlob,
        bundle: &std::path::Path,
        config: &std::path::Path,
        cwd: &std::path::Path,
    ) -> Result<Vec<std::path::PathBuf>, AdapterError> {
        self.read_adapter()
            .import_session(blob, bundle, config, cwd)
    }
    fn carry_strategy(
        &self,
        reference: &crate::moves::session::SessionRef,
        destination_idle_resume: bool,
    ) -> Result<crate::moves::session::Carry, AdapterError> {
        crate::moves::session::strategy(reference, destination_idle_resume && self.idle_resume())
    }
    fn verify_resumed(&self, input: &ReadInput<'_>, session: &str) -> Result<(), AdapterError> {
        self.read_adapter().verify_resumed(input, session)
    }
    fn verify_session_files(
        &self,
        blob: &crate::moves::session::SessionBlob,
        config: &std::path::Path,
        cwd: &std::path::Path,
    ) -> Result<(), AdapterError> {
        self.read_adapter().verify_session_files(blob, config, cwd)
    }
    fn interrupt(
        &self,
        server: &crate::host::tmux::ManagedServer,
        pane: &crate::host::tmux::OwnedPane,
    ) -> Result<serde_json::Value, AdapterError> {
        self.read_adapter().interrupt(server, pane)
    }
}

pub trait RuntimeRead {
    fn read_adapter(&self) -> ReadAdapter;
    fn capabilities(&self) -> std::collections::BTreeSet<String> {
        std::collections::BTreeSet::new()
    }
}

#[derive(Clone, Copy)]
pub enum ReadAdapter {
    Claude,
    Codex,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenFile {
    pub process: crate::host::process::ProcessIdentity,
    pub path: std::path::PathBuf,
    pub device: u64,
    pub inode: u64,
}

pub struct ReadBudget {
    remaining: usize,
    deadline: std::time::Instant,
}

impl Default for ReadBudget {
    fn default() -> Self {
        Self::new(1024 * 1024, std::time::Duration::from_millis(10))
    }
}

impl ReadBudget {
    pub fn new(bytes: usize, duration: std::time::Duration) -> Self {
        Self {
            remaining: bytes.min(1024 * 1024),
            deadline: std::time::Instant::now()
                + duration.min(std::time::Duration::from_millis(10)),
        }
    }
    pub fn remaining(&self) -> usize {
        self.remaining
    }
    pub fn available(&self) -> bool {
        self.remaining > 0 && std::time::Instant::now() < self.deadline
    }
    pub fn consume(&mut self, bytes: usize) {
        self.remaining = self.remaining.saturating_sub(bytes);
    }
}

pub struct ReadInput<'a> {
    pub config: &'a std::path::Path,
    pub cwd: &'a std::path::Path,
    pub launch: &'a str,
    pub pane: &'a str,
    pub pane_pid: u32,
    pub processes: &'a [crate::host::process::ProcessIdentity],
    pub opened: &'a [OpenFile],
    pub expected_session: Option<&'a str>,
    pub frame: &'a str,
    pub running: bool,
    pub recent: bool,
    pub now: i64,
    pub state: &'a Value,
}

pub struct ReadTurn {
    pub observation: Observation,
    pub events: Vec<TranscriptEvent>,
    pub retained: Option<Vec<String>>,
    pub continuation: bool,
    pub complete: bool,
    pub first_input_ready: bool,
    pub source_present: bool,
    pub input_error: Option<String>,
    pub history_seen: bool,
    pub reconciliation: bool,
    pub reset: bool,
    pub diagnostic: Option<String>,
    pub window: Option<u64>,
    pub tokens: Option<u64>,
    pub offset: u64,
}

pub enum Reader {
    Claude {
        reader: Box<claude::transcript::Reader>,
        path: Option<std::path::PathBuf>,
        context: Option<u64>,
        context_due: bool,
        source: Option<SourceStamp>,
    },
    Codex {
        reader: Box<codex::transcript::Reader>,
        path: Option<std::path::PathBuf>,
    },
}

impl ReadAdapter {
    pub fn move_trust_choice(self, frame: &str, directory: &std::path::Path) -> Option<usize> {
        match self {
            Self::Claude => None,
            Self::Codex => codex::screen::move_trust_choice(frame, directory),
        }
    }
    pub fn refresh_mode(self) -> &'static str {
        match self {
            Self::Claude => "handoff",
            Self::Codex => "compact",
        }
    }
    pub fn refresh_input(self, text: &str) -> String {
        match self {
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
            Self::Codex => None,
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
            Self::Claude => claude::screen::ready_reason(observation, true).is_empty(),
            Self::Codex => codex::screen::ready_reason(observation, true, state, false).is_empty(),
        }
    }
    pub fn requires_open_files(self) -> bool {
        matches!(self, Self::Codex)
    }
    pub fn mcp_config_files(self, config: &std::path::Path) -> Vec<std::path::PathBuf> {
        match self {
            Self::Claude => vec![
                config.join("settings.json"),
                config.join(".claude.json"),
                config.parent().unwrap_or(config).join(".claude.json"),
            ],
            Self::Codex => vec![config.join("config.toml")],
        }
    }

    pub fn config_home(self, env: &BTreeMap<String, String>) -> std::path::PathBuf {
        let (variable, directory) = match self {
            Self::Claude => ("CLAUDE_CONFIG_DIR", ".claude"),
            Self::Codex => ("CODEX_HOME", ".codex"),
        };
        env.get(variable)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::Path::new(env.get("HOME").map(String::as_str).unwrap_or_default())
                    .join(directory)
            })
    }

    pub fn reader(self, session: Option<&str>) -> Reader {
        match self {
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
            Self::Codex => None,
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
                if event == "UserPromptSubmit" {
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
        self.reconcile_activity(input, &mut turn);
        turn
    }
    fn read_turn(&mut self, input: &ReadInput<'_>, budget: &mut ReadBudget) -> ReadTurn {
        match self {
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
    fn new(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    fn at(path: &std::path::Path) -> Option<Self> {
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

#[cfg(test)]
mod budget_tests {
    use super::*;
    use serde_json::json;
    use std::{fs, io, time::Duration};

    #[test]
    fn native_conversation_commands_have_adapter_owned_boundaries() {
        for text in ["/clear", " /clear ", "/new named", "/reset"] {
            assert_eq!(
                ReadAdapter::Claude.input_control(text).ok().flatten(),
                Some(crate::delivery::InputControl::Clear)
            );
        }
        for text in ["/clear", "/new", "/resume exact-session", "/fork"] {
            assert!(ReadAdapter::Codex.input_control(text).is_err());
        }
        for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
            for text in [
                "Explain /clear",
                "`/new`",
                "/clearer",
                "quote: /resume",
                "@reply /clear",
            ] {
                assert_eq!(adapter.input_control(text).ok().flatten(), None);
            }
        }
    }

    #[test]
    fn lost_history_never_becomes_complete_or_first_input_ready()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::{io::Write, os::unix::fs::MetadataExt};
        let root = std::env::temp_dir().join(format!(
            "airship-history-loss-{}",
            crate::operations::random_hex(8)?
        ));
        fs::create_dir_all(root.join("sessions"))?;
        let root = root.canonicalize()?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let session = "12345678-1234-4234-8234-123456789abc";
            let process = crate::host::process::ProcessIdentity {
                pid: 900001,
                uid: 501,
                boot_id: "fixture".into(),
                start: crate::host::process::NativeStartIdentity::LinuxTicks(42),
            };
            let processes = [process.clone()];
            for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
                for bad in [
                    "malformed complete record".into(),
                    "x".repeat(1024 * 1024 + 1),
                ] {
                    let (name, header, user) = match adapter {
                        ReadAdapter::Claude => (
                            format!("{session}.jsonl"),
                            json!({"type":"system","subtype":"session_start","uuid":"header","sessionId":session}),
                            json!({"type":"user","uuid":"later","sessionId":session,"message":{"content":"retained input"}}),
                        ),
                        ReadAdapter::Codex => (
                            format!("rollout-{session}.jsonl"),
                            json!({"type":"session_meta","payload":{"id":session,"cwd":root,"source":"cli"}}),
                            json!({"type":"response_item","payload":{"type":"message","id":"later","role":"user","content":[{"type":"input_text","text":"retained input"}]}}),
                        ),
                    };
                    let path = root.join("sessions").join(name);
                    fs::write(&path, format!("{header}\n{bad}\n"))?;
                    let metadata = fs::metadata(&path)?;
                    let opened = [OpenFile {
                        process: process.clone(),
                        path: path.clone(),
                        device: metadata.dev(),
                        inode: metadata.ino(),
                    }];
                    let state = json!({"transcript":path,"session_id":session});
                    let input = ReadInput {
                        config: &root,
                        cwd: &root,
                        launch: "fixture",
                        pane: "%1",
                        pane_pid: 900001,
                        processes: &processes,
                        opened: &opened,
                        expected_session: Some(session),
                        frame: "❯ \u{1b}[2mType a message\u{1b}[0m\n",
                        running: true,
                        recent: true,
                        now: 1000,
                        state: &state,
                    };
                    let mut reader = adapter.reader(Some(session));
                    for _ in 0..16 {
                        let turn = reader.poll(&input);
                        assert!(!turn.complete && !turn.first_input_ready);
                    }
                    assert!(reader.poll(&input).diagnostic.is_some());
                    fs::OpenOptions::new()
                        .append(true)
                        .open(&path)?
                        .write_all(format!("{user}\n").as_bytes())?;
                    for _ in 0..16 {
                        let turn = reader.poll(&input);
                        assert!(!turn.complete && !turn.first_input_ready);
                    }
                    fs::write(&path, format!("{header}\n{user}\n"))?;
                    let mut recovered = false;
                    for _ in 0..16 {
                        let turn = reader.poll(&input);
                        assert!(!turn.first_input_ready);
                        recovered |= turn.complete && turn.history_seen;
                    }
                    assert!(recovered);
                    fs::remove_file(path)?;
                }
            }
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }

    fn claude_prefix_observation(
        records: &[Value],
        ready: bool,
        complete: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::MetadataExt;
        let root = std::env::temp_dir().join(format!(
            "airship-metadata-read-{}",
            crate::operations::random_hex(8)?
        ));
        fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let session = "12345678-1234-4234-8234-123456789abc";
            fs::create_dir(root.join("sessions"))?;
            let path = root.join("sessions").join(format!("{session}.jsonl"));
            let mut body = format!(
                "{}\n",
                json!({"type":"system","subtype":"session_start","uuid":"header","sessionId":session})
            );
            for record in records {
                let mut record = record.clone();
                if record["sessionId"].is_null() {
                    record["sessionId"] = json!(session);
                }
                body.push_str(&format!("{record}\n"));
            }
            fs::write(&path, body)?;
            let process = crate::host::process::ProcessIdentity {
                pid: 900001,
                uid: 501,
                boot_id: "fixture".into(),
                start: crate::host::process::NativeStartIdentity::LinuxTicks(42),
            };
            let processes = [process.clone()];
            let metadata = fs::metadata(&path)?;
            let opened = [OpenFile {
                process,
                path: path.clone(),
                device: metadata.dev(),
                inode: metadata.ino(),
            }];
            let state = json!({"transcript":path,"session_id":session,"started":999});
            for recent in [false, true] {
                let input = ReadInput {
                    config: &root,
                    cwd: &root,
                    launch: "fixture",
                    pane: "%1",
                    pane_pid: 900001,
                    processes: &processes,
                    opened: &opened,
                    expected_session: Some(session),
                    frame: "❯ \u{1b}[2mType a message\u{1b}[0m\n",
                    running: true,
                    recent,
                    now: 1000,
                    state: &state,
                };
                let mut reader = ReadAdapter::Claude.reader(Some(session));
                for _ in 0..3 {
                    let turn = reader.poll(&input);
                    assert_eq!(turn.complete, complete, "{:?}", turn.diagnostic);
                    assert!(turn.source_present);
                    assert_eq!(turn.input_error.is_some(), !complete);
                    assert_eq!(
                        turn.first_input_ready, ready,
                        "{} {}",
                        turn.observation.activity, turn.observation.reason
                    );
                    if ready {
                        assert!(!turn.history_seen);
                        assert_eq!(turn.observation.activity, "idle");
                        assert!(
                            ReadAdapter::Claude.first_input_ready(input.frame, &turn.observation)
                        );
                        assert!(turn.events.iter().all(|event| event.kind == "notice"));
                    }
                    if complete && !recent && !ready {
                        assert!(
                            ReadAdapter::Claude.ready(&turn.observation, &state),
                            "{} {}",
                            turn.observation.activity,
                            turn.observation.reason
                        );
                    }
                    if !complete {
                        assert_eq!(
                            turn.diagnostic.as_deref(),
                            Some("transcript session evidence does not match")
                        );
                    }
                }
            }
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn observer_metadata_without_startup_hook_preserves_first_input_readiness()
    -> Result<(), Box<dyn std::error::Error>> {
        claude_prefix_observation(&[], true, true)?;
        claude_prefix_observation(
            &[
                json!({"type":"custom-title","customTitle":"synthetic title"}),
                json!({"type":"agent-name","agentName":"synthetic agent"}),
                json!({"type":"mode","mode":"synthetic"}),
                json!({"type":"permission-mode","permissionMode":"synthetic"}),
                json!({"type":"atis-latch","atis":"synthetic-latch"}),
                json!({"type":"bridge-session","bridgeSessionId":"synthetic-bridge","lastSequenceNum":0,"ownerAccountUuid":"synthetic-account","ownerOrganizationUuid":"synthetic-organization"}),
                json!({"type":"file-history-snapshot","messageId":"snapshot","snapshot":{},"isSnapshotUpdate":false}),
                json!({"type":"api-request-blob","hash":"synthetic-hash","message":{"role":"user","content":"synthetic context snapshot"}}),
                json!({"type":"future-setting","enabled":true}),
            ],
            true,
            true,
        )
    }

    #[test]
    fn observer_metadata_cannot_hide_conflicting_native_session()
    -> Result<(), Box<dyn std::error::Error>> {
        claude_prefix_observation(
            &[
                json!({"type":"custom-title","customTitle":"synthetic title"}),
                json!({"type":"mode","mode":"synthetic","sessionId":"87654321-1234-4234-8234-123456789abc"}),
            ],
            false,
            false,
        )
    }

    #[test]
    fn conversation_nodes_remain_history_without_a_startup_hook()
    -> Result<(), Box<dyn std::error::Error>> {
        for record in [
            json!({"type":"user","uuid":"input","message":{"content":"prior input"}}),
            json!({"type":"assistant","uuid":"reply","message":{"content":"prior reply"}}),
            json!({"type":"system","subtype":"compact_boundary"}),
            json!({"type":"summary","summary":"prior conversation"}),
            json!({"type":"progress","status":"working"}),
            json!({"type":"queue-operation","operation":"enqueue"}),
            json!({"type":"last-prompt","lastPrompt":"prior input"}),
            json!({"type":"future-user-submit","setting":true}),
            json!({"type":"future-event","payload":{"content":"prior input"}}),
        ] {
            claude_prefix_observation(&[record], false, true)?;
        }
        Ok(())
    }

    #[test]
    fn bound_headers_require_complete_history_before_first_input()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::MetadataExt;
        let root = std::env::temp_dir().join(format!(
            "airship-header-read-{}",
            crate::operations::random_hex(8)?
        ));
        fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let session = "12345678-1234-4234-8234-123456789abc";
            let process = crate::host::process::ProcessIdentity {
                pid: 900001,
                uid: 501,
                boot_id: "fixture".into(),
                start: crate::host::process::NativeStartIdentity::LinuxTicks(42),
            };
            let processes = [process.clone()];
            fs::create_dir(root.join("sessions"))?;
            for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
                let path = root.join("sessions").join(match adapter {
                    ReadAdapter::Claude => format!("{session}.jsonl"),
                    ReadAdapter::Codex => format!("rollout-{session}.jsonl"),
                });
                let header = match adapter {
                    ReadAdapter::Claude => {
                        json!({"type":"system","subtype":"session_start","uuid":"header","sessionId":session})
                    }
                    ReadAdapter::Codex => {
                        json!({"type":"session_meta","payload":{"id":session,"cwd":root,"source":"cli"}})
                    }
                };
                let prior = match adapter {
                    ReadAdapter::Claude => {
                        json!({"type":"user","uuid":"prior","sessionId":session,"message":{"content":"existing native history ".repeat(1024)}})
                    }
                    ReadAdapter::Codex => {
                        json!({"type":"event_msg","payload":{"type":"user_message","message":"existing native history ".repeat(1024)}})
                    }
                };
                let header = format!("{header}\n");
                fs::write(&path, format!("{header}{prior}\n"))?;
                let metadata = fs::metadata(&path)?;
                let opened = [OpenFile {
                    process: process.clone(),
                    path: path.clone(),
                    device: metadata.dev(),
                    inode: metadata.ino(),
                }];
                let state = json!({"transcript":path,"session_id":session});
                let input = ReadInput {
                    config: &root,
                    cwd: &root,
                    launch: "resumed-or-adopted",
                    pane: "%1",
                    pane_pid: 900001,
                    processes: &processes,
                    opened: &opened,
                    expected_session: Some(session),
                    frame: "❯ \u{1b}[2mType a message\u{1b}[0m\n",
                    running: true,
                    recent: true,
                    now: 1000,
                    state: &state,
                };
                let mut reader = adapter.reader(Some(session));
                let mut budget = ReadBudget::new(8192 + header.len() + 2, Duration::from_secs(1));
                let partial = reader.poll_with_budget(&input, &mut budget);
                assert!(!partial.complete);
                assert!(partial.source_present);
                assert!(partial.input_error.is_none());
                assert!(!partial.first_input_ready);
                assert_eq!(partial.offset, header.len() as u64);
                assert!(!partial.history_seen);
                let complete = reader.poll(&input);
                assert!(complete.complete, "{:?}", complete.diagnostic);
                assert!(complete.history_seen);
                assert!(!complete.first_input_ready);
                fs::write(&path, &header)?;
                let mut reader = adapter.reader(Some(session));
                let empty = reader.poll(&input);
                assert!(empty.complete, "{:?}", empty.diagnostic);
                assert!(!empty.history_seen);
                assert!(empty.first_input_ready);
                assert_eq!(empty.observation.session_id.as_deref(), Some(session));
                assert_eq!(empty.observation.transcript.as_deref(), path.to_str());
                let conflict = match adapter {
                    ReadAdapter::Claude => {
                        json!({"type":"mode","sessionId":"87654321-1234-4234-8234-123456789abc","mode":"synthetic"})
                    }
                    ReadAdapter::Codex => {
                        json!({"type":"session_meta","payload":{"id":"87654321-1234-4234-8234-123456789abc","cwd":root}})
                    }
                };
                fs::write(&path, format!("{header}{conflict}\n"))?;
                for _ in 0..3 {
                    let invalid = reader.poll(&input);
                    assert!(invalid.source_present);
                    assert!(!invalid.complete && !invalid.first_input_ready);
                    assert!(invalid.input_error.is_some());
                }
                fs::remove_file(path)?;
            }
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn deferred_context_requests_followup_after_transcript_changes()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-context-read-{}",
            crate::operations::random_hex(8)?
        ));
        fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let path = root.join("fixture-session.jsonl");
            let state = json!({"transcript":path});
            let input = ReadInput {
                config: &root,
                cwd: &root,
                launch: "fixture-launch",
                pane: "%1",
                pane_pid: 900001,
                processes: &[],
                opened: &[],
                expected_session: Some("fixture-session"),
                frame: "❯ ",
                running: true,
                recent: false,
                now: 200,
                state: &state,
            };
            let mut reader = ReadAdapter::Claude.reader(input.expected_session);
            assert!(!reader.needs_followup());
            for tokens in [50000, 700001] {
                fs::write(
                    &path,
                    format!(
                        "{}\n",
                        json!({
                            "type":"assistant","uuid":"reply","sessionId":"fixture-session",
                            "message":{"content":"synthetic","usage":{"input_tokens":tokens,"cache_read_input_tokens":2000}}
                        })
                    ),
                )?;
                let mut settled = None;
                for _ in 0..4 {
                    let turn = reader.poll(&input);
                    if !reader.needs_followup() && !turn.continuation && !turn.reconciliation {
                        settled = Some(turn);
                        break;
                    }
                }
                let turn = settled.ok_or("context never settled")?;
                assert!(turn.complete);
                assert_eq!(turn.observation.ctx_tokens, Some(tokens + 2000));
                assert!(!reader.needs_followup());
            }
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn screens_block_without_transcripts_or_session_binding()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-screen-read-{}",
            crate::operations::random_hex(8)?
        ));
        fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
                let runtime = if matches!(adapter, ReadAdapter::Claude) {
                    "claude"
                } else {
                    "codex"
                };
                for fixture in ["trust", "login", "picker"]
                    .into_iter()
                    .chain((matches!(adapter, ReadAdapter::Claude)).then_some("trust--unnumbered"))
                    .chain(
                        (matches!(adapter, ReadAdapter::Claude)).then_some("login--not-logged-in"),
                    )
                {
                    let value: Value = serde_json::from_str(&fs::read_to_string(
                        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
                            "tests/fixtures/runtimes/screens/{runtime}/{fixture}.json"
                        )),
                    )?)?;
                    let frame = value["screen"].as_str().ok_or("screen missing")?;
                    for session in [None, Some("fixture-session")] {
                        for now in [101, 200] {
                            let mut reader = adapter.reader(session);
                            let turn = reader.poll(&ReadInput {
                                config: &root,
                                cwd: &root,
                                launch: "fixture-launch",
                                pane: "%1",
                                pane_pid: 900001,
                                processes: &[],
                                opened: &[],
                                expected_session: session,
                                frame,
                                running: true,
                                recent: false,
                                now,
                                state: &serde_json::json!({"session_id":session,"started":100}),
                            });
                            assert!(!turn.complete);
                            assert!(turn.events.is_empty());
                            assert_eq!(
                                turn.observation.activity, "needs_you",
                                "{runtime}/{fixture}/{session:?}"
                            );
                            assert!(turn.observation.blocked.is_some());
                            assert_ne!(turn.observation.turn_active, Some(true));
                            assert!(turn.observation.transcript.is_none());
                            if fixture == "trust--unnumbered" {
                                assert_eq!(turn.observation.draft, "");
                                assert_eq!(
                                    turn.observation.blocked.as_ref().ok_or("block")?.options,
                                    ["No, exit", "Yes, I trust this folder"]
                                );
                                assert_eq!(adapter.dialog_key(frame, 2), Some("Down"));
                                let selected = frame.replace("❯ No, exit", "  No, exit").replace(
                                    "  Yes, I trust this folder",
                                    "❯ Yes, I trust this folder",
                                );
                                assert_eq!(adapter.dialog_key(&selected, 2), Some("Enter"));
                                assert_eq!(adapter.dialog_key(&selected, 1), Some("Up"));
                                assert_eq!(
                                    claude::screen::detect(&selected, now)
                                        .ok_or("selected block")?
                                        .fingerprint,
                                    turn.observation
                                        .blocked
                                        .as_ref()
                                        .ok_or("block")?
                                        .fingerprint
                                );
                                assert!(
                                    claude::screen::detect(&format!("{frame}\n❯ "), now).is_none()
                                );
                                let history = format!("{frame}\n{selected}");
                                assert_eq!(
                                    claude::screen::detect(&history, now)
                                        .ok_or("history block")?
                                        .fingerprint,
                                    turn.observation
                                        .blocked
                                        .as_ref()
                                        .ok_or("block")?
                                        .fingerprint
                                );
                            }
                        }
                    }
                }
            }
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn unfamiliar_startup_screen_never_becomes_idle() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-start-screen-{}",
            crate::operations::random_hex(8)?
        ));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("sessions"))?;
        fs::write(
            root.join("sessions/900001.json"),
            serde_json::json!({
                "pid":900001,"sessionId":"fixture-session","tmux":{"pane":"%1"},"status":"idle"
            })
            .to_string(),
        )?;
        let processes = [crate::host::process::ProcessIdentity {
            pid: 900001,
            uid: 501,
            boot_id: "fixture-boot".into(),
            start: crate::host::process::NativeStartIdentity::LinuxTicks(123),
        }];
        for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
            let turn = adapter.reader(None).poll(&ReadInput {
                config: &root,
                cwd: &root,
                launch: "fixture",
                pane: "%1",
                pane_pid: 900001,
                processes: &processes,
                opened: &[],
                expected_session: Some("fixture-session"),
                frame: "Choose how to proceed:\n  Continue\n  Cancel\nEnter to confirm",
                running: true,
                recent: false,
                now: 200,
                state: &serde_json::json!({"started":100,"session_id":"fixture-session","transcript":root.join("not-created.jsonl")}),
            });
            assert_eq!(turn.observation.activity, "unknown");
            assert_ne!(turn.observation.turn_active, Some(false));
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn discovery_and_transcripts_share_remaining_bytes_and_deadline() -> io::Result<()> {
        let token = crate::operations::random_hex(8).map_err(io::Error::other)?;
        let root = std::env::temp_dir().join(format!("airship-read-{token}"));
        fs::create_dir(&root)?;
        let result = (|| {
            fs::create_dir(root.join("sessions"))?;
            let record = serde_json::json!({"pid":42,"sessionId":"fixture","tmux":{"pane":"%1"}})
                .to_string();
            fs::write(root.join("sessions/42.json"), &record)?;
            let path = root.join("fixture.jsonl");
            fs::write(
                &path,
                format!(
                    "{}\n",
                    serde_json::json!({"type":"assistant","uuid":"reply","sessionId":"fixture","message":{"content":"synthetic"}})
                ),
            )?;
            let mut budget = ReadBudget::new(record.len() + 7, Duration::from_millis(10));
            assert!(
                claude::session::pid_session_with_budget(&root, 42, "%1", &mut budget).is_some()
            );
            assert_eq!(budget.remaining(), 7);
            let mut reader = claude::transcript::Reader::new("fixture");
            let batch = reader.read_with_budget(&path, &mut budget);
            assert!(batch.continuation);
            assert_eq!(budget.remaining(), 0);
            assert_eq!(reader.offset, 0);
            assert!(batch.events.is_empty());
            let mut budget = ReadBudget::new(1024, Duration::ZERO);
            let mut reader = codex::transcript::Reader::new("fixture");
            let batch = reader.read_with_budget(&path, &mut budget);
            assert_eq!(batch.bytes_read, 0);
            assert!(batch.pending);
            assert_eq!(budget.remaining(), 1024);
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }
}
