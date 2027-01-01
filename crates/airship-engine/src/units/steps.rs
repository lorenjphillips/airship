use super::*;
use crate::{operations::RunnerStep, runtimes::RunnerLaunch};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use storage::{Error, Result, db, unsigned};

pub const RESULT_LIMIT: usize = 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Step {
    pub revision: u64,
    #[serde(default)]
    pub policy_revision: u64,
    pub unit_id: String,
    pub launch_id: String,
    pub key: String,
    pub session_id: String,
    pub runtime: String,
    pub provider: Option<String>,
    pub phase: String,
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<RunnerLaunch>,
    #[serde(default)]
    pub execution: Option<super::step_exec::Execution>,
}
impl Step {
    pub fn authority(&self) -> RunnerStep {
        RunnerStep {
            unit_id: self.unit_id.clone(),
            launch_id: self.launch_id.clone(),
            key: self.key.clone(),
            session_id: self.session_id.clone(),
            unfinished: self.phase != "finished",
            provider: self.provider.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Preparing,
    Open,
    Between,
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub stage: Stage,
    pub since: u64,
}
impl Progress {
    pub fn reason(&self) -> &'static str {
        match self.stage {
            Stage::Preparing => "Preparing its first step.",
            Stage::Open => "",
            Stage::Between => "Waiting for the runner to act on its last step.",
            Stage::Finished => "Waiting for the runner to exit.",
        }
    }
}

pub(crate) fn progress(connection: &Connection, unit: &Unit) -> Result<Option<Progress>> {
    if !unit.spec.framework_runner() {
        return Ok(None);
    }
    let mut statement = connection.prepare("SELECT s.key,s.unfinished,s.created_at,(SELECT max(created_at) FROM runner_steps WHERE unit=s.unit AND key=s.key AND json_extract(payload,'$.phase')='intent') FROM runner_steps s WHERE s.unit=?1 AND s.launch=?2 AND s.revision=(SELECT max(revision) FROM runner_steps WHERE unit=s.unit AND key=s.key)")?;
    let mut rows = statement.query(params![unit.id, unit.launch_id])?;
    let mut progress = Progress {
        stage: Stage::Preparing,
        since: unit.started,
    };
    while let Some(row) = rows.next()? {
        let saved = unsigned(row, 2)?;
        if row.get::<_, bool>(1)? {
            let begun: Option<i64> = row.get(3)?;
            let since = begun.and_then(|at| u64::try_from(at).ok()).unwrap_or(saved);
            return Ok(Some(Progress {
                stage: Stage::Open,
                since,
            }));
        }
        if row.get::<_, String>(0)? == "_finish" {
            progress.stage = Stage::Finished;
        } else if progress.stage == Stage::Preparing {
            progress.stage = Stage::Between;
        }
        progress.since = progress.since.max(saved);
    }
    Ok(Some(progress))
}

#[derive(Clone, Debug)]
pub enum Request {
    MoveHold {
        unit: String,
        launch: String,
        move_id: String,
    },
    MoveRelease {
        unit: String,
        move_id: String,
    },
    MoveReceipt {
        unit: String,
        launch: String,
        move_id: String,
    },

    Read {
        unit: String,
        key: String,
    },
    Current {
        unit: String,
    },
    Finish {
        authorization: Option<Authorization>,
        unit: String,
        launch: String,
        receipt: Value,
    },
    Execution {
        unit: String,
        launch: String,
        key: String,
        revision: u64,
        evidence_only: bool,
        runner: Option<RunnerLaunch>,
        execution: Box<super::step_exec::Execution>,
    },
    Bind {
        authorization: Authorization,
        unit: String,
        launch: String,
        key: String,
        revision: u64,
        session: String,
    },
    Begin {
        authorization: Authorization,
        step: Box<Step>,
        again: bool,
    },
    Transition {
        authorization: Authorization,
        unit: String,
        launch: String,
        key: String,
        revision: u64,
        phase: String,
        result: Option<Value>,
    },
}
impl Request {
    pub(super) fn changes_state(&self) -> bool {
        !matches!(self, Self::Read { .. } | Self::Current { .. })
    }
    #[deny(clippy::wildcard_enum_match_arm)]
    pub(super) fn changes_completions(&self) -> bool {
        match self {
            Self::Read { .. } | Self::Current { .. } => false,
            Self::MoveHold { .. }
            | Self::MoveRelease { .. }
            | Self::MoveReceipt { .. }
            | Self::Finish { .. }
            | Self::Execution { .. }
            | Self::Bind { .. }
            | Self::Begin { .. }
            | Self::Transition { .. } => true,
        }
    }
    pub(super) fn bytes(&self) -> Result<usize> {
        Ok(match self {
            Self::MoveHold {
                unit,
                launch,
                move_id,
            }
            | Self::MoveReceipt {
                unit,
                launch,
                move_id,
            } => unit.len() + launch.len() + move_id.len() + 4096,
            Self::MoveRelease { unit, move_id } => unit.len() + move_id.len() + 4096,
            Self::Read { unit, key } => unit.len() + key.len(),
            Self::Current { unit } => unit.len(),
            Self::Finish { receipt, .. } => serde_json::to_vec(receipt)?.len() + 4096,
            Self::Execution { execution, .. } => serde_json::to_vec(execution)?.len() + 4096,
            Self::Bind {
                unit,
                launch,
                key,
                session,
                ..
            } => unit.len() + launch.len() + key.len() + session.len() + 4096,
            Self::Begin { step, .. } => serde_json::to_vec(step)?.len() + 4096,
            Self::Transition {
                unit,
                launch,
                key,
                phase,
                result,
                ..
            } => {
                unit.len()
                    + launch.len()
                    + key.len()
                    + phase.len()
                    + serde_json::to_vec(result)?.len()
                    + 4096
            }
        })
    }
}

pub async fn request(writer: &storage::Writer, request: Request) -> Result<Option<Step>> {
    match super::request(writer, super::Request::Runner(Box::new(request))).await? {
        Reply::Runner(step) => Ok(step.map(|step| *step)),
        _ => Err(Error::Closed),
    }
}

pub async fn hold(
    writer: &storage::Writer,
    unit: &str,
    launch: &str,
    move_id: &str,
) -> Result<Option<Step>> {
    request(
        writer,
        Request::MoveHold {
            unit: unit.into(),
            launch: launch.into(),
            move_id: move_id.into(),
        },
    )
    .await
}
pub async fn release(writer: &storage::Writer, unit: &str, move_id: &str) -> Result<Option<Step>> {
    request(
        writer,
        Request::MoveRelease {
            unit: unit.into(),
            move_id: move_id.into(),
        },
    )
    .await
}
pub async fn receipt(
    writer: &storage::Writer,
    unit: &str,
    launch: &str,
    move_id: &str,
) -> Result<Option<Step>> {
    request(
        writer,
        Request::MoveReceipt {
            unit: unit.into(),
            launch: launch.into(),
            move_id: move_id.into(),
        },
    )
    .await
}
pub(super) fn verification_roots(
    connection: &Connection,
) -> Result<Vec<crate::identity::ManagedRoot>> {
    let mut statement = connection.prepare(
        "SELECT s.payload,u.phase='launch_unknown' FROM units u INDEXED BY units_active_name CROSS JOIN runner_steps s ON u.id=s.unit AND u.launch_id=s.launch WHERE u.closed IS NULL AND u.phase IN ('live','launch_unknown','stop_intent','restart_intent') AND s.unfinished=1 AND s.revision=(SELECT max(revision) FROM runner_steps WHERE unit=s.unit AND key=s.key) LIMIT 10001",
    )?;
    let mut roots = Vec::new();
    let mut bytes = 0;
    for (index, row) in statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
        })?
        .enumerate()
    {
        let (payload, revoked) = row?;
        bytes += payload.len();
        if index >= 10000 || bytes > 8 * 1024 * 1024 {
            return Err(Error::StoreBusy);
        }
        let step: Step = serde_json::from_str(&payload)?;
        if let Some(execution) = step.execution
            && !execution.stopped
            && let Some(root) = execution.root
        {
            let mut managed = root.managed()?;
            if revoked {
                managed.launch_id.clear();
            }
            for member in execution.members {
                managed
                    .known_descendants
                    .push(member.root.managed()?.process);
            }
            roots.push(managed);
        }
    }
    Ok(roots)
}

pub(super) fn current(connection: &Connection, unit: &str) -> Result<Option<Step>> {
    let payload: Option<String> = connection.query_row("SELECT payload FROM runner_steps s WHERE unit=?1 AND unfinished=1 AND revision=(SELECT max(revision) FROM runner_steps WHERE unit=s.unit AND key=s.key) LIMIT 1", [unit], |row| row.get(0)).optional()?;
    payload
        .map(|value| serde_json::from_str(&value).map_err(Error::from))
        .transpose()
}
fn require_unheld(connection: &Connection, unit: &str) -> Result<()> {
    let exists:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='runner_step_holds')",[],|row|row.get(0))?;
    if exists
        && connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM runner_step_holds WHERE unit=?1 AND released=0)",
            [unit],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Err(Error::InvalidRequest("unit_moving"));
    }
    Ok(())
}
fn move_request(connection: &mut Connection, request: Request, now: u64) -> Result<Option<Step>> {
    let (unit, move_id) = match &request {
        Request::MoveHold { unit, move_id, .. }
        | Request::MoveRelease { unit, move_id }
        | Request::MoveReceipt { unit, move_id, .. } => (unit, move_id),
        _ => return Err(Error::InvalidRequest("runner_move")),
    };
    if move_id.is_empty() || move_id.len() > 256 {
        return Err(Error::InvalidRequest("runner_move"));
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute_batch("CREATE TABLE IF NOT EXISTS runner_step_holds(unit TEXT NOT NULL REFERENCES units(id),move_id TEXT NOT NULL,launch TEXT NOT NULL,released INTEGER NOT NULL,payload TEXT NOT NULL,receipt TEXT,PRIMARY KEY(unit,move_id));CREATE UNIQUE INDEX IF NOT EXISTS runner_step_active_hold ON runner_step_holds(unit) WHERE released=0;")?;
    let saved:Option<(String,bool,String,Option<String>)>=transaction.query_row("SELECT launch,released,payload,receipt FROM runner_step_holds WHERE unit=?1 AND move_id=?2",params![unit,move_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?;
    let (result, event) = match &request {
        Request::MoveHold { launch, .. } => {
            if let Some((prior, _, payload, _)) = saved {
                if prior != *launch {
                    return Err(Error::RevisionChanged);
                }
                (serde_json::from_str::<Option<Step>>(&payload)?, None)
            } else {
                require_unheld(&transaction, unit)?;
                let valid:bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND closed IS NULL)",params![unit,launch],|row|row.get(0))?;
                if !valid {
                    return Err(Error::RevisionChanged);
                }
                let step = current(&transaction, unit)?;
                if step.as_ref().is_some_and(|step| step.launch_id != *launch) {
                    return Err(Error::RevisionChanged);
                }
                transaction.execute(
                    "INSERT INTO runner_step_holds VALUES(?1,?2,?3,0,?4,NULL)",
                    params![unit, move_id, launch, serde_json::to_string(&step)?],
                )?;
                (step, Some("runner.hold"))
            }
        }
        Request::MoveReceipt { launch, .. } => {
            let (_, released, payload, receipt) = saved.ok_or(Error::NotFound)?;
            let held: Option<Step> = serde_json::from_str(&payload)?;
            if let Some(receipt) = receipt {
                let step = serde_json::from_str::<Option<Step>>(&receipt)?;
                if step.as_ref().is_some_and(|step| step.launch_id != *launch) {
                    return Err(Error::RevisionChanged);
                }
                let valid:bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND closed IS NULL)",params![unit,launch],|row|row.get(0))?;
                if !valid {
                    return Err(Error::RevisionChanged);
                }
                (step, None)
            } else {
                if released {
                    return Err(Error::Refused);
                }
                let step = current(&transaction, unit)?;
                if held.as_ref().is_some_and(|held| held.session_id.is_empty())
                    || match (&held, &step) {
                        (Some(held), Some(step)) => {
                            step.launch_id != *launch
                                || held.key != step.key
                                || held.session_id != step.session_id
                                || held.runtime != step.runtime
                                || held.provider != step.provider
                        }
                        (None, None) => false,
                        _ => true,
                    }
                {
                    return Err(Error::RevisionChanged);
                }
                let valid:bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND closed IS NULL)",params![unit,launch],|row|row.get(0))?;
                if !valid {
                    return Err(Error::RevisionChanged);
                }
                transaction.execute(
                    "UPDATE runner_step_holds SET receipt=?1 WHERE unit=?2 AND move_id=?3",
                    params![serde_json::to_string(&step)?, unit, move_id],
                )?;
                (step, Some("runner.receipt"))
            }
        }
        Request::MoveRelease { .. } => {
            let (_, released, payload, receipt) = saved.ok_or(Error::NotFound)?;
            transaction.execute(
                "UPDATE runner_step_holds SET released=1 WHERE unit=?1 AND move_id=?2",
                params![unit, move_id],
            )?;
            (
                serde_json::from_str::<Option<Step>>(receipt.as_deref().unwrap_or(&payload))?,
                (!released).then_some("runner.release"),
            )
        }
        _ => return Err(Error::InvalidRequest("runner_move")),
    };
    if let Some(event) = event {
        transaction.execute("UPDATE units SET revision=revision+1 WHERE id=?1", [unit])?;
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) SELECT ?1,?2,id,revision,'public',?3,?4 FROM units WHERE id=?5",params![crate::operations::random_hex(16)?,event,serde_json::json!({"move":move_id}).to_string(),db(now)?,unit])?;
        transaction.execute(
            "UPDATE meta SET clock_floor=?1 WHERE singleton=1",
            [db(now)?],
        )?;
    }
    transaction.commit()?;
    Ok(result)
}

fn read(connection: &Connection, unit: &str, key: &str) -> Result<Option<Step>> {
    connection.query_row(
        "SELECT payload FROM runner_steps WHERE unit=?1 AND key=?2 ORDER BY revision DESC LIMIT 1",
        params![unit, key], |row| row.get::<_,String>(0),
    ).optional()?.map(|payload| serde_json::from_str(&payload).map_err(Error::from)).transpose()
}
fn authorize(
    connection: &Connection,
    authorization: &Authorization,
    unit: &str,
    launch: &str,
) -> Result<()> {
    super::move_hooks::require_runner_available(connection, unit)?;
    let policy: u64 = connection.query_row(
        "SELECT policy_revision FROM meta WHERE singleton=1",
        [],
        |row| unsigned(row, 0),
    )?;
    if authorization.policy_revision() != policy
        || authorization.principal_key != format!("unit:{unit}:{launch}")
    {
        return Err(Error::Refused);
    }
    let specification: Option<String> = connection.query_row(
        "SELECT spec FROM units WHERE id=?1 AND launch_id=?2 AND closed IS NULL AND phase='live'",
        params![unit,launch], |row| row.get(0),
    ).optional()?;
    let spec: Spec = serde_json::from_str(&specification.ok_or(Error::Refused)?)?;
    if spec.runner.is_none() {
        return Err(Error::Refused);
    }
    Ok(())
}
fn exited_runner(connection: &Connection, unit: &str, launch: &str) -> Result<u64> {
    super::move_hooks::require_runner_available(connection, unit)?;
    let exited: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND closed IS NULL AND phase='stopped')",
        params![unit, launch],
        |row| row.get(0),
    )?;
    if !exited {
        return Err(Error::Refused);
    }
    connection
        .query_row(
            "SELECT policy_revision FROM meta WHERE singleton=1",
            [],
            |row| unsigned(row, 0),
        )
        .map_err(Error::from)
}
fn append(transaction: &Transaction<'_>, step: &Step, now: u64) -> Result<()> {
    let count: u64 = transaction.query_row("SELECT count(*) FROM runner_steps", [], |row| {
        unsigned(row, 0)
    })?;
    if count >= 180000 {
        return Err(Error::StoreBusy);
    }
    transaction.execute("INSERT INTO runner_steps(unit,key,revision,launch,unfinished,payload,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7)",params![step.unit_id,step.key,db(step.revision)?,step.launch_id,step.phase!="finished",serde_json::to_string(step)?,db(now)?])?;
    transaction.execute(
        "UPDATE units SET revision=revision+1 WHERE id=?1",
        [&step.unit_id],
    )?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) SELECT ?1,'runner.step',id,revision,'public',?2,?3 FROM units WHERE id=?4",params![crate::operations::random_hex(16)?,serde_json::json!({"key":step.key,"phase":step.phase,"launch":step.launch_id}).to_string(),db(now)?,step.unit_id])?;
    Ok(())
}

pub(super) fn rebind(
    transaction: &Transaction<'_>,
    unit: &str,
    previous: &str,
    launch: &str,
    now: u64,
) -> Result<()> {
    let mut statement = transaction.prepare("SELECT payload FROM runner_steps AS steps WHERE unit=?1 AND launch=?2 AND unfinished=1 AND revision=(SELECT max(revision) FROM runner_steps WHERE unit=steps.unit AND key=steps.key) LIMIT 10001")?;
    let rows = statement
        .query_map(params![unit, previous], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if rows.len() > 10000 {
        return Err(Error::StoreBusy);
    }
    drop(statement);
    for payload in rows {
        let mut step: Step = serde_json::from_str(&payload)?;
        step.revision = step.revision.checked_add(1).ok_or(Error::StoreBusy)?;
        step.launch_id = launch.into();
        append(transaction, &step, now)?;
    }
    Ok(())
}

pub(super) fn apply(
    connection: &mut Connection,
    request: Request,
    now: u64,
) -> Result<Option<Step>> {
    if matches!(
        &request,
        Request::MoveHold { .. } | Request::MoveRelease { .. } | Request::MoveReceipt { .. }
    ) {
        return move_request(connection, request, now);
    }
    if let Request::Read { unit, key } = &request {
        return read(connection, unit, key);
    }
    if let Request::Current { unit } = &request {
        return current(connection, unit);
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let result = match request {
        Request::Finish {
            authorization,
            unit,
            launch,
            receipt,
        } => {
            let policy_revision = if let Some(authorization) = &authorization {
                authorize(&transaction, authorization, &unit, &launch)?;
                authorization.policy_revision()
            } else {
                exited_runner(&transaction, &unit, &launch)?
            };
            require_unheld(&transaction, &unit)?;
            let prior = read(&transaction, &unit, "_finish")?;
            if let Some(saved) = &prior {
                if saved.execution.is_some() || saved.runtime != "runner" {
                    return Err(Error::Refused);
                }
                if saved.launch_id == launch && saved.phase == "finished" {
                    return Ok(prior);
                }
            }
            if serde_json::to_vec(&receipt)?.len() > 1024 * 1024 {
                return Err(Error::InvalidRequest("runner_result"));
            }
            let step = Step {
                revision: prior
                    .map_or(0, |s| s.revision)
                    .checked_add(1)
                    .ok_or(Error::StoreBusy)?,
                policy_revision,
                unit_id: unit,
                launch_id: launch,
                key: "_finish".into(),
                session_id: String::new(),
                runtime: "runner".into(),
                provider: None,
                phase: "finished".into(),
                result: Some(receipt),
                runner: None,
                execution: None,
            };
            append(&transaction, &step, now)?;
            step
        }
        Request::Begin {
            authorization,
            step,
            again,
        } => {
            let mut step = *step;
            authorize(&transaction, &authorization, &step.unit_id, &step.launch_id)?;
            require_unheld(&transaction, &step.unit_id)?;
            if step.key.is_empty()
                || step.key.len() > 256
                || step.session_id.len() > 256
                || step.runtime.is_empty()
                || step.runtime.len() > 64
                || step
                    .provider
                    .as_ref()
                    .is_some_and(|value| value.len() > 256)
                || step.phase != "intent"
                || step.runner.is_some()
                || step.execution.is_some()
                || step.result.is_some()
                || step.revision != 0
            {
                return Err(Error::InvalidRequest("runner_step"));
            }
            if let Some(saved) = read(&transaction, &step.unit_id, &step.key)? {
                if saved.phase != "finished"
                    && (saved.launch_id != step.launch_id
                        || saved.runtime != step.runtime
                        || saved.provider != step.provider)
                {
                    return Err(Error::Refused);
                }
                if saved.phase != "finished" || !again {
                    transaction.commit()?;
                    return Ok(Some(saved));
                }
                if !RunnerLaunch::can_retry(&saved) {
                    return Err(Error::Refused);
                }
                step.revision = saved.revision.checked_add(1).ok_or(Error::StoreBusy)?;
            } else {
                step.revision = 1;
            }
            let pending: u64 = transaction.query_row(
                "SELECT count(*) FROM runner_steps AS steps WHERE unit=?1 AND key<>?2 AND unfinished=1 AND revision=(SELECT max(revision) FROM runner_steps WHERE unit=steps.unit AND key=steps.key)",
                params![step.unit_id,step.key], |row|unsigned(row,0),
            )?;
            if pending != 0 {
                return Err(Error::RevisionChanged);
            }
            step.policy_revision = authorization.policy_revision();
            append(&transaction, &step, now)?;
            step
        }
        Request::Transition {
            authorization,
            unit,
            launch,
            key,
            revision,
            phase,
            result,
        } => {
            authorize(&transaction, &authorization, &unit, &launch)?;
            let mut saved = read(&transaction, &unit, &key)?.ok_or(Error::NotFound)?;
            if saved.launch_id != launch || saved.phase == "finished" {
                return Err(Error::Refused);
            }
            if saved.revision != revision {
                return Err(Error::RevisionChanged);
            }
            if !matches!(
                (saved.phase.as_str(), phase.as_str()),
                ("intent", "running")
                    | ("running", "unfinished")
                    | ("unfinished", "running")
                    | ("running", "finished")
            ) || (phase == "finished") != result.is_some()
                || phase == "finished" && saved.execution.as_ref().is_some_and(|e| !e.stopped)
                || serde_json::to_vec(&result)?.len() > RESULT_LIMIT
            {
                return Err(Error::InvalidRequest("runner_transition"));
            }
            saved.revision = saved.revision.checked_add(1).ok_or(Error::StoreBusy)?;
            if phase == "running" {
                require_unheld(&transaction, &unit)?;
            }
            saved.policy_revision = authorization.policy_revision();
            saved.phase = phase;
            saved.result = result;
            append(&transaction, &saved, now)?;
            saved
        }
        Request::Bind {
            authorization,
            unit,
            launch,
            key,
            revision,
            session,
        } => {
            authorize(&transaction, &authorization, &unit, &launch)?;
            let mut saved = read(&transaction, &unit, &key)?.ok_or(Error::NotFound)?;
            if saved.revision != revision || saved.launch_id != launch {
                return Err(Error::RevisionChanged);
            }
            if saved.phase != "running"
                || !saved.session_id.is_empty()
                || session.is_empty()
                || session.len() > 256
                || session.contains(['/', '\\', '\0'])
                || session == "."
                || session == ".."
            {
                return Err(Error::Refused);
            }
            saved.session_id = session;
            saved.revision = saved.revision.checked_add(1).ok_or(Error::StoreBusy)?;
            append(&transaction, &saved, now)?;
            saved
        }
        Request::Execution {
            unit,
            launch,
            key,
            revision,
            evidence_only,
            runner,
            execution,
        } => {
            let mut saved = read(&transaction, &unit, &key)?.ok_or(Error::NotFound)?;
            if saved.launch_id != launch
                || saved.revision != revision
                || !matches!(saved.phase.as_str(), "intent" | "running" | "unfinished")
            {
                return Err(Error::RevisionChanged);
            }
            let current: bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND closed IS NULL AND (phase='live' OR (?3 AND phase IN ('launch_unknown','stop_intent','restart_intent'))))",params![unit,launch,evidence_only],|row|row.get(0))?;
            if !current
                || !RunnerLaunch::can_stage(&saved, runner.as_ref())
                || evidence_only
                    && saved.execution.as_ref().is_none_or(|prior| {
                        prior.stopped
                            || prior.dispatching != execution.dispatching
                            || prior.client != execution.client
                            || !execution.members.starts_with(&prior.members)
                            || prior.pane.is_some() && prior.pane != execution.pane
                    })
            {
                return Err(Error::Refused);
            }
            if saved.execution.as_ref().is_none_or(|prior| {
                prior.stopped && !execution.stopped || !prior.dispatching && execution.dispatching
            }) {
                require_unheld(&transaction, &unit)?;
                super::move_hooks::require_runner_available(&transaction, &unit)?;
                let policy: u64 = transaction.query_row(
                    "SELECT policy_revision FROM meta WHERE singleton=1",
                    [],
                    |row| unsigned(row, 0),
                )?;
                if policy != saved.policy_revision {
                    return Err(Error::Refused);
                }
            }
            if let Some(prior) = &saved.execution
                && !prior.stopped
                && (prior.id != execution.id
                    || prior.directory != execution.directory
                    || prior.window != execution.window
                    || prior
                        .root
                        .as_ref()
                        .is_some_and(|root| Some(root) != execution.root.as_ref())
                    || prior
                        .client
                        .as_ref()
                        .is_some_and(|client| Some(client) != execution.client.as_ref()))
            {
                return Err(Error::Refused);
            }
            if execution.id.len() != 32
                || !execution.id.bytes().all(|byte| byte.is_ascii_hexdigit())
                || execution.window != format!("step-{}", execution.id)
                || serde_json::to_vec(&execution)?.len() > 1024 * 1024
            {
                return Err(Error::InvalidRequest("step_execution"));
            }
            saved.runner = runner;
            saved.execution = Some(*execution);
            saved.revision = saved.revision.checked_add(1).ok_or(Error::StoreBusy)?;
            append(&transaction, &saved, now)?;
            saved
        }
        Request::MoveHold { .. }
        | Request::MoveRelease { .. }
        | Request::MoveReceipt { .. }
        | Request::Read { .. }
        | Request::Current { .. } => {
            return Err(Error::InvalidRequest("runner_request"));
        }
    };
    transaction.execute(
        "UPDATE meta SET clock_floor=?1 WHERE singleton=1",
        [db(now)?],
    )?;
    transaction.commit()?;
    Ok(Some(result))
}
