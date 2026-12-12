use crate::runtimes::{Observation, ReadBudget, ReadInput, ReadTurn};

pub fn observe(input: &ReadInput<'_>, budget: &mut ReadBudget) -> ReadTurn {
    let session_id = super::session::selected(input, budget);
    let transcript = session_id
        .as_deref()
        .and_then(|id| super::session::path(input.config, id))
        .map(|path| path.display().to_string());
    let present = transcript.is_some();
    let diagnostic =
        "Antigravity native transcript and input readiness are unavailable; use Attach";
    ReadTurn {
        title: None,
        observation: Observation {
            activity: if input.running { "unknown" } else { "exited" }.into(),
            reason: diagnostic.into(),
            since: None,
            blocked: None,
            draft: String::new(),
            turn_active: None,
            session_id,
            transcript,
            ctx_tokens: None,
            last_message: String::new(),
            model_seen: None,
        },
        events: Vec::new(),
        retained: None,
        continuation: false,
        complete: present,
        first_input_ready: false,
        source_present: present,
        input_error: Some(diagnostic.into()),
        history_seen: false,
        reconciliation: false,
        reset: false,
        diagnostic: Some(diagnostic.into()),
        window: None,
        tokens: None,
        usage: None,
        offset: 0,
    }
}
