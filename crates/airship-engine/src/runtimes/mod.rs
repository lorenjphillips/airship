pub use read::SourceStamp;
mod read;

pub mod accounts;
mod activity;
#[cfg(test)]
mod activity_tests;
pub mod adoption;
pub mod antigravity;
pub mod claude;
pub mod codex;
pub(crate) mod composer;
mod delivery;
mod dialog_identity;
mod images;
pub use delivery::InputRender;
pub use dialog_identity::DIALOG_REVIEW_CHARS;
pub mod move_trust;
mod moves;
mod permissions;
mod prefix;
mod projects;
mod receipts;
pub use receipts::{ReceiptEvent, ReceiptIssue, ReceiptRead};
pub mod providers;
pub mod roster;
mod screen;
pub mod sessions;
mod sign_in_screen;
pub mod signin;
pub mod signout;
pub mod stub;
pub mod titles;
mod turn;
pub use turn::{TurnInput, TurnReceipt};
mod unsaved;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LaunchSpec {
    pub unit: String,
    pub cwd: String,
    pub unit_dir: String,
    pub mode: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lean: bool,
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
    #[serde(skip)]
    pub recovery_turn: Option<String>,
    pub skills_dir: Option<String>,
    pub extra_dirs: Vec<String>,
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_trust: Option<bool>,
}

impl LaunchSpec {
    pub fn provider_id(&self) -> Option<&str> {
        let provider = self.provider.as_ref()?;
        provider.as_str().or_else(|| provider["id"].as_str())
    }

    pub fn inherit_context_observation(&mut self, spec: &Self) {
        for key in [
            "AIRSHIP_CONTEXT_OBSERVATION_RESET",
            "AIRSHIP_OBSERVED_CONTEXT_WINDOW",
        ] {
            if let Some(value) = spec.env.get(key) {
                self.env.insert(key.into(), value.clone());
            } else {
                self.env.remove(key);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum RunnerLaunch {
    Exec,
    AppServer {
        #[serde(default)]
        origin: String,
        recovery_turn: Option<String>,
    },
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<(&'static str, String)>,
}

pub enum ExecStream<'a> {
    Claude(claude::exec::Stream),
    AppServer {
        runtime: &'a (dyn Runtime + Sync),
        stream: codex::ServerStream,
    },
    Lines {
        runtime: &'a (dyn Runtime + Sync),
        complete: bool,
        tokens: Option<u64>,
    },
}

impl<'a> ExecStream<'a> {
    pub fn new(
        runtime: &'a (dyn Runtime + Sync),
        session_id: &str,
        runner: Option<&RunnerLaunch>,
    ) -> Self {
        match runtime.read_adapter() {
            ReadAdapter::Claude => Self::Claude(claude::exec::Stream::new(session_id)),
            ReadAdapter::Codex if !matches!(runner, Some(RunnerLaunch::Exec)) => Self::AppServer {
                runtime,
                stream: codex::ServerStream::new(session_id, runner),
            },
            adapter => Self::Lines {
                runtime,
                complete: matches!(adapter, ReadAdapter::Antigravity),
                tokens: None,
            },
        }
    }

    pub fn observe(&mut self, line: &str) -> Result<Option<ExecEvent>, AdapterError> {
        match self {
            Self::Claude(stream) => Ok(stream.observe(line)?.map(|frame| frame.event)),
            Self::AppServer { runtime, stream } => {
                stream.observe(line)?;
                Ok(runtime.parse_exec_line(line))
            }
            Self::Lines {
                runtime,
                complete,
                tokens,
            } => {
                let event = runtime.parse_exec_line(line);
                if let Some(event) = &event {
                    *tokens = event.tokens.or(*tokens);
                    match event.kind.as_str() {
                        "error" => *complete = false,
                        "done" => *complete = true,
                        _ => (),
                    }
                }
                Ok(event)
            }
        }
    }

    pub fn finish(&self, exit: i32) -> (i32, Option<u64>) {
        let (complete, tokens) = match self {
            Self::AppServer { stream, .. } => {
                (matches!(stream, codex::ServerStream::Completed), None)
            }
            Self::Claude(stream) => (
                stream.finish(exit) == claude::exec::Terminal::Completed,
                stream.turn_tokens(),
            ),
            Self::Lines {
                complete, tokens, ..
            } => (*complete, *tokens),
        };
        (if exit == 0 && !complete { 1 } else { exit }, tokens)
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Value>,
}

impl TranscriptEvent {
    fn call_id(&self) -> Option<&str> {
        self.tool.as_ref()?["call_id"].as_str()
    }

    pub(crate) fn awaiting_result(&self) -> bool {
        self.tool
            .as_ref()
            .is_some_and(|tool| matches!(tool["status"].as_str(), Some("running" | "interrupted")))
    }

    fn bound_pending(
        events: &mut Vec<Self>,
        limit: usize,
        byte_limit: usize,
        size: impl Fn(&Self) -> usize,
    ) -> bool {
        let mut bytes = events.iter().map(&size).sum::<usize>();
        while events.len() > limit || bytes > byte_limit {
            let Some(index) = events.iter().position(|event| {
                event
                    .tool
                    .as_ref()
                    .is_some_and(|tool| tool["status"] == "interrupted")
            }) else {
                events.clear();
                return true;
            };
            bytes -= size(&events.remove(index));
        }
        false
    }

    fn interrupt(&mut self) -> Option<Self> {
        let tool = self.tool.as_mut()?;
        if tool["status"] != "running"
            || tool["input"]["run_in_background"] == true
            || tool["input"]["background"] == true
        {
            return None;
        }
        tool["status"] = Value::from("interrupted");
        Some(self.clone())
    }
}

pub trait Runtime: RuntimeRead {
    fn move_trust_dialog(&self) -> bool {
        false
    }
    fn trusts_at_launch(&self) -> bool {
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
        place: &crate::moves::arrival::Place<'_>,
        vault: &std::path::Path,
    ) -> Result<(), AdapterError> {
        self.read_adapter()
            .import_session(blob, bundle, place, vault)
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
    fn title_command(&self) -> Option<Vec<String>> {
        None
    }
    fn read_adapter(&self) -> ReadAdapter;
    fn capabilities(&self) -> std::collections::BTreeSet<String> {
        std::collections::BTreeSet::new()
    }
}

#[derive(Clone, Copy, Debug)]
pub enum ReadAdapter {
    Antigravity,
    Claude,
    Codex,
}

impl ReadAdapter {
    pub const ALL: [Self; 3] = [Self::Antigravity, Self::Claude, Self::Codex];

    pub fn refresh_mode(self) -> &'static str {
        match self {
            Self::Antigravity => "unsupported",
            Self::Claude => "handoff",
            Self::Codex => "compact",
        }
    }

    pub fn refresh_unavailable(self) -> Option<&'static str> {
        match self.refresh_mode() {
            "compact" | "handoff" => None,
            _ => Some("This runtime does not support Refresh Context."),
        }
    }

    pub fn refresh_input(self, text: &str) -> String {
        match self {
            Self::Antigravity => String::new(),
            Self::Claude => text.into(),
            Self::Codex => "/compact".into(),
        }
    }

    pub fn endpoint_spec(self) -> Option<&'static providers::EndpointSpec> {
        match self {
            Self::Antigravity => None,
            Self::Claude => Some(&claude::ENDPOINT),
            Self::Codex => Some(&codex::ENDPOINT),
        }
    }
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
    deadline: tokio::time::Instant,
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
            deadline: tokio::time::Instant::now()
                + duration.min(std::time::Duration::from_millis(10)),
        }
    }
    pub fn remaining(&self) -> usize {
        self.remaining
    }
    pub fn available(&self) -> bool {
        self.remaining > 0 && tokio::time::Instant::now() < self.deadline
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
    pub title: Option<String>,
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
    pub usage: Option<Value>,
    pub offset: u64,
}

pub enum Reader {
    Antigravity,
    Claude {
        reader: Box<claude::transcript::Reader>,
        path: Option<std::path::PathBuf>,
        context: Option<u64>,
        context_due: bool,
        source: Option<SourceStamp>,
    },
    Codex {
        reader: Box<codex::transcript::Reader>,
        headers: Box<codex::session::Headers>,
        path: Option<std::path::PathBuf>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReadPosition((u64, u64), (usize, usize));

impl Reader {
    pub fn verification_stamp(&self, path: &std::path::Path) -> Option<SourceStamp> {
        match self {
            Self::Codex {
                reader, headers, ..
            } => reader
                .validated_stamp(path)
                .filter(|stamp| headers.matches(path, stamp)),
            _ => SourceStamp::at(path),
        }
    }

    pub fn read_position(&self) -> Option<ReadPosition> {
        match self {
            Self::Codex {
                reader, headers, ..
            } => Some(ReadPosition(reader.progress(), headers.progress())),
            Self::Claude { reader, .. } => Some(ReadPosition(reader.progress(), (0, 0))),
            Self::Antigravity => None,
        }
    }
}

#[cfg(test)]
pub(crate) fn paused_clock() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
}

#[cfg(test)]
mod budget_tests;

impl ReadAdapter {
    pub fn observation_candidate(self, config: &std::path::Path, path: &std::path::Path) -> bool {
        match self {
            Self::Codex => {
                path.starts_with(config.join("sessions"))
                    && codex::session::filename_id(path).is_some()
            }
            _ => path.starts_with(config),
        }
    }
}
