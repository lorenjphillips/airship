pub mod attachments;
pub mod controls;
pub(crate) mod store;
pub mod transcript;
mod waiting;
pub use store::decision_public;
pub use waiting::{STALLED, STALLED_CODE, mark_waiting};

use crate::{
    decisions::Decision,
    observations::Fence,
    operations::{Authorization, RequestKey},
    storage::{self, Error, Result},
    units::lane::Nudge,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub fn forbid_forgery(text: &str) -> Result<()> {
    if text.match_indices('[').any(|(index, _)| {
        let mut chars = text[index + 1..].trim_start().chars();
        for expected in "answer".chars() {
            let Some(actual) = chars.next() else {
                return false;
            };
            if !actual.eq_ignore_ascii_case(&expected) && !(expected == 's' && actual == 'ſ') {
                return false;
            }
        }
        chars
            .next()
            .is_none_or(|next| !next.is_alphanumeric() && next != '_')
    }) {
        return Err(Error::AnswerForgery);
    }
    Ok(())
}

pub fn interrupt_fingerprint(
    launch: &str,
    session: Option<&str>,
    user: Option<&Value>,
    submitted_at: &Value,
) -> Result<String> {
    Ok(crate::operations::hash(&serde_json::to_vec(&(
        launch,
        session,
        user,
        submitted_at,
    ))?))
}

pub fn wait_duration(value: Option<&Value>) -> Result<std::time::Duration> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(std::time::Duration::ZERO);
    };
    let text = value
        .as_str()
        .map(String::from)
        .or_else(|| value.as_f64().map(|number| number.to_string()))
        .ok_or(Error::InvalidRequest("wait duration"))?;
    let (number, scale) = [
        ("ms", 0.001),
        ("s", 1.0),
        ("m", 60.0),
        ("h", 3600.0),
        ("d", 86400.0),
    ]
    .into_iter()
    .find_map(|(suffix, scale)| text.strip_suffix(suffix).map(|number| (number, scale)))
    .unwrap_or((&text, 1.0));
    let seconds = number
        .parse::<f64>()
        .map_err(|_| Error::InvalidRequest("wait duration"))?
        * scale;
    if !seconds.is_finite() || !(0.0..=86400.0).contains(&seconds) {
        return Err(Error::InvalidRequest("wait duration"));
    }
    std::time::Duration::try_from_secs_f64(seconds)
        .map_err(|_| Error::InvalidRequest("wait duration"))
}

pub fn ready(
    running: bool,
    phase: &str,
    complete: bool,
    observation: &crate::runtimes::Observation,
) -> &'static str {
    input_gate(
        running,
        phase,
        complete && observation.turn_active == Some(false),
        observation,
    )
}

pub fn first_input_ready(
    running: bool,
    phase: &str,
    observation: &crate::runtimes::Observation,
) -> &'static str {
    input_gate(
        running,
        phase,
        observation.activity == "idle" && observation.turn_active != Some(true),
        observation,
    )
}

fn input_gate(
    running: bool,
    phase: &str,
    ready: bool,
    observation: &crate::runtimes::Observation,
) -> &'static str {
    if !running {
        "not_running"
    } else if phase == "moving" {
        "unit_moving"
    } else if phase == "refreshing" {
        "refreshing"
    } else if observation.blocked.is_some() {
        "dialog_open"
    } else if observation.activity == "starting" {
        "starting"
    } else if !ready {
        "busy"
    } else if !observation.draft.is_empty() {
        "draft_in_input"
    } else {
        ""
    }
}

const SUBMITTED_ECHO: u64 = 10;

pub fn screen_follows(data: &Value, submitted: Option<&Message>) -> bool {
    submitted.is_none_or(|message| data["screen_after"] == message.id)
}

pub fn record_screen(data: &mut Value, submitted: Option<&Message>, echoed: bool, now: u64) {
    let Some(message) = submitted else { return };
    let submitted_at = message.delivered_at.unwrap_or_default();
    if !echoed || now >= submitted_at.saturating_add(SUBMITTED_ECHO) {
        data["screen_after"] = json!(message.id);
    }
}

pub fn omit_delivered(value: &mut Value) {
    let messages = value.pointer_mut("/queue/messages");
    if let Some(messages) = messages.and_then(Value::as_array_mut) {
        messages.retain(|message| message["status"] != "delivered");
    }
}

pub fn mark_held(value: &mut Value, projection: &crate::observations::Projection) {
    let queue = serde_json::from_value::<Queue>(value["queue"].clone()).ok();
    let submitted = queue.as_ref().and_then(Queue::last_submitted);
    let follows = screen_follows(&projection.data, submitted);
    waiting::note_input(value, &projection.data, follows);
    let rows = value["queue"]["messages"].as_array();
    let rows = rows.map_or(&[][..], Vec::as_slice);
    let ready = matches!(value["activity"].as_str(), Some("idle" | "asked"))
        && value["blocked"].is_null()
        && !rows.iter().any(|row| row["status"] == "delivering");
    if !ready || value["queue"]["waiting"]["unsubmitted"] != true {
        return;
    }
    let pending = rows.iter().find(|row| row["status"] == "pending");
    let Some(row) = pending.or_else(|| waiting::unconfirmed(value)) else {
        return;
    };
    let subject = pending.map_or("The", |_| "Queued messages are held: the");
    let text = json!(format!(
        "{subject} input box contains text that Airship can't confirm. It may be an earlier message that was typed but not submitted. Read it in Terminal, then submit or clear it."
    ));
    let id = row["id"].as_str().unwrap_or_default();
    value["blocked"] = json!({"kind": "input_held", "text": text, "options": [], "source": "queue", "fingerprint": format!("input:{id}"), "since": row["created"]});
    value["activity"] = json!("needs_you");
    value["reason"] = text.clone();
    value["wait_reason"] = text;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub text: String,
    pub attachments: Vec<attachments::Attachment>,
    pub status: String,
    #[serde(rename = "created", alias = "created_at")]
    pub created_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_receipt: Option<ControlReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nudge: Option<Nudge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tick: Option<String>,
    pub operation: String,
    pub draft: bool,
}
impl Message {
    pub fn takes_turn(&self) -> bool {
        !self.draft && self.tick.is_none() && self.nudge.is_none()
    }

    fn belongs_to(&self, revision: u64) -> bool {
        self.conversation_revision
            .is_none_or(|owner| owner == revision)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Queue {
    pub unit: String,
    pub revision: u64,
    pub messages: Vec<Message>,
}
impl Queue {
    pub fn last_submitted(&self) -> Option<&Message> {
        self.messages
            .iter()
            .filter(|message| message.status == "delivered" && !message.draft)
            .max_by_key(|message| message.delivered_at)
    }

    pub fn next_message(&self, revision: u64) -> Option<&Message> {
        ["delivering", "pending"].into_iter().find_map(|status| {
            self.messages
                .iter()
                .find(|message| message.status == status && message.belongs_to(revision))
        })
    }

    pub fn next_during_turn(&self, revision: u64) -> Option<&Message> {
        let mut waiting = self.messages.iter().filter(|message| {
            matches!(message.status.as_str(), "pending" | "delivering")
                && message.belongs_to(revision)
        });
        if waiting.clone().any(|message| message.status != "pending") {
            return None;
        }
        waiting
            .find(|message| message.draft || message.takes_turn())
            .filter(|message| message.takes_turn())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Send {
        unit: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        launch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conversation_revision: Option<u64>,
        text: String,
        attachments: Vec<attachments::Attachment>,
        draft: bool,
    },
    Edit {
        unit: String,
        revision: u64,
        id: String,
        text: String,
    },
    Cancel {
        unit: String,
        revision: u64,
        id: String,
    },
    Reorder {
        unit: String,
        revision: u64,
        ids: Vec<String>,
    },
    HostApproved {
        id: String,
        revision: u64,
        inventory_key: String,
        check: Value,
    },
    SettingsApproved {
        id: String,
        revision: u64,
        key: String,
        pushed: Vec<String>,
        pending: Vec<String>,
    },
    Answer {
        id: String,
        text: Option<String>,
        accept: bool,
        choose: Option<usize>,
    },
    Resolve {
        id: String,
    },
    AnswerBatch {
        ids: Vec<String>,
        asker: Option<String>,
    },
    Control {
        unit: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conversation_revision: Option<u64>,
        launch: String,
        session: Option<String>,
        kind: String,
        choice: Option<usize>,
        fingerprint: Option<String>,
    },
}
#[derive(Clone, Debug)]
pub struct Mutation {
    pub authorization: Authorization,
    pub generation: String,
    pub key: RequestKey,
    pub action: Action,
    pub dry_run: bool,
    pub answered_by: Option<Value>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Source {
    pub path: String,
    pub device: u64,
    pub inode: u64,
    pub offset: u64,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptCursor {
    pub offset: u64,
    pub skipping: bool,
    #[serde(default)]
    pub reader: u32,
}
impl ReceiptCursor {
    const READER: u32 = 2;

    pub fn at(offset: u64, skipping: bool) -> Self {
        Self {
            offset,
            skipping,
            reader: Self::READER,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attempt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub move_step: Option<crate::moves::Step>,
    pub id: String,
    pub fence: Fence,
    pub channel: String,
    pub text: String,
    pub created_at: u64,
    pub runtime: String,
    pub pane: String,
    pub socket: String,
    pub process: crate::storage::LaunchRoot,
    pub source: Option<Source>,
    pub baseline: Vec<String>,
    pub decisions: Vec<String>,
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    pub attachments: Vec<attachments::Attachment>,
    pub original: String,
    pub confirmed: bool,
    #[serde(default)]
    pub conversation_revision: Option<u64>,
    #[serde(default)]
    pub policy_revision: Option<u64>,
    #[serde(default)]
    pub first_input: bool,
    #[serde(default)]
    pub receipt_rule: ReceiptRule,
    #[serde(default)]
    pub receipt_closed: bool,
    #[serde(default)]
    pub receipt_cursor: Option<ReceiptCursor>,
    #[serde(default)]
    pub submit_intended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitted_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_stage: Option<InputStage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_diagnostic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<InputControl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_receipt: Option<ControlReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<Turn>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Turn {
    Allowed,
    Open,
    Held,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputControl {
    Clear,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputStage {
    Reserved,
    PasteRequested,
    NotAttempted,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlReceipt {
    pub kind: InputControl,
    pub session_id: String,
    pub conversation_revision: u64,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptRule {
    #[default]
    Exact,
    NativeWhitespaceV1,
}
impl Attempt {
    pub fn can_reconcile(&self) -> bool {
        !self.confirmed
            && (self.left_in_composer()
                || self.effect_intended()
                    && (!self.receipt_closed || self.control.is_none() && self.message.is_some()))
    }

    pub fn left_in_composer(&self) -> bool {
        self.receipt_closed && self.pasted_only()
    }

    pub fn receipt_position(&self, source: &Source) -> ReceiptCursor {
        self.receipt_cursor
            .filter(|cursor| cursor.reader == ReceiptCursor::READER)
            .unwrap_or(ReceiptCursor::at(source.offset, false))
    }

    pub fn pasted_only(&self) -> bool {
        !self.submit_intended
            && self.input_stage == Some(InputStage::PasteRequested)
            && self.message.is_some()
            && self.control.is_none()
            && matches!(self.channel.as_str(), "terminal" | "tick")
    }

    pub fn effect_intended(&self) -> bool {
        match self.channel.as_str() {
            "terminal" | "tick" => self.submit_intended,
            "Stop" | "SessionStart" => true,
            _ => false,
        }
    }
    pub fn receipt_matches(&self, native: &str, body: Option<&str>) -> bool {
        match self.receipt_rule {
            ReceiptRule::Exact => self.text == native,
            ReceiptRule::NativeWhitespaceV1 => {
                let solid = |text: &str| {
                    text.chars()
                        .filter(|character| !character.is_whitespace())
                        .collect::<String>()
                };
                let expected = solid(&self.text);
                !expected.is_empty()
                    && (expected == solid(native)
                        || body.is_some_and(|body| expected == solid(body)))
            }
        }
    }
    pub fn belongs_to(&self, revision: u64) -> bool {
        self.conversation_revision.unwrap_or(0) == revision
    }
}
#[derive(Clone, Debug)]
pub struct Intent {
    pub control: Option<InputControl>,
    pub fence: Fence,
    pub channel: String,
    pub source: Option<Source>,
    pub process: crate::storage::LaunchRoot,
    pub pane: String,
    pub socket: String,
    pub runtime: String,
    pub message: Option<String>,
    pub native_text: Option<String>,
    pub attachments: Vec<attachments::Attachment>,
    pub receipt_rule: ReceiptRule,
    pub turn: Option<Turn>,
}
#[derive(Clone, Debug)]
pub struct Evidence {
    pub attempt: String,
    pub unit: String,
    pub launch: String,
    pub session: String,
    pub source: Option<Source>,
    pub native_id: String,
    pub ts: f64,
    pub text: String,
    pub native_body: Option<String>,
    pub user: bool,
    pub token: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NativeReceipt {
    pub attempt: Attempt,
    pub native_id: String,
    pub ts: f64,
    #[serde(default)]
    pub source: Option<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_text: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct FrameworkMessage {
    pub check: String,
    pub min_gap: u64,
    pub completions: Vec<(String, String)>,
    pub nudge: Option<Nudge>,
    pub finding: Option<crate::framework::jobs::Finding>,
}

pub(crate) const COMPLETION: &str = "completion";

impl FrameworkMessage {
    pub(crate) fn tick(&self) -> String {
        match &self.nudge {
            _ if !self.completions.is_empty() => COMPLETION.into(),
            Some(nudge) => format!("{} {} {}", self.check, nudge.kind, nudge.url),
            None => self.check.clone(),
        }
    }
}

pub enum Request {
    Unsettled(String),
    Control(controls::Request),
    LookupSend(Box<Mutation>),
    Mutate(Box<Mutation>),
    FrameworkSend(Box<Mutation>, FrameworkMessage),
    Queue(String),
    TurnToken(String),
    Decisions,
    Arm(String),
    Job(String),
    Intent(Box<Intent>),
    MoveIntent {
        step: Box<crate::moves::Step>,
        intent: Box<Intent>,
    },
    MoveAttempt(crate::moves::StepKey),
    Receipt(String),
    InputAttempt(String),
    PasteIntent(String),
    NoInputEffect {
        attempt: String,
        reason: String,
    },
    SubmitIntent(String),
    Submitted(String),
    HoldIntent(String),
    HoldEnded {
        attempt: String,
        reason: String,
    },
    InputUncertain {
        attempt: String,
        reason: String,
    },
    SealClear {
        attempt: String,
        session: String,
    },
    Confirm(Box<Evidence>),
    ReceiptProgress {
        attempt: String,
        cursor: ReceiptCursor,
    },
    ReceiptIssue {
        attempt: String,
        reason: String,
        terminal: bool,
    },
    Supersede {
        fence: Fence,
    },
    ConfirmDraft {
        attempt: String,
        fence: Fence,
        text: String,
    },
    Attempts(String),
    PendingUnits,
    WorkUnits,
    Receipts {
        native_ids: Vec<String>,
        unit: String,
        session: String,
    },
    Poll(String),
    Withdraw {
        unit: String,
        id: String,
    },
    MessageError {
        unit: String,
        id: String,
        code: String,
        message: String,
    },
}
#[derive(Clone, Debug)]
pub enum Reply {
    Missing,
    Accepted {
        operation: String,
        result: Value,
        seq: u64,
    },
    Queue(Queue),
    Decisions(Vec<Decision>),
    Attempt(Option<Box<Attempt>>),
    Attempts(Vec<Attempt>),
    PendingUnits(Vec<String>),
    Receipts(Vec<NativeReceipt>),
    Receipt(Option<String>),
    Result(Value),
    Updated(bool),
}
impl Request {
    pub(crate) fn changes_state(&self) -> bool {
        match self {
            Self::Unsettled(_)
            | Self::LookupSend(_)
            | Self::Queue(_)
            | Self::TurnToken(_)
            | Self::Decisions
            | Self::Job(_)
            | Self::Attempts(_)
            | Self::InputAttempt(_)
            | Self::MoveAttempt(_)
            | Self::Receipt(_)
            | Self::PendingUnits
            | Self::WorkUnits
            | Self::Receipts { .. } => false,
            Self::Mutate(mutation) | Self::FrameworkSend(mutation, _) => !mutation.dry_run,
            _ => true,
        }
    }
    pub(crate) fn bytes(&self) -> Result<usize> {
        let bytes = match self {
            Self::Control(request) => request.bytes()?,
            Self::FrameworkSend(mutation, message) => {
                serde_json::to_vec(&(&mutation.action, message))?.len() + 4096
            }
            Self::LookupSend(mutation) | Self::Mutate(mutation) => {
                serde_json::to_vec(&mutation.action)?.len() + 4096
            }
            Self::Intent(intent) => {
                serde_json::to_vec(&(&intent.native_text, &intent.attachments))?.len() + 4096
            }
            Self::MoveIntent { step, intent } => {
                serde_json::to_vec(step)?.len()
                    + intent.native_text.as_ref().map_or(0, String::len)
                    + 4096
            }
            Self::Confirm(evidence) => {
                evidence.text.len()
                    + evidence.native_body.as_ref().map_or(0, String::len)
                    + evidence.native_id.len()
                    + 4096
            }
            _ => 4096,
        };
        if bytes > 4 * 1024 * 1024 {
            return Err(Error::StoreBusy);
        }
        Ok(bytes)
    }
}
pub async fn request(writer: &storage::Writer, request: Request) -> Result<Reply> {
    match writer.submit(storage::DbRequest::Delivery(request)).await? {
        storage::DbReply::Delivery(reply) => Ok(reply),
        _ => Err(Error::InvalidRequest("delivery reply")),
    }
}

#[cfg(test)]
mod held_tests;
