pub(crate) mod audit;
pub mod brief;
pub mod conversation;
pub mod lane;
mod launch;
pub mod lineage;
pub(crate) mod move_conversation;
pub mod move_hooks;
pub mod plain;
pub mod session_ops;
pub mod step_exec;
pub mod steps;
pub(crate) mod store;
pub mod view;
pub mod worktree;

use crate::{
    operations::{Authorization, RequestKey},
    storage::{self, LaunchRoot},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub use launch::{Launcher, Prepared};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Inputs {
    pub ctx_limit: Option<u64>,
    pub ctx_window: Option<u64>,
    pub ctx_limit_source: Option<String>,
    pub window_source: Option<String>,
    pub model_source: Option<String>,
    pub effort_source: Option<String>,
    #[serde(default)]
    pub tier_option: bool,
    pub runtime_capabilities: BTreeSet<String>,
}

impl Inputs {
    pub fn context_limit(&self, observed: Option<u64>) -> Option<u64> {
        let percent = self
            .ctx_limit_source
            .as_deref()
            .and_then(|source| source.strip_prefix("derived:")?.strip_suffix('%'))
            .and_then(|percent| percent.parse::<f64>().ok());
        match (percent, observed) {
            (Some(percent), Some(window)) => Some((window as f64 * percent / 100.0).floor() as u64),
            _ => self.ctx_limit,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Spec {
    #[serde(default)]
    pub worktree: Option<worktree::Intent>,
    #[serde(default)]
    pub socket: String,
    #[serde(default)]
    pub inputs: Inputs,
    pub role: String,
    pub runtime: String,
    pub cwd: String,
    pub tier: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permissions: String,
    #[serde(default)]
    pub permission_override: Option<String>,
    pub framework: String,
    pub parent: Option<String>,
    pub tags: BTreeMap<String, String>,
    pub capabilities: BTreeSet<String>,
    pub oneshot: bool,
    pub launch: crate::runtimes::LaunchSpec,
    #[serde(default)]
    pub runner: Option<Runner>,
}

impl Spec {
    pub fn framework_runner(&self) -> bool {
        self.runner.is_some() && !plain::is_plain(self)
    }

    pub fn resolve_provider(
        &self,
        config: &Value,
        host: &str,
        runtime: &str,
        explicit: Option<&str>,
    ) -> Option<String> {
        let saved = self.launch.provider_id();
        if self.inputs.tier_option && runtime == self.runtime && explicit.is_none() {
            return saved.map(String::from);
        }
        crate::runtimes::providers::resolve_id(
            config,
            host,
            runtime,
            &self.role,
            self.tier.as_deref(),
            explicit,
            saved,
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Runner {
    pub argv: Vec<String>,
    pub directory: String,
    pub specification: Value,
    pub login_shell: Option<String>,
    pub failure: Option<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Unit {
    pub id: String,
    pub name: String,
    pub host: String,
    pub spec: Spec,
    pub launch_id: String,
    pub session_id: Option<String>,
    #[serde(default)]
    pub conversation_revision: u64,
    pub pane: Option<String>,
    pub phase: String,
    pub diagnostic: Option<String>,
    pub revision: u64,
    pub started: u64,
    pub closed: Option<u64>,
    pub operation_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Launch {
    pub id: String,
    #[serde(default)]
    pub applied_spec: Option<Spec>,
    pub operation_id: String,
    pub unit_id: String,
    pub previous: Option<String>,
    pub phase: String,
    pub client: Option<LaunchRoot>,
    pub root: Option<LaunchRoot>,
}

#[derive(Clone, Debug)]
pub struct LaunchRecord {
    pub unit: Option<Unit>,
    pub launch: Option<Launch>,
    pub other_owner: bool,
}

#[derive(Clone, Debug)]
pub struct Begin {
    pub authorization: Authorization,
    pub generation: String,
    pub key: RequestKey,
    pub command: String,
    pub payload: Value,
    pub name: String,
    pub spec: Option<Box<Spec>>,
    pub launch_id: String,
    pub slots: u64,
    pub settled: Option<String>,
    pub dry_run: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub operation: String,
    pub unit: String,
    pub command: String,
    pub launch: String,
    pub spec: Spec,
    pub phase: String,
    pub with_lanes: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LaneNotes {
    pub asking: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SessionEvidence {
    Adopted {
        path: String,
        pane_pid: u32,
        runtime_pid: u32,
    },
    StartingTranscript {
        path: String,
        device: u64,
        inode: u64,
    },
    ClearingHook,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootQuery {
    Pids(Vec<u32>),
    Launch(String),
}

#[derive(Clone, Debug, Serialize)]
pub enum Selection {
    Ids(Vec<String>),
    ClosedLane(String),
    PreviousPanes(String),
    Worktree(String),
    Aliases,
    Branches {
        since: u64,
        known: Vec<String>,
        limit: u32,
    },
    Fetches(u64),
}

#[derive(Clone, Debug, Default)]
pub struct FolderCursor {
    launch: bool,
    after: Option<String>,
}

#[derive(Clone, Debug)]
pub enum LocationQuery {
    SavedFolders(FolderCursor),
    Projects,
    MoveFolders(String),
    Workspace {
        paths: Vec<String>,
        own: Option<String>,
    },
    CheckpointHomes {
        adapters: Vec<crate::runtimes::ReadAdapter>,
        home: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub enum Request {
    Select(Selection),
    Locations(LocationQuery),
    ClosedLanes(String),
    Conversation {
        unit: String,
        launch: String,
    },
    Capacity,
    Session(Box<session_ops::Request>),
    Runner(Box<steps::Request>),
    Replay {
        authorization: Authorization,
        generation: String,
        key: RequestKey,
        command: String,
        payload: Value,
    },
    NotAttempted {
        unit: String,
        launch: String,
        revision: u64,
        client: Option<LaunchRoot>,
    },
    ExpireAccepted,
    RetireJobs,
    Cascade {
        operation: String,
        reap: Option<BTreeMap<String, LaneNotes>>,
    },
    BindSession {
        unit: String,
        launch: String,
        revision: u64,
        expected: Option<String>,
        session: String,
        runtime: String,
        pane: String,
        root: LaunchRoot,
        evidence: SessionEvidence,
    },
    AppliedSpec {
        unit: String,
        launch: String,
        revision: u64,
        spec: Box<Spec>,
    },
    JobPhase {
        operation: String,
        from: String,
        phase: String,
    },
    JobResult {
        operation: String,
    },
    JobHistory {
        operation: String,
    },
    PendingJobs,
    Launch {
        unit: String,
        launch: String,
    },
    Requested {
        request: String,
    },
    Recents,
    ReadStopEvidence {
        launch: String,
    },
    StopEvidence {
        launch: String,
        evidence: Value,
    },
    VerificationRoots(RootQuery),
    History(Option<String>),
    Begin(Box<Begin>),
    Read,
    View,
    Released {
        launch: String,
    },
    Replace {
        unit: String,
        operation: String,
        launch: String,
        permissions: String,
    },
    Client {
        launch: String,
        root: LaunchRoot,
    },
    Receipt {
        launch: String,
        pane: String,
        root: LaunchRoot,
    },
    Recover {
        unit: String,
        launch: String,
        operation: String,
        revision: u64,
        pane: String,
        root: LaunchRoot,
    },
    RetirePane {
        unit: String,
        launch: String,
        pane: String,
    },
    Transition {
        unit: String,
        operation: String,
        phase: String,
        diagnostic: Option<String>,
    },
    Complete {
        unit: String,
        operation: String,
        command: String,
        result: Value,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub units: Vec<Unit>,
    pub launches: Vec<Launch>,
    pub jobs: Vec<Job>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct History {
    pub unit_id: String,
    pub launch_id: String,
    pub record: Value,
}

#[derive(Clone, Debug)]
pub enum Reply {
    Selected(Vec<Unit>),
    SavedFolders {
        paths: Vec<String>,
        next: Option<FolderCursor>,
    },
    Projects(Vec<(String, u64)>),
    MoveFolders(Vec<std::path::PathBuf>),
    Workspace {
        occupied: bool,
        open: Vec<String>,
    },
    CheckpointHomes(Vec<std::path::PathBuf>),
    ClosedLanes(Vec<String>),
    Conversation(conversation::State),
    Capacity {
        used: u64,
        reserved: u64,
    },
    Session(session_ops::Reply),
    Runner(Option<Box<steps::Step>>),
    Missing,
    JobCancelled,
    JobHistory(Value),
    PendingJobs(u64),
    Launch(Box<LaunchRecord>),
    StopEvidence(Value),
    Cascade {
        blocked: bool,
        pending: Vec<String>,
        lanes: Vec<String>,
        left: Vec<String>,
        reaped: BTreeMap<String, Option<LaneNotes>>,
        kept: Vec<(String, String)>,
    },
    VerificationRoots(Vec<crate::identity::ManagedRoot>),
    Snapshot(std::sync::Arc<Snapshot>),
    History(Vec<History>),
    View(view::Snapshot),
    Accepted {
        unit: Box<Unit>,
        launch: Box<Launch>,
        replay: bool,
    },
    Complete {
        operation_id: String,
        result: Value,
    },
    Validated,
    Updated,
    Recents(Vec<crate::projects::Recent>),
}

pub fn resolve_target<'a>(units: &'a [Unit], target: &str) -> Option<&'a Unit> {
    units.iter().find(|unit| unit.id == target).or_else(|| {
        units
            .iter()
            .find(|unit| unit.name == target && unit.closed.is_none())
    })
}

pub fn change_is_guarded(args: &serde_json::Map<String, Value>) -> bool {
    [
        "launch_id",
        "conversation_revision",
        "expected_phase",
        "expected_session",
    ]
    .iter()
    .any(|key| args.contains_key(*key))
}

impl Unit {
    pub fn reads_messages(&self) -> bool {
        self.spec.runner.is_none()
    }

    pub fn accepts_change(&self, args: &serde_json::Map<String, Value>) -> bool {
        if let Some(target) = args.get("target").and_then(Value::as_str) {
            let target = target
                .strip_prefix(&format!("{}:", self.host))
                .unwrap_or(target);
            if target != self.id && target != self.name {
                return false;
            }
        }
        let launch = args.get("launch_id");
        let revision = args.get("conversation_revision");
        !change_is_guarded(args)
            || (args
                .get("expected_phase")
                .map_or(self.phase == "live", |phase| {
                    phase == &self.phase && matches!(self.phase.as_str(), "live" | "stopped")
                })
                && args
                    .get("expected_session")
                    .is_none_or(|value| self.session_id.as_ref().is_some_and(|id| value == id))
                && launch.is_none_or(|id| id == &self.launch_id)
                && revision.is_none_or(|value| {
                    value.as_str().and_then(|s| s.parse().ok()) == Some(self.conversation_revision)
                }))
    }
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        && ![
            "all", "auto", "local", "check", "ls", "show", "wait", "resume", "cancel", "rollback",
            "run", "stop", "reap",
        ]
        .contains(&name)
}

pub fn public_unit(unit: &Unit) -> Value {
    let stopped = matches!(unit.phase.as_str(), "stopped" | "closed");
    let mut value = serde_json::json!({"id":format!("{}:{}",unit.host,unit.name),"name":unit.name,"host":unit.host,"role":unit.spec.role,"runtime":unit.spec.runtime,"model":unit.spec.model,"effort":unit.spec.effort,"ctx_limit":null,"permissions":{"mode":unit.spec.permissions,"read_only":false,"source":"host","matches_host":true,"exceeds_host":false,"pending":null,"degraded":null},"tier":unit.spec.tier,"activity":if stopped {"stopped"} else if unit.phase == "live" {"starting"} else {"unknown"},"reason":unit.diagnostic.as_deref().unwrap_or(""),"session_id":unit.session_id,"origin":"launched","caps":{"refresh":unit.spec.capabilities.contains("refresh"),"inbox":unit.spec.capabilities.contains("inbox"),"restart":unit.spec.capabilities.contains("restart"),"oneshot":unit.spec.oneshot},"tags":unit.spec.tags,"parent":unit.spec.parent,"dir":unit.spec.cwd,"started":unit.started,"auto":true,"pending":null});
    value["owns_worktree"] = Value::Bool(worktree::owned_path(&unit.spec).is_some());
    if let Some(provider) = unit.spec.launch.provider_id() {
        value["provider"] = serde_json::json!(provider);
    }
    value["unit_id"] = Value::String(unit.id.clone());
    value["owner"] = serde_json::json!(unit.spec.parent.as_deref().unwrap_or("operator"));
    value["phase"] = Value::String(unit.phase.clone());
    value["conversation_revision"] = serde_json::json!(unit.conversation_revision);
    if crate::runtimes::roster::no_runtime(&unit.spec.runtime) {
        value["runtime"] = Value::Null;
    } else if !plain::is_plain(&unit.spec) {
        value["account"] = Value::String(crate::runtimes::accounts::of(
            &unit.spec.runtime,
            &unit.spec.launch.env,
        ));
    }
    let extra = serde_json::json!({"framework":{"chips":[],"data":{}},"server":"airship","socket":unit.spec.socket,"target":format!("{}:0",unit.name),"pane_id":unit.pane,"process_kind":if plain::is_plain(&unit.spec){"command"}else if unit.spec.runner.is_some(){"runner"}else{"session"},"may_ask":unit.spec.capabilities.contains("ask")&&!unit.spec.oneshot,"blocked":null,"since":null,"last_message":"","ctx_tokens":null,"ctx_window":null,"window_source":null,"ctx_limit_source":null,"model_source":null,"model_warning":null,"result":null,"caps_reason":null,"refresh":{"phase":"","cooldown_until":null},"move":null,"pane":unit.pane,"launch_id":unit.launch_id});
    if let (Value::Object(base), Value::Object(extra)) = (&mut value, extra) {
        base.extend(extra);
    }
    if let Value::Object(inputs) = serde_json::to_value(&unit.spec.inputs).unwrap_or(Value::Null) {
        for (key, input) in inputs {
            value[key] = input;
        }
    }
    if let Some(result) = unit
        .spec
        .runner
        .as_ref()
        .and_then(|runner| runner.failure.as_ref())
    {
        value["result"] = result.clone();
        value["activity"] = serde_json::json!("failed");
        value["reason"] = result["summary"].clone();
    }
    value
}

pub async fn request(writer: &storage::Writer, request: Request) -> storage::Result<Reply> {
    match writer.submit(storage::DbRequest::Units(request)).await? {
        storage::DbReply::Units(reply) => Ok(reply),
        _ => Err(storage::Error::Closed),
    }
}

impl Request {
    #[deny(clippy::wildcard_enum_match_arm)]
    pub(crate) fn changes_completions(&self) -> bool {
        match self {
            Self::Session(request) => request.changes_completions(),
            Self::Runner(request) => request.changes_completions(),
            Self::RetireJobs
            | Self::Capacity
            | Self::Conversation { .. }
            | Self::Read
            | Self::ClosedLanes(_)
            | Self::Locations(_)
            | Self::Select(_)
            | Self::History(_)
            | Self::View
            | Self::ReadStopEvidence { .. }
            | Self::VerificationRoots(_)
            | Self::Replay { .. }
            | Self::Requested { .. }
            | Self::Recents
            | Self::PendingJobs
            | Self::Launch { .. }
            | Self::JobHistory { .. }
            | Self::JobResult { .. } => false,
            Self::NotAttempted { .. }
            | Self::ExpireAccepted
            | Self::Cascade { .. }
            | Self::BindSession { .. }
            | Self::AppliedSpec { .. }
            | Self::JobPhase { .. }
            | Self::StopEvidence { .. }
            | Self::Begin(_)
            | Self::Released { .. }
            | Self::Replace { .. }
            | Self::Client { .. }
            | Self::Receipt { .. }
            | Self::Recover { .. }
            | Self::RetirePane { .. }
            | Self::Transition { .. }
            | Self::Complete { .. } => true,
        }
    }

    pub(crate) fn changes_state(&self) -> bool {
        match self {
            Self::Session(request) => request.changes_state(),
            Self::Runner(request) => request.changes_state(),
            Self::Capacity
            | Self::Conversation { .. }
            | Self::Read
            | Self::ClosedLanes(_)
            | Self::Locations(_)
            | Self::Select(_)
            | Self::History(_)
            | Self::View
            | Self::ReadStopEvidence { .. }
            | Self::VerificationRoots(_)
            | Self::Replay { .. }
            | Self::Requested { .. }
            | Self::Recents
            | Self::PendingJobs
            | Self::Launch { .. }
            | Self::JobHistory { .. }
            | Self::JobResult { .. } => false,
            Self::Begin(begin) => !begin.dry_run,
            _ => true,
        }
    }
    pub(crate) fn bytes(&self) -> storage::Result<usize> {
        Ok(match self {
            Self::Conversation { unit, launch } | Self::Launch { unit, launch } => {
                unit.len() + launch.len()
            }
            Self::Session(request) => request.bytes()?,
            Self::Runner(request) => request.bytes()?,
            Self::Begin(request) => {
                serde_json::to_vec(&request.payload)?.len()
                    + serde_json::to_vec(&request.spec)?.len()
                    + 4096
            }
            Self::Capacity
            | Self::Read
            | Self::View
            | Self::Recents
            | Self::PendingJobs
            | Self::ExpireAccepted
            | Self::RetireJobs => 0,
            Self::VerificationRoots(RootQuery::Pids(pids)) => pids.len() * 4,
            Self::VerificationRoots(RootQuery::Launch(id)) => id.len(),
            Self::Requested { request } => request.len(),
            Self::ClosedLanes(owner) => owner.len(),
            Self::Locations(query) => match query {
                LocationQuery::Projects => 0,
                LocationQuery::SavedFolders(cursor) => cursor.after.as_ref().map_or(0, String::len),
                LocationQuery::MoveFolders(id) => id.len(),
                LocationQuery::Workspace { paths, own } => {
                    paths.iter().map(String::len).sum::<usize>()
                        + own.as_ref().map_or(0, String::len)
                }
                LocationQuery::CheckpointHomes { adapters, home } => {
                    adapters.len() + home.as_ref().map_or(0, String::len)
                }
            },
            Self::Select(selection) => serde_json::to_vec(selection)?.len(),
            Self::History(key) => key.as_ref().map_or(0, String::len),
            Self::Cascade { operation, reap } => operation.len() + serde_json::to_vec(reap)?.len(),
            Self::ReadStopEvidence { launch } => launch.len(),
            Self::StopEvidence { launch, evidence } => {
                launch.len() + serde_json::to_vec(evidence)?.len()
            }
            Self::Replay { payload, .. } => serde_json::to_vec(payload)?.len() + 4096,
            Self::JobResult { operation } | Self::JobHistory { operation } => operation.len(),
            Self::NotAttempted {
                unit,
                launch,
                client,
                ..
            } => unit.len() + launch.len() + serde_json::to_vec(client)?.len(),
            Self::BindSession {
                unit,
                launch,
                session,
                runtime,
                pane,
                root,
                evidence,
                ..
            } => {
                unit.len()
                    + launch.len()
                    + session.len()
                    + runtime.len()
                    + pane.len()
                    + serde_json::to_vec(root)?.len()
                    + serde_json::to_vec(evidence)?.len()
                    + 256
            }
            Self::AppliedSpec {
                unit, launch, spec, ..
            } => unit.len() + launch.len() + serde_json::to_vec(spec)?.len(),
            Self::JobPhase {
                operation,
                from,
                phase,
            } => operation.len() + from.len() + phase.len(),
            Self::Released { launch } => launch.len(),
            Self::Replace {
                unit,
                operation,
                launch,
                permissions,
            } => unit.len() + operation.len() + launch.len() + permissions.len(),
            Self::Client { launch, root } | Self::Receipt { launch, root, .. } => {
                launch.len() + serde_json::to_vec(root)?.len() + 256
            }
            Self::Recover {
                unit,
                launch,
                operation,
                pane,
                root,
                ..
            } => {
                unit.len()
                    + launch.len()
                    + operation.len()
                    + pane.len()
                    + serde_json::to_vec(root)?.len()
                    + 256
            }
            Self::RetirePane { unit, launch, pane } => unit.len() + launch.len() + pane.len(),
            Self::Transition {
                unit,
                operation,
                phase,
                diagnostic,
            } => {
                unit.len()
                    + operation.len()
                    + phase.len()
                    + diagnostic.as_ref().map_or(0, String::len)
            }
            Self::Complete {
                unit,
                operation,
                command,
                result,
            } => unit.len() + operation.len() + command.len() + serde_json::to_vec(result)?.len(),
        })
    }
}

pub fn new_launch_id() -> storage::Result<String> {
    crate::operations::random_hex(16)
}

pub fn answer_forgery(text: &str) -> bool {
    text.match_indices('[').any(|(index, _)| {
        let tail = text[index + 1..].trim_start();
        tail.get(..6)
            .is_some_and(|word| word.eq_ignore_ascii_case("answer"))
            && tail[6..]
                .chars()
                .next()
                .is_none_or(|next| !next.is_alphanumeric() && next != '_')
    })
}

pub fn start_result(unit: &Unit) -> Value {
    serde_json::json!({"unit":public_unit(unit),"attach":format!("airship attach {}:{}",unit.host,unit.name),"permissions":{"mode":unit.spec.permissions,"label":unit.spec.permissions,"explanation":"Unit permissions follow the host policy.","undo":format!("airship stop {}:{}",unit.host,unit.name)},"resolved":{"model":unit.spec.model,"effort":unit.spec.effort,"ctx_limit":unit.spec.inputs.ctx_limit,"sources":{"model":unit.spec.inputs.model_source,"effort":unit.spec.inputs.effort_source,"ctx_limit":unit.spec.inputs.ctx_limit_source}}})
}

pub fn socket_name(paths: &crate::paths::Paths) -> String {
    let digest = crate::operations::hash(paths.home().as_os_str().as_encoded_bytes());
    format!("airship-{}", &digest[..12])
}
