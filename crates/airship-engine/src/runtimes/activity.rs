use super::{
    Observation, ReadAdapter, ReadInput, ReadTurn, Reader, claude, codex, prefix::UNVERIFIED,
};
use serde_json::Value;

impl ReadAdapter {
    pub fn observe_screen(self, frame: &str, observation: &mut Observation, now: i64) {
        self.delivery_screen(frame, observation, now);
        if let Some(blocked) = &observation.blocked {
            observation.activity = "needs_you".into();
            observation.reason = blocked.text.clone();
            observation.turn_active = Some(false);
        } else if observation.turn_active == Some(true) {
            observation.activity = "working".into();
            observation.reason.clear();
        }
    }
}

impl Reader {
    pub fn compaction_end(&self, state: &Value) -> Option<i64> {
        let Self::Claude { reader, .. } = self else {
            return None;
        };
        let updated = state["updated"].as_i64();
        reader
            .parser
            .compacted
            .filter(|at| state["state"] == "compacting" && updated.is_none_or(|hook| *at >= hook))
    }

    fn prefix_unverified(&self) -> bool {
        match self {
            Self::Antigravity => false,
            Self::Claude { reader, .. } => reader.prefix_unverified(),
            Self::Codex { reader, .. } => reader.prefix_unverified(),
        }
    }

    pub(super) fn defer(&self, turn: &mut ReadTurn, reason: &str) {
        turn.complete = false;
        turn.continuation = true;
        turn.observation.ctx_tokens = None;
        turn.window = None;
        turn.tokens = None;
        if matches!(self, Self::Codex { .. }) {
            turn.first_input_ready = false;
            turn.events.clear();
        }
        turn.retained = None;
        turn.diagnostic.get_or_insert_with(|| reason.into());
    }

    pub(super) fn hold_unverified(&self, turn: &mut ReadTurn) {
        if turn.complete
            && turn.observation.blocked.is_none()
            && turn.observation.turn_active == Some(false)
            && self.prefix_unverified()
        {
            self.defer(turn, UNVERIFIED);
        }
    }

    pub(super) fn reconcile_activity(&self, input: &ReadInput<'_>, turn: &mut ReadTurn) {
        if !turn.complete
            || turn.continuation
            || turn.reconciliation
            || turn.input_error.is_some()
            || !turn.history_seen
            || !input.running
            || input.processes.is_empty()
            || input.expected_session.is_none()
            || turn.observation.session_id.as_deref() != input.expected_session
            || turn.observation.blocked.is_some()
        {
            return;
        }
        let (adapter, ended) = match self {
            Self::Antigravity => return,
            Self::Claude { reader, .. } => {
                let updated = input.state["updated"].as_i64();
                let since_hook =
                    |at: Option<i64>| at.is_some_and(|at| updated.is_none_or(|hook| at >= hook));
                let compacting = input.state["state"] == "compacting";
                let compacted = self.compaction_end(input.state).is_some();
                if input.state["state"] == "ended"
                    || compacting && !compacted
                    || !claude::screen::first_input_ready(input.frame)
                {
                    return;
                }
                let ended = reader.parser.turn_active == Some(false)
                    && (compacted || since_hook(reader.parser.turn_completed));
                (ReadAdapter::Claude, ended)
            }
            Self::Codex { reader, .. } => {
                if !codex::screen::empty_composer(input.frame) {
                    return;
                }
                (
                    ReadAdapter::Codex,
                    reader.parser.state.turn_active == Some(false),
                )
            }
        };
        if !adapter
            .composer_input(input.frame)
            .is_some_and(|composer| composer.text.trim().is_empty())
            || turn.events.iter().any(|event| {
                event
                    .tool
                    .as_ref()
                    .is_some_and(|tool| tool["status"] == "running")
            })
        {
            return;
        }
        let quiet_reply = !input.recent
            && input.state["updated"]
                .as_i64()
                .is_none_or(|at| input.now.saturating_sub(at) >= 20)
            && turn
                .events
                .iter()
                .rev()
                .find(|event| matches!(event.kind.as_str(), "user" | "assistant"))
                .is_some_and(|event| event.kind == "assistant");
        if !ended && !quiet_reply {
            return;
        }
        if !ended && self.prefix_unverified() {
            self.defer(turn, UNVERIFIED);
            return;
        }
        turn.observation.turn_active = Some(false);
        turn.observation.activity = if turn.observation.last_message.trim_end().ends_with('?') {
            "asked"
        } else {
            "idle"
        }
        .into();
        turn.observation.reason.clear();
    }
}
