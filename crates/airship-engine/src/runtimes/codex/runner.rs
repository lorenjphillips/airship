use super::{error, launch::APP_SERVER, session, valid_turn_id};
use crate::{
    runtimes::{AdapterError, LaunchSpec, ReadAdapter, RunnerLaunch},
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

impl RunnerLaunch {
    pub(crate) fn recovering(&self) -> bool {
        matches!(
            self,
            Self::AppServer {
                recovery_turn: Some(_)
            }
        )
    }

    pub(crate) fn can_retry(step: &Step) -> bool {
        !matches!(
            step.execution.as_ref().and_then(|e| e.runner.as_ref()),
            Some(Self::AppServer { .. })
        ) || step
            .result
            .as_ref()
            .is_some_and(|result| result["exit"] == 0)
    }
}

impl ReadAdapter {
    pub fn check_runner_retry(
        self,
        settings: &Value,
        saved: Option<&Step>,
    ) -> Result<(), AdapterError> {
        if !saved.is_none_or(RunnerLaunch::can_retry)
            || matches!(self, Self::Codex) && settings[SETTING] == true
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
            RunnerLaunch::AppServer { recovery_turn } => {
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
    if input.resume_id.is_some()
        || previous.is_some_and(|e| e.stopped && e.dispatching || e.recovering())
    {
        match previous.and_then(|e| e.runner.as_ref()) {
            Some(RunnerLaunch::Exec) => return Ok(RunnerLaunch::Exec),
            None if !required && !automatic => return Ok(RunnerLaunch::Exec),
            _ => (),
        }
        let thread = step.session_id.as_str();
        if input.session_id.as_deref() != Some(thread)
            || input.resume_id.as_deref().is_some_and(|id| id != thread)
        {
            return Err(uncertain());
        }
        let turn = previous
            .and_then(|e| recovery(e, thread))
            .ok_or_else(uncertain)?;
        return Ok(RunnerLaunch::AppServer {
            recovery_turn: Some(turn),
        });
    }
    if required
        || automatic
            && !again
            && input.session_id.is_none()
            && previous.is_none()
            && input.env.contains_key("AIRSHIP_BIN")
            && supported(probe).await
    {
        return Ok(RunnerLaunch::AppServer {
            recovery_turn: None,
        });
    }
    Ok(RunnerLaunch::Exec)
}

async fn supported<F: Future<Output = Option<Vec<u8>>>>(probe: impl Fn(Vec<String>) -> F) -> bool {
    let Some(version) = probe(vec!["codex".into(), "--version".into()]).await else {
        return false;
    };
    if super::super::roster::native_version(&version, &[]).as_deref() != Some("0.177.3") {
        return false;
    }
    let Some(help) = probe(vec!["codex".into(), "app-server".into(), "--help".into()]).await else {
        return false;
    };
    std::str::from_utf8(&help).is_ok_and(|help| {
        help.split_whitespace().any(|word| word == "--listen") && help.contains("stdio://")
    })
}

fn uncertain() -> AdapterError {
    error(
        "busy",
        "cannot verify the previous App Server turn; inspect the saved execution",
    )
}

#[derive(Deserialize)]
struct Receipt {
    #[serde(rename = "type")]
    kind: String,
    thread_id: String,
    turn_id: Option<String>,
}

fn recovery(execution: &Execution, thread: &str) -> Option<String> {
    if !session::valid_id(thread) {
        return None;
    }
    if let Some(RunnerLaunch::AppServer {
        recovery_turn: Some(turn),
    }) = &execution.runner
    {
        return valid_turn_id(turn).then(|| turn.clone());
    }
    if !execution.stopped || !execution.dispatching {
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
    let mut receipt = |kind: &str| {
        let mut line = Vec::new();
        input.read_until(b'\n', &mut line).ok()?;
        let row: Receipt = serde_json::from_slice(&line).ok()?;
        (line.ends_with(b"\n") && row.kind == kind && row.thread_id == thread).then_some(row)
    };
    if receipt("thread.started")?.turn_id.is_some() {
        return None;
    }
    receipt("turn.started")?
        .turn_id
        .filter(|id| valid_turn_id(id))
}
