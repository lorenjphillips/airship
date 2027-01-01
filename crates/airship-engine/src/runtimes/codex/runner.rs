use super::{error, launch::APP_SERVER, session, valid_turn_id};
use crate::{
    doctor::{Check, Level},
    runtimes::{AdapterError, LaunchSpec, ReadAdapter, RunnerLaunch, roster},
    units::{step_exec::Execution, steps::Step},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs::OpenOptions,
    io::{BufRead, BufReader, Read},
    os::unix::fs::OpenOptionsExt,
};

const SETTING: &str = "launch.codex_app_server";

impl Step {
    pub fn can_recover_turn(&self, launch: &str) -> bool {
        !launch.is_empty()
            && session::valid_id(&self.session_id)
            && matches!(&self.runner, Some(RunnerLaunch::AppServer { origin, .. }) if origin == launch)
    }

    pub fn prepare_move(&mut self) {
        let execution = self.execution.take();
        if let Some(RunnerLaunch::AppServer { recovery_turn, .. }) = &mut self.runner
            && recovery_turn.is_none()
            && let Some(execution) = execution
        {
            *recovery_turn = acknowledged(&execution, &self.session_id);
        }
    }
}

impl RunnerLaunch {
    pub(crate) fn can_stage(step: &Step, next: Option<&Self>) -> bool {
        if step.execution.as_ref().is_some_and(|e| !e.stopped) {
            return step.runner.as_ref() == next;
        }
        match &step.runner {
            Some(Self::AppServer {
                origin,
                recovery_turn: None,
            }) => {
                matches!(next, Some(Self::AppServer { origin: prior, recovery_turn: Some(id) })
                    if origin == prior && valid_turn_id(id) && session::valid_id(&step.session_id)
                        && step.execution.as_ref().is_some_and(|e| e.dispatching))
            }
            Some(prior) => Some(prior) == next,
            None => {
                !matches!(roster::adapter(&step.runtime), Some(ReadAdapter::Codex))
                    || step.session_id.is_empty() && step.execution.is_none() && next.is_some()
            }
        }
    }

    pub(crate) fn can_retry(step: &Step) -> bool {
        match step.runner {
            Some(Self::Exec) => true,
            Some(Self::AppServer { .. }) => step.result.as_ref().is_some_and(|r| r["exit"] == 0),
            None => !matches!(roster::adapter(&step.runtime), Some(ReadAdapter::Codex)),
        }
    }
}

impl ReadAdapter {
    pub fn resuming_runner(self, step: &Step) -> bool {
        step.phase != "finished"
            && (step.phase == "unfinished"
                || matches!(self, Self::Codex) && !step.session_id.is_empty()
                || step.execution.as_ref().is_some_and(|e| e.dispatching))
    }

    pub fn check_runner_retry(
        self,
        settings: &Value,
        saved: Option<&Step>,
    ) -> Result<(), AdapterError> {
        if !saved.is_none_or(RunnerLaunch::can_retry)
            || matches!(self, Self::Codex) && (settings[SETTING] == true || saved.is_none())
        {
            return Err(error(
                "unsupported",
                "Codex App Server cannot replay this runner step",
            ));
        }
        Ok(())
    }

    pub async fn prepare_runner<F: Future<Output = Option<Vec<u8>>>>(
        self,
        input: &mut LaunchSpec,
        settings: &Value,
        again: bool,
        step: &Step,
        probe: impl Fn(Vec<String>) -> F,
    ) -> Result<RunnerLaunch, AdapterError> {
        let launch = match self {
            Self::Codex => select(input, settings, again, step, probe).await?,
            _ => RunnerLaunch::Exec,
        };
        input.recovery_turn = None;
        input.mode = match &launch {
            RunnerLaunch::Exec => "exec",
            RunnerLaunch::AppServer { recovery_turn, .. } => {
                if let Some(id) = recovery_turn {
                    input.recovery_turn = Some(id.clone());
                    input.resume_id = Some(step.session_id.clone());
                    input.prompt = None;
                    input.brief = None;
                }
                APP_SERVER
            }
        }
        .into();
        Ok(launch)
    }
}

async fn select<F: Future<Output = Option<Vec<u8>>>>(
    input: &LaunchSpec,
    settings: &Value,
    again: bool,
    step: &Step,
    probe: impl Fn(Vec<String>) -> F,
) -> Result<RunnerLaunch, AdapterError> {
    let required = settings[SETTING] == true;
    let automatic = settings.get(SETTING) == Some(&Value::Null)
        && input.provider.is_none()
        && input.env.get("AIRSHIP_ACCESS").is_some_and(|v| v == "read");
    let previous = step.execution.as_ref();
    let thread = step.session_id.as_str();
    if !thread.is_empty()
        || input.resume_id.is_some()
        || input.session_id.is_some()
        || previous.is_some_and(|e| e.dispatching)
        || step.phase == "unfinished"
    {
        if !session::valid_id(thread)
            || input.session_id.as_deref() != Some(thread)
            || input.resume_id.as_deref().is_some_and(|id| id != thread)
        {
            return Err(uncertain());
        }
        let (origin, turn) = match &step.runner {
            Some(RunnerLaunch::Exec) if input.resume_id.is_some() => return Ok(RunnerLaunch::Exec),
            Some(RunnerLaunch::AppServer {
                origin,
                recovery_turn: Some(id),
            }) if valid_turn_id(id) => (origin, id.clone()),
            Some(RunnerLaunch::AppServer {
                origin,
                recovery_turn: None,
            }) => (
                origin,
                previous
                    .and_then(|e| acknowledged(e, thread))
                    .ok_or_else(uncertain)?,
            ),
            _ => return Err(uncertain()),
        };
        return Ok(RunnerLaunch::AppServer {
            origin: origin.clone(),
            recovery_turn: Some(turn),
        });
    }
    if previous.is_some() || step.runner.is_some() {
        return match &step.runner {
            Some(RunnerLaunch::AppServer {
                recovery_turn: Some(_),
                ..
            }) => Err(uncertain()),
            Some(launch) if previous.is_some() => Ok(launch.clone()),
            _ => Err(uncertain()),
        };
    }
    if required
        || automatic && !again && input.env.contains_key("AIRSHIP_BIN") && supported(probe).await
    {
        return Ok(RunnerLaunch::AppServer {
            origin: step.launch_id.clone(),
            recovery_turn: None,
        });
    }
    Ok(RunnerLaunch::Exec)
}

const ACCEPTED_VERSIONS: &[&str] = &["0.177.3"];

enum Fallback {
    Version,
    HelpUnavailable,
    HelpChanged,
}

async fn supported<F: Future<Output = Option<Vec<u8>>>>(probe: impl Fn(Vec<String>) -> F) -> bool {
    let adapter = ReadAdapter::Codex;
    let Some(version) = probe(roster::native_argv(adapter, "version")).await else {
        return false;
    };
    compatibility(&version, || {
        probe(roster::native_argv(adapter, "runner-help"))
    })
    .await
    .is_ok()
}

async fn compatibility<F: Future<Output = Option<Vec<u8>>>>(
    version: &[u8],
    help: impl FnOnce() -> F,
) -> Result<(), Fallback> {
    let version = version.strip_suffix(b"\n").unwrap_or(version);
    if !std::str::from_utf8(version)
        .ok()
        .and_then(|line| line.strip_prefix("codex-cli "))
        .is_some_and(|number| ACCEPTED_VERSIONS.contains(&number))
    {
        return Err(Fallback::Version);
    }
    let help = help().await.ok_or(Fallback::HelpUnavailable)?;
    std::str::from_utf8(&help)
        .is_ok_and(|help| {
            let mut lines = help.lines().map(str::trim);
            lines.find(|line| line.starts_with("--listen")) == Some("--listen <URL>")
                && lines.next()
                    == Some("Transport endpoint URL. Supported values: `stdio://` (default),")
                && lines.find(|line| line.starts_with(['-', '['])) == Some("[default: stdio://]")
                && !lines.any(|line| line.starts_with("--listen"))
        })
        .then_some(())
        .ok_or(Fallback::HelpChanged)
}

impl ReadAdapter {
    pub fn runner_probe_stdout_only(self, kind: &str) -> bool {
        matches!(self, Self::Codex) && matches!(kind, "version" | "runner-help")
    }

    pub async fn automatic_runner_check<F: Future<Output = Option<Vec<u8>>>>(
        self,
        host: &str,
        version: &[u8],
        installed: &str,
        help: impl FnOnce() -> F,
    ) -> Option<Check> {
        if !matches!(self, Self::Codex) {
            return None;
        }
        let (reason, message) = match compatibility(version, help).await.err()? {
            Fallback::Version => (
                "unsupported_version",
                "the version output is outside the tested list",
            ),
            Fallback::HelpUnavailable => ("help_unavailable", "app-server --help failed"),
            Fallback::HelpChanged => (
                "help_changed",
                "app-server --help no longer confirms the expected stdio default",
            ),
        };
        let installed = if installed.is_empty() {
            "unknown"
        } else {
            installed
        };
        Some(Check::new(
            &format!("runtime.codex.exec.{reason}"),
            Level::Warn,
            format!("{host}: Codex {installed} uses exec for automatic turns because {message} (App Server disabled)"),
        ).detail(installed))
    }
}

fn uncertain() -> AdapterError {
    error(
        "busy",
        "cannot verify the previous Codex turn; inspect the saved execution",
    )
}

#[derive(Deserialize)]
struct Receipt {
    #[serde(rename = "type")]
    kind: String,
    thread_id: String,
    turn_id: Option<String>,
    status: Option<String>,
    message: Option<String>,
    error: Option<Value>,
}

pub enum ServerStream {
    Thread(String),
    Turn(String, usize),
    Active(String, String),
    Completed,
    Failed,
}

impl ServerStream {
    pub(crate) fn new(thread: &str, runner: Option<&RunnerLaunch>) -> Self {
        match runner {
            Some(RunnerLaunch::AppServer {
                recovery_turn: None,
                ..
            }) => Self::Thread(thread.into()),
            Some(RunnerLaunch::AppServer {
                recovery_turn: Some(id),
                ..
            }) if session::valid_id(thread) && valid_turn_id(id) => {
                Self::Active(thread.into(), id.clone())
            }
            _ => Self::Failed,
        }
    }

    pub(crate) fn observe(&mut self, line: &str) -> Result<(), AdapterError> {
        let state = std::mem::replace(self, Self::Failed);
        let row: Receipt = serde_json::from_str(line).map_err(|_| uncertain())?;
        *self = match state {
            Self::Thread(expected)
                if row.kind == "thread.started"
                    && row.turn_id.is_none()
                    && session::valid_id(&row.thread_id)
                    && (expected.is_empty() || expected == row.thread_id)
                    && line.len() < 4096 =>
            {
                Self::Turn(row.thread_id, 4096 - line.len() - 1)
            }
            Self::Turn(thread, remaining)
                if row.kind == "turn.started"
                    && row.thread_id == thread
                    && line.len() < remaining =>
            {
                Self::Active(
                    thread,
                    row.turn_id
                        .filter(|id| valid_turn_id(id))
                        .ok_or_else(uncertain)?,
                )
            }
            Self::Active(thread, turn)
                if row.thread_id == thread && row.turn_id.as_ref() == Some(&turn) =>
            {
                match row.kind.as_str() {
                    "turn.completed"
                        if row.status.as_deref() == Some("completed")
                            && row.error.is_none()
                            && row.message.is_some_and(|s| !s.trim().is_empty()) =>
                    {
                        Self::Completed
                    }
                    "turn.failed" => Self::Failed,
                    "item.completed" | "item.updated" | "item.denied" => Self::Active(thread, turn),
                    _ => return Err(uncertain()),
                }
            }
            _ => return Err(uncertain()),
        };
        Ok(())
    }
}

fn acknowledged(execution: &Execution, thread: &str) -> Option<String> {
    if !execution.stopped || !execution.dispatching || !session::valid_id(thread) {
        return None;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(execution.directory.join("stdout"))
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut input = BufReader::new(file.take(4096));
    let mut stream = ServerStream::Thread(thread.into());
    for _ in 0..2 {
        let mut line = String::new();
        input.read_line(&mut line).ok()?;
        stream.observe(line.strip_suffix('\n')?).ok()?;
    }
    match stream {
        ServerStream::Active(_, turn) => Some(turn),
        _ => None,
    }
}
