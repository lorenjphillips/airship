use super::{Attempt, Value, json};

fn runtime(account: &str) -> &str {
    account
        .split_once(':')
        .map_or(account, |(runtime, _)| runtime)
}

impl Attempt {
    pub(super) fn runtime(&self) -> &str {
        runtime(&self.account)
    }

    pub fn active(&self) -> bool {
        matches!(self.state.as_str(), "starting" | "waiting" | "cancelling")
    }

    pub fn public(&self, installed: bool, logged_in: Option<bool>) -> Value {
        public_state(&self.account, Some(self), installed, logged_in)
    }
}

pub fn public_state(
    account: &str,
    attempt: Option<&Attempt>,
    installed: bool,
    logged_in: Option<bool>,
) -> Value {
    let active = attempt.filter(|attempt| attempt.active());
    let logged_in = logged_in.filter(|_| active.is_none());
    let attempt_state = attempt.map(|attempt| attempt.state.as_str());
    let state = match (installed, logged_in, attempt_state) {
        (false, _, _) => "not_installed",
        (_, Some(true), _) => "signed_in",
        (_, Some(false), None | Some("signed_in")) => "signed_out",
        (_, None, None | Some("signed_in")) => "unknown",
        (_, _, Some(outcome)) => outcome,
    };
    let progress = active.map(|attempt| &attempt.progress);
    json!({
        "runtime": runtime(account), "account": account, "email": null,
        "installed": installed, "logged_in": logged_in, "state": state,
        "attempt": attempt.map(|attempt| &attempt.id), "attempt_state": attempt_state,
        "expires_at": attempt.map(|attempt| attempt.expires_at),
        "url": progress.and_then(|p| p.url.as_ref()),
        "device_code": progress.and_then(|p| p.device_code.as_ref()),
        "manual_code": progress.is_some_and(|p| p.manual_code),
        "input_required": progress.is_some_and(|p| p.input_required)
    })
}
