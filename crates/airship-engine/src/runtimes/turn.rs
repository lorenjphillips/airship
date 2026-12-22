use super::{Observation, ReadAdapter, claude, codex};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnReceipt {
    QueuedCommand,
    UserMessage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnInput {
    pub key: &'static str,
    pub receipt: TurnReceipt,
}

fn compacting(screen: &str) -> bool {
    let rows = screen.lines().rev().filter(|row| !row.trim().is_empty());
    rows.take(12).any(|row| {
        let row = row.to_lowercase();
        let row = row.trim_start_matches(|character: char| !character.is_alphanumeric());
        row.starts_with("compacting conversation") || row.starts_with("compacting context")
    })
}

impl ReadAdapter {
    pub fn turn_input(self) -> Option<TurnInput> {
        let receipt = match self {
            Self::Antigravity => return None,
            Self::Claude => TurnReceipt::QueuedCommand,
            Self::Codex => TurnReceipt::UserMessage,
        };
        Some(TurnInput {
            key: "Enter",
            receipt,
        })
    }

    pub fn takes_during_turn(self, text: &str) -> bool {
        self.turn_input().is_some() && !text.trim_start().starts_with(['/', '!'])
    }

    pub fn turn_gate(self, frame: &str, observation: &Observation, state: &Value) -> &'static str {
        if self.turn_input().is_none() || observation.turn_active != Some(true) {
            return "busy";
        }
        let screen = match self {
            Self::Codex => codex::screen::visible(frame, false),
            Self::Claude | Self::Antigravity => claude::screen::visible(frame, false),
        };
        if state["state"] == "compacting" || compacting(&screen) {
            return "compacting";
        }
        match self.composer_input(frame) {
            Some(_) if !observation.draft.is_empty() => "draft_in_input",
            Some(composer) if composer.text.trim_matches([' ', '\n', '─']).is_empty() => "",
            _ => "busy",
        }
    }

    pub(crate) fn turn_record(self, record: &Value) -> Option<Value> {
        let attachment = &record["attachment"];
        if self.turn_input()?.receipt != TurnReceipt::QueuedCommand
            || record["type"] != "attachment"
            || attachment["type"] != "queued_command"
            || attachment["commandMode"]
                .as_str()
                .is_some_and(|mode| mode != "prompt")
        {
            return None;
        }
        let mut user = record.clone();
        user["type"] = json!("user");
        user["message"] = json!({"role":"user","content":attachment["prompt"]});
        for field in ["origin", "isMeta"] {
            if !attachment[field].is_null() {
                user[field] = attachment[field].clone();
            }
        }
        Some(user)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE: &str = "● Reading\n✻ Working… (esc to interrupt)\n────────\n❯\u{a0}\n────────\n  ⏵⏵ bypass permissions on (shift+tab to cycle)\n";
    const CODEX: &str =
        "• Working (3s • esc to interrupt)\n\n› \n\n  fixture-model high · /fixture/workspace\n";

    fn gate(adapter: ReadAdapter, frame: &str, state: &Value) -> Option<&'static str> {
        let mut observation: Observation = serde_json::from_value(json!({
            "activity":"working","reason":"","since":null,"blocked":null,"draft":"","turn_active":true,
            "session_id":"session","transcript":null,"ctx_tokens":null,"last_message":"","model_seen":null
        }))
        .ok()?;
        adapter.delivery_screen(frame, &mut observation, 0);
        observation.blocked.is_none().then(|| {
            observation.turn_active = observation.turn_active.or(Some(true));
            adapter.turn_gate(frame, &observation, state)
        })
    }

    #[test]
    fn only_an_empty_input_box_in_a_running_turn_takes_input() {
        for (adapter, frame, marker, cursor) in [
            (ReadAdapter::Claude, CLAUDE, "❯\u{a0}", "7m"),
            (ReadAdapter::Codex, CODEX, "› ", "2m"),
        ] {
            let idle = json!({"state":"working"});
            assert_eq!(gate(adapter, frame, &idle), Some(""));
            let suggested = frame.replace(
                &format!("{marker}\n"),
                &format!("{marker}\u{1b}[{cursor}T\u{1b}[0;2mry this\n\u{1b}[0m"),
            );
            assert_eq!(gate(adapter, &suggested, &idle), Some(""));
            let draft = frame.replace(marker, &format!("{marker}half a thought"));
            assert_eq!(gate(adapter, &draft, &idle), Some("draft_in_input"));
            for label in [
                "Compacting conversation… (esc to interrupt)",
                "Compacting context (2s • esc to interrupt)",
            ] {
                let compacting = frame.replace("Working", label);
                assert_eq!(gate(adapter, &compacting, &idle), Some("compacting"));
            }
            let compacting = json!({"state":"compacting"});
            assert_eq!(gate(adapter, frame, &compacting), Some("compacting"));
            let boxless = "• Working (esc to interrupt)\n";
            assert_eq!(gate(adapter, boxless, &idle), Some("busy"));
            assert!(!adapter.takes_during_turn(" /compact"));
            assert!(!adapter.takes_during_turn("!ls"));
        }
        assert!(ReadAdapter::Antigravity.turn_input().is_none());
    }

    #[test]
    fn a_queued_command_is_receipt_evidence_and_a_chat_message() {
        let row = |mode: &str| json!({"type":"attachment","uuid":mode,"sessionId":"session","timestamp":"2026-01-01T00:00:00Z","attachment":{"type":"queued_command","prompt":"water the plants","commandMode":mode}});
        let held = json!({"type":"queue-operation","operation":"enqueue","sessionId":"session","content":"water the plants"});
        for record in [held, row("task-notification")] {
            assert!(ReadAdapter::Claude.turn_record(&record).is_none());
        }
        let shown = claude::transcript::Parser::for_transcript("session").feed(&row("prompt"), 0);
        assert_eq!(shown.len(), 1);
        assert_eq!(
            (&*shown[0].kind, &*shown[0].text),
            ("user", "water the plants")
        );
    }
}
