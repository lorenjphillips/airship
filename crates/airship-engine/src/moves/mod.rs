pub mod arrival;
pub mod carry;
pub(crate) mod command;
pub mod landing;
pub mod options;
pub mod preflight;
pub mod recovery;
pub mod retention;
pub mod rollback;
pub mod session;
pub mod sign_in;
pub(crate) mod store;
pub mod transfer;
pub mod workspace;

use crate::storage::{self, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Source,
    Destination,
}

impl Role {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Destination => "destination",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Leased,
    Quiescing,
    Frozen,
    Snapshotted,
    Committing,
    Released,
    Cancelled,
    RollingBack,
    RolledBack,
    Reserved,
    Staged,
    Prepared,
    Starting,
    Verified,
    Live,
    Committed,
    Aborted,
    Expired,
}

impl State {
    pub fn role(self) -> Role {
        match self {
            Self::Leased
            | Self::Quiescing
            | Self::Frozen
            | Self::Snapshotted
            | Self::Committing
            | Self::Released
            | Self::Cancelled
            | Self::RollingBack
            | Self::RolledBack => Role::Source,
            _ => Role::Destination,
        }
    }

    pub fn terminal(self) -> bool {
        matches!(
            self,
            Self::Released
                | Self::Cancelled
                | Self::RolledBack
                | Self::Committed
                | Self::Aborted
                | Self::Expired
        )
    }

    pub fn permits(self, to: Self) -> bool {
        matches!(
            (self, to),
            (Self::Leased, Self::Quiescing | Self::Cancelled)
                | (Self::Quiescing, Self::Frozen | Self::Cancelled)
                | (Self::Frozen, Self::Snapshotted | Self::RollingBack)
                | (Self::Snapshotted, Self::Committing | Self::RollingBack)
                | (Self::Committing, Self::Released | Self::RollingBack)
                | (Self::RollingBack, Self::RolledBack)
                | (Self::Reserved, Self::Staged | Self::Aborted | Self::Expired)
                | (Self::Staged, Self::Prepared | Self::Aborted | Self::Expired)
                | (
                    Self::Prepared,
                    Self::Starting | Self::Aborted | Self::Expired
                )
                | (Self::Starting, Self::Verified | Self::Aborted)
                | (Self::Verified, Self::Live)
                | (Self::Live, Self::Committed)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Preflight,
    Reserve,
    Quiesce,
    Freeze,
    Snapshot,
    Transfer,
    Prepare,
    Fence,
    Start,
    Verify,
    Go,
    Release,
    Finalize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub id: String,
    pub unit: String,
    pub source: String,
    pub destination: String,
    pub source_generation: String,
    pub destination_generation: String,
    pub source_launch: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Driver {
    pub host: String,
    pub operation: String,
    pub service_generation: String,
    pub epoch: u64,
    pub beat: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreezeProof {
    pub launch: String,
    pub process_identity: String,
    pub source_stopped_at: u64,
    pub session_quiescent_at: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopped_processes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FenceProof {
    pub binding: Binding,
    pub manifest_sha256: String,
    pub source_revision: u64,
    pub driver_epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DestinationProof {
    pub binding: Binding,
    pub manifest_sha256: String,
    pub destination_revision: u64,
    pub state: State,
    pub process_stopped: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Evidence {
    None,
    Frozen(FreezeProof),
    Manifest {
        sha256: String,
        freeze: FreezeProof,
    },
    Prepared {
        workspace_digest: String,
        created: Vec<Value>,
    },
    Fence(FenceProof),
    Verified {
        launch: String,
        session_id: Option<String>,
        receipt: String,
    },
    RunnerGoPrepared {
        launch: String,
        text: String,
    },
    GoPrepared {
        launch: String,
        session: String,
        source: crate::delivery::Source,
        text: String,
    },
    Continuation {
        launch: String,
        session: String,
        attempt: Option<String>,
        receipt: Option<String>,
        reason: Option<String>,
    },
    Delivered {
        attempt: String,
        receipt: String,
    },
    Destination(DestinationProof),
    ForcedDestinationDown {
        host: String,
    },
    Stopped {
        launch: String,
        process_identity: String,
    },
    Restored {
        launch: String,
        receipt: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub binding: Binding,
    pub role: Role,
    pub state: State,
    pub phase: Phase,
    pub name: String,
    pub revision: u64,
    pub driver: Driver,
    pub spec: Value,
    pub report: Value,
    pub freeze: Option<FreezeProof>,
    pub manifest_sha256: Option<String>,
    pub fence: Option<FenceProof>,
    pub destination_launch: Option<String>,
    pub verified_launch: Option<String>,
    pub session_id: Option<String>,
    pub wait_reason: Option<String>,
    pub created: u64,
    pub updated: u64,
    pub expires: Option<u64>,
    pub failed_phase: Option<Phase>,
    pub error: Option<String>,
    pub hint: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Create {
    pub binding: Binding,
    pub role: Role,
    pub driver: Driver,
    pub spec: Value,
    pub report: Value,
    pub expected_unit_revision: Option<u64>,
    pub destination_name: String,
    pub slots: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepKey {
    pub move_id: String,
    pub role: Role,
    pub phase: Phase,
    pub phase_epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub key: StepKey,
    pub driver: Driver,
    pub expected_revision: u64,
    pub to: State,
    pub launch_id: Option<String>,
    pub evidence: Evidence,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Intended,
    Completed,
    Failed,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub step: Step,
    pub outcome: Outcome,
    pub record: Record,
    pub failure: Option<String>,
    pub receipt: Option<Evidence>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MoveEvent {
    pub ts: u64,
    pub host: String,
    pub phase: Option<Phase>,
    pub status: String,
    pub msg: String,
    pub revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct View {
    pub source: Option<Record>,
    pub destination: Option<Record>,
    pub attempts: Vec<Attempt>,
    pub events: Vec<MoveEvent>,
}

impl View {
    pub fn quiesced(&self) -> Option<u64> {
        let done = |attempt: &&Attempt| {
            attempt.step.key.phase == Phase::Quiesce && attempt.outcome == Outcome::Completed
        };
        let attempt = self.attempts.iter().find(done)?;
        Some(attempt.record.updated)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Carry {
    pub steps: Vec<crate::units::steps::Step>,
    pub decisions: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remote_reported: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Request {
    DestinationTrust {
        id: String,
        driver: Driver,
        revision: u64,
        created: Vec<Value>,
        workspace_created: bool,
        runtime_dialog: bool,
    },
    Active,
    TransportFailure {
        id: String,
        driver: Driver,
        message: String,
        window: u64,
    },
    SelfHeal {
        id: String,
        revision: u64,
        stale_before: u64,
    },
    RunnerHold {
        unit: String,
        launch: String,
    },
    Carry {
        id: String,
    },
    ImportCarry {
        id: String,
        driver: Driver,
        #[serde(flatten)]
        carry: Carry,
    },
    Peer(Box<Record>),
    Reconcile {
        id: String,
    },
    Reconciled {
        id: String,
        role: Role,
        salvage: Option<String>,
        stopped: bool,
    },
    UnitLaunch {
        id: String,
        driver: Driver,
        launch: String,
        rollback: bool,
        spec: Box<crate::units::Spec>,
    },
    Decisions {
        id: String,
        driver: Driver,
        restore: bool,
    },
    Inspect {
        id: String,
    },
    Create(Box<Create>),
    Read {
        id: String,
        role: Role,
    },
    List {
        active_only: bool,
    },
    Claim {
        id: String,
        role: Role,
        expected_revision: u64,
        driver: Driver,
        take_over: bool,
    },
    Wait {
        id: String,
        expected_revision: u64,
        driver: Driver,
        reason: Option<String>,
    },
    Intent(Box<Step>),
    Resolve {
        key: StepKey,
        driver: Driver,
        outcome: Outcome,
        failure: Option<String>,
        evidence: Box<Evidence>,
    },
}

#[derive(Clone, Debug)]
pub enum Reply {
    Active(bool),
    Carry(Carry),
    Launch {
        unit: Box<crate::units::Unit>,
        launch: Box<crate::units::Launch>,
    },
    View(Box<View>),
    Record(Box<Record>),
    Records(Vec<Record>),
    Attempt {
        attempt: Box<Attempt>,
        replay: bool,
    },
}

pub async fn request(writer: &storage::Writer, request: Request) -> Result<Reply> {
    match writer.submit(storage::DbRequest::Moves(request)).await? {
        storage::DbReply::Moves(reply) => Ok(reply),
        _ => Err(Error::Closed),
    }
}

impl Request {
    pub(crate) fn changes_state(&self) -> bool {
        !matches!(
            self,
            Self::Read { .. }
                | Self::List { .. }
                | Self::Active
                | Self::Inspect { .. }
                | Self::Carry { .. }
        )
    }

    pub(crate) fn bytes(&self) -> Result<usize> {
        use crate::units::session_ops;
        let mut limit = 256 * 1024;
        if let Self::ImportCarry { carry, .. } = self
            && !carry.remote_reported.is_empty()
        {
            if carry.remote_reported.len() > session_ops::MAX_REMOTE_RECEIPTS
                || !carry.remote_reported.iter().all(|key| {
                    key.split_once(':')
                        .is_some_and(|(id, launch)| session_ops::valid_completion(id, launch))
                })
            {
                return Err(Error::InvalidRequest("move_receipts"));
            }
            limit +=
                serde_json::to_vec(&carry.remote_reported)?.len() + r#","remote_reported":"#.len();
        }
        let bytes = serde_json::to_vec(self)?.len();
        if bytes > limit {
            return Err(Error::InvalidRequest("move_request"));
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests;

pub fn response_timeout(
    invocation: &airship_protocol::ipc::Invocation,
) -> Result<Option<std::time::Duration>> {
    use airship_protocol::CommandId;
    use std::time::Duration;
    let arguments = &invocation.arguments;
    let options = &invocation.options;
    Ok(match invocation.command {
        CommandId::Move | CommandId::MoveResume | CommandId::InternalMoveCommit => {
            Some(Duration::from_secs(180))
        }
        CommandId::MoveWait => Some(
            crate::delivery::wait_duration(arguments.get("timeout"))?.max(Duration::from_secs(120))
                + Duration::from_secs(60),
        ),
        CommandId::RuntimesSignIn if options.get("host").and_then(Value::as_str) == Some("all") => {
            Some(Duration::from_secs(45))
        }
        CommandId::AccountsSignOut => Some(Duration::from_secs(120)),
        CommandId::RuntimesUpdate => Some(Duration::from_secs(300)),
        _ => None,
    })
}
