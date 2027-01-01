pub(super) mod launch;
pub mod screen;
pub mod session;
pub(super) mod signin;
pub mod transcript;
pub mod usage;

use super::{AdapterError, ExecEvent, LaunchPlan, LaunchSpec, ReadAdapter, Runtime, RuntimeRead};

pub(super) fn environment() -> std::collections::BTreeMap<String, String> {
    std::collections::BTreeMap::from([
        ("AGY_ACP_FORCE_FILE_STORAGE".into(), "1".into()),
        ("AGY_CLI_DISABLE_AUTO_UPDATE".into(), "true".into()),
    ])
}

#[derive(Default)]
pub struct Antigravity;

fn error(code: &str, message: &str) -> AdapterError {
    AdapterError {
        code: code.into(),
        message: message.into(),
    }
}

pub(super) fn unsupported() -> AdapterError {
    error(
        "unsupported",
        "Antigravity does not expose verified native evidence for this operation; use Attach",
    )
}

impl RuntimeRead for Antigravity {
    fn read_adapter(&self) -> ReadAdapter {
        ReadAdapter::Antigravity
    }
}

impl Runtime for Antigravity {
    fn launch(&self, spec: &LaunchSpec) -> Result<LaunchPlan, AdapterError> {
        self.plan(spec, false)
    }
    fn resume(&self, spec: &LaunchSpec) -> Result<LaunchPlan, AdapterError> {
        self.plan(spec, true)
    }
    fn parse_exec_line(&self, line: &str) -> Option<ExecEvent> {
        (!line.is_empty()).then(|| ExecEvent {
            session_id: None,
            kind: "assistant".into(),
            text: line.into(),
            tokens: None,
            outcome: None,
        })
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod transcript_tests;
