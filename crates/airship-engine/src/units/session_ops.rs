use super::*;
use crate::operations::{hash, random_hex};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use storage::{Error, Result, db, unsigned};

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS unit_session_work(operation TEXT PRIMARY KEY REFERENCES operations(id),payload TEXT NOT NULL,phase TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_session_state(unit TEXT PRIMARY KEY REFERENCES units(id),payload TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_session_intents(operation TEXT PRIMARY KEY REFERENCES operations(id),unit TEXT NOT NULL,revision INTEGER NOT NULL,action TEXT NOT NULL);
";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Cycle {
    pub id: String,
    pub launch: String,
    pub session: Option<String>,
    pub phase: String,
    pub started: u64,
    pub operation: Option<String>,
    pub handoff: String,
    #[serde(default)]
    pub handoff_before: Option<(u64, u64, u64, i64, i64)>,
    pub asks: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub adoption: Option<crate::host::tmux::Adoption>,
    #[serde(default)]
    pub alias_launches: BTreeMap<String, String>,
    #[serde(default)]
    pub framework_sent_at: u64,
    pub disabled: bool,
    pub in_place: bool,
    pub origin: Option<String>,
    pub refresh: Option<Cycle>,
    #[serde(default)]
    pub cooldown_until: u64,
    #[serde(default)]
    pub exited_seen: Option<u64>,
    #[serde(default)]
    pub restart_times: Vec<u64>,
    #[serde(default)]
    pub restart_launch: Option<String>,
    #[serde(default)]
    pub restart_giveup: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Rename { name: String, spec: Box<Spec> },
    Auto(bool),
    Refresh(Cycle),
    Work(Value),
    Release,
    Forget(String),
}

#[derive(Clone, Debug)]
pub struct Mutation {
    pub authorization: Authorization,
    pub generation: String,
    pub key: RequestKey,
    pub command: String,
    pub payload: Value,
    pub unit: Option<String>,
    pub revision: u64,
    pub action: Action,
    pub dry_run: bool,
}

#[derive(Clone, Debug)]
pub enum Request {
    WorkFailure {
        operation: String,
        error: Value,
    },
    RetireAlias {
        unit: String,
        alias: String,
        launch: String,
    },
    FrameworkMessage {
        unit: String,
        launch: String,
        min_gap: u64,
    },
    AdoptionComplete {
        operation: String,
        replacement: String,
        result: Value,
    },
    Adopted {
        unit: String,
        launch: String,
        adoption: crate::host::tmux::Adoption,
    },
    Read(String),
    Claim(String),
    ClaimAtPolicy {
        operation: String,
        policy: u64,
    },
    WorkResult {
        operation: String,
        result: Value,
    },
    Refresh {
        unit: String,
        launch: String,
        expected: Option<String>,
        cycle: Option<Cycle>,
        cooldown_until: u64,
    },
    Health {
        unit: String,
        launch: String,
        revision: u64,
        state: Box<State>,
    },
    Mutate(Box<Mutation>),
    Finish {
        operation: String,
        result: Value,
    },
}

#[derive(Clone, Debug)]
pub enum Reply {
    State(Box<State>),
    Work(Value),
    Intent(String),
    Complete { operation: String, result: Value },
    Validated,
}

impl Request {
    pub(super) fn changes_state(&self) -> bool {
        match self {
            Self::Read(_) => false,
            Self::Mutate(mutation) => !mutation.dry_run,
            Self::WorkFailure { .. }
            | Self::RetireAlias { .. }
            | Self::FrameworkMessage { .. }
            | Self::AdoptionComplete { .. }
            | Self::Adopted { .. }
            | Self::Claim(_)
            | Self::ClaimAtPolicy { .. }
            | Self::WorkResult { .. }
            | Self::Refresh { .. }
            | Self::Health { .. }
            | Self::Finish { .. } => true,
        }
    }
    pub(super) fn bytes(&self) -> Result<usize> {
        Ok(match self {
            Self::WorkFailure { operation, error } => {
                operation.len() + serde_json::to_vec(error)?.len()
            }
            Self::RetireAlias {
                unit,
                alias,
                launch,
            } => unit.len() + alias.len() + launch.len(),
            Self::FrameworkMessage { unit, launch, .. } => unit.len() + launch.len() + 128,
            Self::AdoptionComplete { result, .. } => serde_json::to_vec(result)?.len() + 4096,
            Self::Adopted { adoption, .. } => serde_json::to_vec(adoption)?.len() + 4096,
            Self::Read(unit) | Self::Claim(unit) => unit.len(),
            Self::ClaimAtPolicy { operation, .. } => operation.len() + 8,
            Self::WorkResult { operation, result } => {
                operation.len() + serde_json::to_vec(result)?.len()
            }
            Self::Refresh { unit, cycle, .. } => {
                unit.len() + serde_json::to_vec(cycle)?.len() + 4096
            }
            Self::Health { unit, state, .. } => {
                unit.len() + serde_json::to_vec(state)?.len() + 4096
            }
            Self::Mutate(mutation) => {
                serde_json::to_vec(&mutation.payload)?.len()
                    + serde_json::to_vec(&mutation.action)?.len()
                    + 4096
            }
            Self::Finish { operation, result } => {
                operation.len() + serde_json::to_vec(result)?.len()
            }
        })
    }
}

pub async fn request(writer: &storage::Writer, request: Request) -> Result<Reply> {
    match super::request(writer, super::Request::Session(Box::new(request))).await? {
        super::Reply::Session(reply) => Ok(reply),
        _ => Err(Error::Closed),
    }
}

pub(crate) fn state(connection: &Connection, unit: &str) -> Result<State> {
    connection
        .query_row(
            "SELECT payload FROM unit_session_state WHERE unit=?1",
            [unit],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str(&payload).map_err(Error::from))
        .transpose()
        .map(Option::unwrap_or_default)
}

fn changed(transaction: &rusqlite::Transaction<'_>, unit: &str, now: u64) -> Result<()> {
    transaction.execute("UPDATE units SET revision=revision+1 WHERE id=?1", [unit])?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) SELECT ?1,'unit.changed',id,revision,'public','{}',?2 FROM units WHERE id=?3", params![random_hex(16)?, db(now)?, unit])?;
    Ok(())
}

fn apply_action(
    transaction: &rusqlite::Transaction<'_>,
    unit: Option<&str>,
    action: Action,
    now: u64,
) -> Result<()> {
    match action {
        Action::Forget(id) => {
            if transaction.execute("DELETE FROM unit_history WHERE id=?1", [&id])? != 1 {
                return Err(Error::NotFound);
            }
            transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'history.forgotten',?2,1,'public','{}',?3)", params![random_hex(16)?, id, db(now)?])?;
        }
        action => {
            let unit = unit.ok_or(Error::InvalidRequest("unit"))?;
            match action {
                Action::Refresh(cycle) => {
                    let mut saved = state(transaction, unit)?;
                    saved.refresh = Some(cycle);
                    transaction.execute("INSERT INTO unit_session_state VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload",params![unit,serde_json::to_string(&saved)?])?;
                }
                Action::Auto(enabled) => {
                    let mut saved = state(transaction, unit)?;
                    saved.disabled = !enabled;
                    transaction.execute("INSERT INTO unit_session_state VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload", params![unit, serde_json::to_string(&saved)?])?;
                }
                Action::Rename { name, spec } => {
                    let prior: String = transaction.query_row(
                        "SELECT name FROM units WHERE id=?1",
                        [unit],
                        |row| row.get(0),
                    )?;
                    let mut saved = state(transaction, unit)?;
                    if prior != name && !saved.aliases.contains(&prior) {
                        saved.aliases.push(prior.clone());
                        let launch: String = transaction.query_row(
                            "SELECT launch_id FROM units WHERE id=?1",
                            [unit],
                            |row| row.get(0),
                        )?;
                        saved.alias_launches.insert(prior, launch);
                    }
                    if saved.aliases.len() > 100 {
                        return Err(Error::StoreBusy);
                    }
                    transaction.execute("INSERT INTO unit_session_state VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload",params![unit,serde_json::to_string(&saved)?])?;
                    transaction.execute(
                        "UPDATE units SET name=?1,spec=?2 WHERE id=?3",
                        params![name, serde_json::to_string(&spec)?, unit],
                    )?;
                    transaction.execute("UPDATE unit_launch_specs SET spec=?1 WHERE launch=(SELECT launch_id FROM units WHERE id=?2)", params![serde_json::to_string(&spec)?, unit])?;
                    transaction.execute(
                        "UPDATE unit_jobs SET spec=?1 WHERE unit=?2 AND phase='finished'",
                        params![serde_json::to_string(&spec)?, unit],
                    )?;
                }
                Action::Release => {
                    let mut saved = state(transaction, unit)?;
                    saved.adoption = None;
                    saved.in_place = false;
                    transaction.execute(
                        "UPDATE unit_session_state SET payload=?1 WHERE unit=?2",
                        params![serde_json::to_string(&saved)?, unit],
                    )?;
                    transaction.execute(
                        "UPDATE units SET phase='closed',closed=?1 WHERE id=?2",
                        params![db(now)?, unit],
                    )?;
                    transaction
                        .execute("DELETE FROM unit_reservations WHERE unit_id=?1", [unit])?;
                    transaction.execute("UPDATE unit_launches SET root_launch=NULL WHERE id=(SELECT launch_id FROM units WHERE id=?1)", [unit])?;
                    transaction.execute("DELETE FROM launch_roots WHERE launch_id=(SELECT launch_id FROM units WHERE id=?1)", [unit])?;
                }
                Action::Forget(_) | Action::Work(_) => return Err(Error::InvalidRequest("action")),
            }
            changed(transaction, unit, now)?;
        }
    }
    Ok(())
}

pub(super) fn apply(connection: &mut Connection, request: Request, now: u64) -> Result<Reply> {
    let expected_policy = match &request {
        Request::ClaimAtPolicy { policy, .. } => Some(*policy),
        _ => None,
    };
    if let Request::Read(unit) = request {
        return Ok(Reply::State(Box::new(state(connection, &unit)?)));
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let reply = match request {
        Request::WorkFailure { operation, error } => {
            if transaction.execute("UPDATE unit_session_work SET phase='failed' WHERE operation=?1 AND phase='intended'",[&operation])?!=1 {return Err(Error::RevisionChanged);}
            transaction.execute("UPDATE operations SET phase='failed',outcome='unknown',result=json_set(result,'$.error',json(?1)),updated_at=?2,revision=revision+1 WHERE id=?3",params![error.to_string(),db(now)?,operation])?;
            Reply::Validated
        }

        Request::RetireAlias {
            unit,
            alias,
            launch,
        } => {
            let mut saved = state(&transaction, &unit)?;
            if saved.alias_launches.get(&alias) != Some(&launch) {
                return Err(Error::RevisionChanged);
            }
            saved.aliases.retain(|name| name != &alias);
            saved.alias_launches.remove(&alias);
            transaction.execute(
                "UPDATE unit_session_state SET payload=?1 WHERE unit=?2",
                params![serde_json::to_string(&saved)?, unit],
            )?;
            Reply::State(Box::new(saved))
        }
        Request::FrameworkMessage {
            unit,
            launch,
            min_gap,
        } => {
            super::move_hooks::require_available(&transaction, &unit)?;
            let valid:bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND closed IS NULL AND phase='live')",params![unit,launch],|row|row.get(0))?;
            let mut saved = state(&transaction, &unit)?;
            if !valid
                || saved.disabled
                || saved.refresh.is_some()
                || saved.framework_sent_at != 0
                    && now < saved.framework_sent_at.saturating_add(min_gap)
            {
                return Err(Error::RevisionChanged);
            }
            saved.framework_sent_at = now;
            transaction.execute("INSERT INTO unit_session_state VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload",params![unit,serde_json::to_string(&saved)?])?;
            Reply::State(Box::new(saved))
        }

        Request::AdoptionComplete {
            operation,
            replacement,
            result,
        } => {
            let valid:bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM unit_jobs a JOIN unit_jobs r ON r.unit=a.unit JOIN operations o ON o.id=r.operation WHERE a.operation=?1 AND a.command='adopt' AND a.phase='adoption_intent' AND r.operation=?2 AND r.phase='finished' AND o.phase='succeeded')",params![operation,replacement],|row|row.get(0))?;
            if !valid {
                return Err(Error::RevisionChanged);
            }
            transaction.execute(
                "UPDATE unit_jobs SET phase='finished' WHERE operation=?1",
                [&operation],
            )?;
            transaction.execute("UPDATE operations SET phase='succeeded',outcome='confirmed',result=?1,revision=revision+1,updated_at=?2 WHERE id=?3",params![serde_json::json!({"command":"adopt","result":result}).to_string(),db(now)?,operation])?;
            Reply::Complete { operation, result }
        }

        Request::Adopted {
            unit,
            launch,
            adoption,
        } => {
            if transaction.execute("UPDATE unit_jobs SET phase='adoption_intent' WHERE unit=?1 AND launch=?2 AND command='adopt' AND phase='accepted'",params![unit,launch])? != 1 { return Err(Error::RevisionChanged); }
            let mut saved = state(&transaction, &unit)?;
            saved.adoption = Some(adoption);
            saved.in_place = true;
            saved.origin = Some("adopted".into());
            transaction.execute("INSERT INTO unit_session_state VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload",params![unit,serde_json::to_string(&saved)?])?;
            Reply::State(Box::new(saved))
        }

        Request::Claim(operation) | Request::ClaimAtPolicy { operation, .. } => {
            if let Some(policy) = expected_policy {
                let valid: bool = transaction.query_row(
                    "SELECT EXISTS(SELECT 1 FROM operations o JOIN meta m ON m.singleton=1 WHERE o.id=?1 AND o.policy_revision=?2 AND m.policy_revision=?2)",
                    params![operation, db(policy)?],
                    |row| row.get(0),
                )?;
                if !valid {
                    return Err(Error::RevisionChanged);
                }
            }
            if transaction.execute("UPDATE unit_session_work SET phase='intended' WHERE operation=?1 AND phase='accepted'",[&operation])?!=1 {return Err(Error::InvalidRequest("session_outcome_unknown"));}
            let payload: String = transaction.query_row(
                "SELECT payload FROM unit_session_work WHERE operation=?1",
                [operation],
                |row| row.get(0),
            )?;
            Reply::Work(serde_json::from_str(&payload)?)
        }
        Request::WorkResult { operation, result } => {
            if transaction.execute("UPDATE unit_session_work SET phase='finished' WHERE operation=?1 AND phase='intended'",[&operation])?!=1 {return Err(Error::RevisionChanged);}
            let command: String = transaction.query_row(
                "SELECT kind FROM operations WHERE id=?1",
                [&operation],
                |row| row.get(0),
            )?;
            transaction.execute("UPDATE operations SET phase='succeeded',outcome='succeeded',result=?1,updated_at=?2,revision=revision+1 WHERE id=?3",params![serde_json::json!({"command":command,"result":result}).to_string(),db(now)?,operation])?;
            Reply::Complete { operation, result }
        }
        Request::Refresh {
            unit,
            launch,
            expected,
            cycle,
            cooldown_until,
        } => {
            super::move_hooks::require_available(&transaction, &unit)?;
            let valid:bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND closed IS NULL AND phase='live')",params![unit,launch],|row|row.get(0))?;
            if !valid {
                return Err(Error::RevisionChanged);
            }
            let mut saved = state(&transaction, &unit)?;
            if saved
                .refresh
                .as_ref()
                .map(|cycle| format!("{}:{}", cycle.id, cycle.phase))
                != expected
            {
                return Err(Error::RevisionChanged);
            }
            if let Some(next) = &cycle
                && next.phase == "handoff"
                && saved
                    .refresh
                    .as_ref()
                    .is_some_and(|previous| previous.phase == "handoff_intent")
                && next.operation.is_some()
            {
                let target: String = transaction.query_row(
                    "SELECT host||':'||name FROM units WHERE id=?1",
                    [&unit],
                    |row| row.get(0),
                )?;
                transaction.execute("UPDATE operations SET phase='succeeded',outcome='succeeded',result=?1,updated_at=?2 WHERE request_key=?3 AND kind='refresh' AND phase='running'",params![serde_json::json!({"command":"refresh","result":{"unit":target,"mode":"handoff","phase":"handoff"}}).to_string(),db(now)?,next.id])?;
            }
            if cycle.is_none()
                && let Some(previous) = &saved.refresh
            {
                let name: String = transaction.query_row(
                    "SELECT name FROM units WHERE id=?1",
                    [&unit],
                    |row| row.get(0),
                )?;
                let success = previous.phase == "resuming";
                crate::notifications::emit(
                    &transaction,
                    &crate::notifications::Event {
                        kind: if success {
                            "refreshed"
                        } else {
                            "refresh_giveup"
                        }
                        .into(),
                        level: if success { "quiet" } else { "normal" }.into(),
                        unit: Some(name.clone()),
                        title: format!(
                            "{name}: {}",
                            if success {
                                "context refreshed"
                            } else {
                                "refresh stopped"
                            }
                        ),
                        body: String::new(),
                        key: format!("refresh:{name}:{}", previous.id),
                        data: serde_json::json!({"cycle":previous.id}),
                    },
                    now,
                )?;
            }
            saved.refresh = cycle;
            saved.cooldown_until = cooldown_until;
            transaction.execute("INSERT INTO unit_session_state VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload",params![unit,serde_json::to_string(&saved)?])?;
            changed(&transaction, &unit, now)?;
            Reply::State(Box::new(saved))
        }
        Request::Health {
            unit,
            launch,
            revision,
            state: next,
        } => {
            super::move_hooks::require_available(&transaction, &unit)?;
            let valid: bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND revision=?3 AND closed IS NULL)",params![unit,launch,db(revision)?],|row|row.get(0))?;
            if !valid {
                return Err(Error::RevisionChanged);
            }
            let mut saved = state(&transaction, &unit)?;
            let name: String =
                transaction.query_row("SELECT name FROM units WHERE id=?1", [&unit], |row| {
                    row.get(0)
                })?;
            if saved.exited_seen.is_none() && next.exited_seen.is_some() {
                crate::notifications::emit(
                    &transaction,
                    &crate::notifications::Event {
                        kind: "exited".into(),
                        level: "normal".into(),
                        unit: Some(name.clone()),
                        title: format!("{name} exited"),
                        body: String::new(),
                        key: format!("exited:{name}:{launch}"),
                        data: serde_json::json!({"launch":launch}),
                    },
                    now,
                )?;
            }
            if next.restart_giveup && !saved.restart_giveup {
                crate::notifications::emit(
                    &transaction,
                    &crate::notifications::Event {
                        kind: "restart_giveup".into(),
                        level: "urgent".into(),
                        unit: Some(name.clone()),
                        title: format!("{name} restart limit reached"),
                        body: "Restart this unit explicitly to reset the restart limit".into(),
                        key: format!("giveup:{name}"),
                        data: serde_json::json!({}),
                    },
                    now,
                )?;
            }
            if !next.restart_giveup {
                transaction.execute(
                    "DELETE FROM notification_dedupe WHERE key=?1",
                    [format!("giveup:{name}")],
                )?;
            }
            saved.restart_giveup = next.restart_giveup;
            saved.exited_seen = next.exited_seen;
            saved.restart_times = next.restart_times;
            saved.restart_launch = next.restart_launch;
            transaction.execute("INSERT INTO unit_session_state VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload",params![unit,serde_json::to_string(&saved)?])?;
            changed(&transaction, &unit, now)?;
            Reply::State(Box::new(saved))
        }
        Request::Mutate(mutation) => {
            let payload = serde_json::to_vec(&(
                &mutation.command,
                &mutation.payload,
                mutation.key.issued_at,
            ))?;
            let (generation, policy): (String, u64) = transaction.query_row(
                "SELECT generation,policy_revision FROM meta WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, unsigned(row, 1)?)),
            )?;
            if generation != mutation.generation {
                return Err(Error::IdempotencyConflict("generation"));
            }
            if policy != mutation.authorization.policy_revision {
                return Err(Error::RevisionChanged);
            }
            let saved: Option<(String,String,String,String,Option<String>)> = transaction.query_row("SELECT id,principal_key,payload_hash,phase,result FROM operations WHERE generation=?1 AND request_key=?2", params![generation,mutation.key.random], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?))).optional()?;
            if let Some((operation, principal, digest, phase, result)) = saved {
                if principal != mutation.authorization.principal_key || digest != hash(&payload) {
                    return Err(Error::IdempotencyConflict("payload_or_principal"));
                }
                if phase != "succeeded" {
                    return Err(Error::InvalidRequest("session_outcome_unknown"));
                }
                let result: Value = serde_json::from_str(&result.ok_or(Error::Closed)?)?;
                return Ok(Reply::Complete {
                    operation,
                    result: result["result"].clone(),
                });
            }
            let clock_floor: u64 = transaction.query_row(
                "SELECT clock_floor FROM meta WHERE singleton=1",
                [],
                |row| unsigned(row, 0),
            )?;
            mutation.key.validate(now.max(clock_floor))?;
            if payload.len() > 1024 * 1024 {
                return Err(Error::StoreBusy);
            }
            let mut prior_phase = None;
            if let Some(id) = &mutation.unit {
                let unit = super::store::snapshot(&transaction)?
                    .units
                    .into_iter()
                    .find(|unit| &unit.id == id && unit.closed.is_none())
                    .ok_or(Error::NotFound)?;
                super::move_hooks::require_available(&transaction, id)?;
                if unit.revision != mutation.revision
                    || !matches!(unit.phase.as_str(), "live" | "stopped")
                {
                    return Err(Error::RevisionChanged);
                }
                prior_phase = Some(unit.phase.clone());
                let pending: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM unit_session_intents i JOIN operations o ON o.id=i.operation WHERE i.unit=?1 AND o.phase<>'succeeded')", [id], |row| row.get(0))?;
                if pending {
                    return Err(Error::InvalidRequest("session_outcome_unknown"));
                }
            }
            match &mutation.action {
                Action::Rename { name, .. } => {
                    if !valid_name(name) {
                        return Err(Error::InvalidRequest("unit"));
                    }
                    let exists: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE name=?1 AND closed IS NULL AND id<>?2)", params![name,mutation.unit], |row| row.get(0))?;
                    if exists {
                        return Err(Error::InvalidRequest("unit_exists"));
                    }
                }
                Action::Release => {
                    if !state(
                        &transaction,
                        mutation.unit.as_deref().ok_or(Error::NotFound)?,
                    )?
                    .in_place
                    {
                        return Err(Error::InvalidRequest("not_adoptable"));
                    }
                }
                Action::Forget(id) => {
                    let exists: bool = transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM unit_history WHERE id=?1)",
                        [id],
                        |row| row.get(0),
                    )?;
                    if !exists {
                        return Err(Error::NotFound);
                    }
                }
                Action::Refresh(cycle) => {
                    let unit = mutation.unit.as_deref().ok_or(Error::NotFound)?;
                    let spec: String = transaction.query_row(
                        "SELECT spec FROM units WHERE id=?1",
                        [unit],
                        |row| row.get(0),
                    )?;
                    let spec: Spec = serde_json::from_str(&spec)?;
                    if !spec.capabilities.contains("refresh")
                        || state(&transaction, unit)?.refresh.is_some()
                        || cycle.launch.is_empty()
                    {
                        return Err(Error::InvalidRequest("refresh"));
                    }
                }
                Action::Auto(_) | Action::Work(_) => {}
            }
            if mutation.dry_run {
                return Ok(Reply::Validated);
            }
            let count: u64 =
                transaction.query_row("SELECT count(*) FROM operations", [], |row| {
                    unsigned(row, 0)
                })?;
            let nonterminal: u64 = transaction.query_row("SELECT count(*) FROM operations WHERE phase NOT IN ('succeeded','failed','cancelled') OR outcome='unknown'", [], |row| unsigned(row, 0))?;
            if count >= 180000 || nonterminal >= 1024 {
                return Err(Error::StoreBusy);
            }
            let operation = format!("op-{}", random_hex(16)?);
            transaction.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'running','unknown',1,NULL,?9,?9,?10)", params![generation,operation,mutation.key.random,db(mutation.key.issued_at)?,mutation.authorization.principal_key,hash(&payload),payload,mutation.command,db(now)?,db(policy)?])?;
            transaction.execute(
                "UPDATE meta SET clock_floor=max(clock_floor,?1) WHERE singleton=1",
                [db(now)?],
            )?;
            transaction.execute(
                "UPDATE operations SET result=?1 WHERE id=?2",
                params![
                    serde_json::json!({"command":mutation.command,"result":null}).to_string(),
                    operation
                ],
            )?;
            if let Action::Refresh(cycle) = &mutation.action {
                apply_action(
                    &transaction,
                    mutation.unit.as_deref(),
                    Action::Refresh(cycle.clone()),
                    now,
                )?;
                Reply::Intent(operation)
            } else if matches!(mutation.action, Action::Auto(_) | Action::Forget(_)) {
                let result = match &mutation.action {
                    Action::Auto(enabled) => {
                        let target: String = transaction.query_row(
                            "SELECT host||':'||name FROM units WHERE id=?1",
                            [mutation.unit.as_deref().ok_or(Error::NotFound)?],
                            |row| row.get(0),
                        )?;
                        serde_json::json!({"unit":target,"auto":enabled})
                    }
                    Action::Forget(id) => serde_json::json!({"forgotten":id}),
                    _ => return Err(Error::Closed),
                };
                apply_action(&transaction, mutation.unit.as_deref(), mutation.action, now)?;
                transaction.execute("UPDATE operations SET phase='succeeded',outcome='succeeded',result=?1 WHERE id=?2", params![serde_json::json!({"command":mutation.command,"result":result}).to_string(),operation])?;
                Reply::Complete { operation, result }
            } else if let Action::Work(payload) = &mutation.action {
                transaction.execute(
                    "INSERT INTO unit_session_work VALUES(?1,?2,'accepted')",
                    params![operation, payload.to_string()],
                )?;
                Reply::Intent(operation)
            } else {
                transaction.execute(
                    "INSERT INTO unit_session_intents VALUES(?1,?2,?3,?4)",
                    params![
                        operation,
                        mutation.unit,
                        db(mutation.revision.saturating_add(1))?,
                        serde_json::json!({"action":mutation.action,"phase":prior_phase})
                            .to_string()
                    ],
                )?;
                transaction.execute(
                    "UPDATE units SET phase='session_intent',revision=revision+1 WHERE id=?1",
                    [mutation.unit.as_deref().ok_or(Error::NotFound)?],
                )?;
                Reply::Intent(operation)
            }
        }
        Request::Finish { operation, result } => {
            let (unit,revision,action,command):(String,u64,String,String) = transaction.query_row("SELECT i.unit,i.revision,i.action,o.kind FROM unit_session_intents i JOIN operations o ON o.id=i.operation WHERE operation=?1 AND o.phase='running'", [&operation], |row| Ok((row.get(0)?,unsigned(row,1)?,row.get(2)?,row.get(3)?)))?;
            let current: u64 = transaction.query_row(
                "SELECT revision FROM units WHERE id=?1",
                [&unit],
                |row| unsigned(row, 0),
            )?;
            if revision != current {
                return Err(Error::RevisionChanged);
            }
            let saved: Value = serde_json::from_str(&action)?;
            let action: Action = serde_json::from_value(saved["action"].clone())?;
            if !matches!(action, Action::Release) {
                transaction.execute(
                    "UPDATE units SET phase=?1 WHERE id=?2",
                    params![saved["phase"].as_str().ok_or(Error::Closed)?, unit],
                )?;
            }
            apply_action(&transaction, Some(&unit), action, now)?;
            transaction.execute("UPDATE operations SET phase='succeeded',outcome='succeeded',result=?1,updated_at=?2,revision=revision+1 WHERE id=?3", params![serde_json::json!({"command":command,"result":result}).to_string(),db(now)?,operation])?;
            Reply::Complete { operation, result }
        }
        Request::Read(_) => return Err(Error::Closed),
    };
    transaction.commit()?;
    Ok(reply)
}

pub fn child_key(parent: &str, unit: &str) -> String {
    hash(&serde_json::json!([parent, unit]).to_string().into_bytes())[..32].into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn child_requests_are_stable_and_unambiguous() {
        let first = child_key("parent", "unit");
        assert_eq!(first.len(), 32);
        assert_eq!(first, child_key("parent", "unit"));
        assert_ne!(first, child_key("paren", "tunit"));
        assert_ne!(first, child_key("other", "unit"));
    }
    #[test]
    fn dry_run_request_is_not_a_writer_mutation() {
        let mutation = Mutation {
            authorization: Authorization {
                principal_key: "external:fixture".into(),
                asker_key: "label:fixture".into(),
                policy_revision: 0,
                inspect: crate::operations::InspectionScope::External,
            },
            generation: "fixture".into(),
            key: RequestKey {
                random: "a".repeat(32),
                issued_at: 1000,
            },
            command: "history forget".into(),
            payload: serde_json::json!({}),
            unit: None,
            revision: 0,
            action: Action::Forget("history".into()),
            dry_run: true,
        };
        assert!(!Request::Mutate(Box::new(mutation)).changes_state());
    }
}

pub fn run_command(
    program: &std::path::Path,
    arguments: &[String],
    directory: &std::path::Path,
    timeout: std::time::Duration,
) -> std::io::Result<std::process::Output> {
    run_command_input(program, arguments, directory, timeout, &[])
}

pub fn run_command_input(
    program: &std::path::Path,
    arguments: &[String],
    directory: &std::path::Path,
    timeout: std::time::Duration,
    input: &[u8],
) -> std::io::Result<std::process::Output> {
    use crate::host::process::{NativeProcessInspector, ProcessInspector};
    use nix::fcntl::{FcntlArg, OFlag, fcntl};
    use std::{
        io::{Read, Write},
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    if !program.is_absolute() || !directory.is_absolute() {
        return Err(std::io::Error::other(
            "absolute command and workspace paths required",
        ));
    }
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            "IFS= read -r gate || exit 1; exec \"$@\"",
            "airship-work",
        ])
        .arg(program)
        .args(arguments)
        .current_dir(directory)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .env_remove("AIRSHIP_UNIT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let identity = match NativeProcessInspector.inspect(child.id()) {
        Ok(snapshot) => snapshot.identity,
        Err(failure) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(failure);
        }
    };
    let result = (|| {
        let mut stdin = Some(
            child
                .stdin
                .take()
                .ok_or_else(|| std::io::Error::other("helper gate unavailable"))?,
        );
        if let Some(pipe) = &stdin {
            let flags = fcntl(pipe, FcntlArg::F_GETFL).map_err(std::io::Error::other)?;
            fcntl(
                pipe,
                FcntlArg::F_SETFL(OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK),
            )
            .map_err(std::io::Error::other)?;
        }
        let mut pending = b"release\n".to_vec();
        pending.extend_from_slice(input);
        let mut written = 0;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("helper stdout unavailable"))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| std::io::Error::other("helper stderr unavailable"))?;
        for pipe in [
            &stdout as &dyn std::os::fd::AsFd,
            &stderr as &dyn std::os::fd::AsFd,
        ] {
            let flags = fcntl(pipe, FcntlArg::F_GETFL).map_err(std::io::Error::other)?;
            fcntl(
                pipe,
                FcntlArg::F_SETFL(OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK),
            )
            .map_err(std::io::Error::other)?;
        }
        let mut output = Vec::new();
        let mut errors = Vec::new();
        let until = Instant::now() + timeout;
        loop {
            if let Some(pipe) = stdin.as_mut() {
                match pipe.write(&pending[written..]) {
                    Ok(0) => return Err(std::io::Error::other("helper input closed")),
                    Ok(count) => written += count,
                    Err(failure) if failure.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(failure) => return Err(failure),
                }
                if written == pending.len() {
                    stdin = None;
                }
            }
            let status = child.try_wait()?;
            let mut buffer = [0u8; 8192];
            let mut eof = 0;
            for (pipe, bytes) in [
                (&mut stdout as &mut dyn Read, &mut output),
                (&mut stderr as &mut dyn Read, &mut errors),
            ] {
                loop {
                    match pipe.read(&mut buffer) {
                        Ok(0) => {
                            eof += 1;
                            break;
                        }
                        Ok(count) => {
                            if bytes.len().saturating_add(count) > 1024 * 1024 {
                                return Err(std::io::Error::other("helper output exceeds 1 MiB"));
                            }
                            bytes.extend_from_slice(&buffer[..count]);
                        }
                        Err(failure) if failure.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(failure) => return Err(failure),
                    }
                }
            }
            if let Some(status) = status
                && eof == 2
            {
                return Ok(std::process::Output {
                    status,
                    stdout: output,
                    stderr: errors,
                });
            }
            if Instant::now() >= until {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "dependency helper deadline exceeded",
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })();
    if result.is_err() {
        crate::host::tmux::stop_process_tree(&identity, Duration::from_secs(2))?;
        let _ = child.wait();
    }
    result
}

#[cfg(test)]
mod transaction_tests {
    use super::*;
    fn database() -> Result<(Connection, Unit)> {
        let mut connection = Connection::open_in_memory()?;
        connection.execute_batch(storage::SCHEMA)?;
        connection.execute_batch(crate::notifications::SCHEMA)?;
        connection.execute_batch(super::super::store::SCHEMA)?;
        connection.execute_batch(crate::delivery::store::SCHEMA)?;
        connection.execute_batch(super::super::move_hooks::SCHEMA)?;
        connection.execute(
            "INSERT INTO meta VALUES(1,2,'local','generation',0,0,0,1000,0)",
            [],
        )?;
        let spec: Spec = serde_json::from_value(
            serde_json::json!({"role":"agent","runtime":"fixture","cwd":"/fixture","tier":null,"weight":null,"model":null,"effort":null,"permissions":"ask","framework":"none","parent":null,"tags":{},"capabilities":[],"oneshot":false,"launch":{"unit":"fixture","cwd":"/fixture","unit_dir":"/fixture/unit","mode":"tui","model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,"session_id":"fixture-session","resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}}}),
        )?;
        let begin = Begin {
            authorization: authorization(),
            generation: "generation".into(),
            key: RequestKey::generate(1000)?,
            command: "start".into(),
            payload: serde_json::json!({}),
            name: "fixture".into(),
            spec: Some(Box::new(spec)),
            launch_id: super::super::new_launch_id()?,
            slots: 2,
            heavy_slots: 1,
            dry_run: false,
        };
        super::super::store::apply(
            &mut connection,
            super::super::Request::Begin(Box::new(begin)),
            1000,
        )?;
        connection.execute("UPDATE units SET phase='live'", [])?;
        let unit = super::super::store::snapshot(&connection)?
            .units
            .into_iter()
            .next()
            .ok_or(Error::Closed)?;
        Ok((connection, unit))
    }
    #[test]
    fn adoption_binds_runtime_identity_and_release_removes_authority() -> Result<()> {
        use crate::{
            host::{
                process::{NativeStartIdentity, ProcessIdentity},
                tmux::{Adoption, Socket},
            },
            identity::{ManagedRoot, Restrictions},
            storage::LaunchRoot,
        };
        let (mut connection, fixture) = database()?;
        let launch = super::super::new_launch_id()?;
        let mut spec = fixture.spec.clone();
        spec.socket = "foreign-fixture".into();
        spec.launch.unit = "adopted-fixture".into();
        spec.launch.session_id = None;
        let reply = super::super::store::apply(
            &mut connection,
            super::super::Request::Begin(Box::new(Begin {
                authorization: authorization(),
                generation: "generation".into(),
                key: RequestKey::generate(1000)?,
                command: "adopt".into(),
                payload: serde_json::json!({}),
                name: "adopted-fixture".into(),
                spec: Some(Box::new(spec)),
                launch_id: launch.clone(),
                slots: 2,
                heavy_slots: 1,
                dry_run: false,
            })),
            1000,
        )?;
        let super::super::Reply::Accepted { unit, .. } = reply else {
            return Err(Error::Closed);
        };
        let pane_root = ProcessIdentity {
            boot_id: "fixture-boot".into(),
            pid: 41,
            start: NativeStartIdentity::LinuxTicks(1),
            uid: 1000,
        };
        let runtime = ProcessIdentity {
            pid: 42,
            ..pane_root.clone()
        };
        let adoption = Adoption {
            socket: Socket::Name("foreign-fixture".into()),
            pane: "%9".into(),
            pane_root,
            runtime: runtime.clone(),
        };
        apply(
            &mut connection,
            Request::Adopted {
                unit: unit.id.clone(),
                launch: launch.clone(),
                adoption: adoption.clone(),
            },
            1001,
        )?;
        assert!(matches!(
            apply(
                &mut connection,
                Request::Adopted {
                    unit: unit.id.clone(),
                    launch: launch.clone(),
                    adoption
                },
                1001
            ),
            Err(Error::RevisionChanged)
        ));
        let root = LaunchRoot::from_managed(
            &ManagedRoot {
                process: runtime.clone(),
                unit_id: unit.id.clone(),
                launch_id: launch.clone(),
                restrictions: Restrictions::default(),
                known_descendants: Vec::new(),
            },
            1000,
            1001,
        );
        super::super::store::apply(
            &mut connection,
            super::super::Request::Receipt {
                launch: launch.clone(),
                pane: "%9".into(),
                root: root.clone(),
            },
            1001,
        )?;
        let binding = |runtime_pid| super::super::Request::BindSession {
            unit: unit.id.clone(),
            launch: launch.clone(),
            revision: 2,
            expected: None,
            session: "exact-fixture-session".into(),
            runtime: "fixture".into(),
            pane: "%9".into(),
            root: root.clone(),
            evidence: super::super::SessionEvidence::Adopted {
                path: "/fixture/session.json".into(),
                pane_pid: 41,
                runtime_pid,
            },
        };
        assert!(matches!(
            super::super::store::apply(&mut connection, binding(43), 1002),
            Err(Error::InvalidRequest("session_binding"))
        ));
        super::super::store::apply(&mut connection, binding(42), 1002)?;
        let roots = storage::load_launch_roots(&connection)?;
        assert!(
            roots
                .iter()
                .any(|root| root.pid == 42 && root.unit_id == unit.id)
        );
        assert!(!roots.iter().any(|root| root.pid == 41));
        let saved = super::super::store::snapshot(&connection)?
            .units
            .into_iter()
            .find(|row| row.id == unit.id)
            .ok_or(Error::Closed)?;
        assert_eq!(saved.session_id.as_deref(), Some("exact-fixture-session"));
        let mut release = mutation(&saved, Action::Release)?;
        release.command = "release".into();
        let Reply::Intent(operation) =
            apply(&mut connection, Request::Mutate(Box::new(release)), 1003)?
        else {
            return Err(Error::Closed);
        };
        apply(
            &mut connection,
            Request::Finish {
                operation,
                result: serde_json::json!({"released":"adopted-fixture"}),
            },
            1004,
        )?;
        assert!(
            !storage::load_launch_roots(&connection)?
                .iter()
                .any(|root| root.unit_id == unit.id)
        );
        assert!(state(&connection, &unit.id)?.adoption.is_none());
        Ok(())
    }

    fn authorization() -> Authorization {
        Authorization {
            principal_key: "external:fixture".into(),
            asker_key: "label:fixture".into(),
            policy_revision: 0,
            inspect: crate::operations::InspectionScope::External,
        }
    }
    fn mutation(unit: &Unit, action: Action) -> Result<Mutation> {
        Ok(Mutation {
            authorization: authorization(),
            generation: "generation".into(),
            key: RequestKey::generate(1000)?,
            command: "auto".into(),
            payload: serde_json::json!({"arguments":{"target":"fixture"}}),
            unit: Some(unit.id.clone()),
            revision: unit.revision,
            action,
            dry_run: false,
        })
    }
    #[test]
    fn auto_replay_is_atomic_and_dry_run_changes_nothing() -> Result<()> {
        let (mut db, unit) = database()?;
        let mut change = mutation(&unit, Action::Auto(false))?;
        change.dry_run = true;
        assert!(matches!(
            apply(&mut db, Request::Mutate(Box::new(change.clone())), 1000)?,
            Reply::Validated
        ));
        assert!(!state(&db, &unit.id)?.disabled);
        assert_eq!(
            super::super::store::snapshot(&db)?.units[0].revision,
            unit.revision
        );
        change.dry_run = false;
        let first = apply(&mut db, Request::Mutate(Box::new(change.clone())), 1000)?;
        let second = apply(&mut db, Request::Mutate(Box::new(change)), 1001)?;
        let (
            Reply::Complete {
                operation: first, ..
            },
            Reply::Complete {
                operation: second, ..
            },
        ) = (first, second)
        else {
            return Err(Error::Closed);
        };
        assert_eq!(first, second);
        assert!(state(&db, &unit.id)?.disabled);
        assert_eq!(
            super::super::store::snapshot(&db)?.units[0].revision,
            unit.revision + 1
        );
        assert!(matches!(
            apply(
                &mut db,
                Request::Mutate(Box::new(mutation(&unit, Action::Auto(true))?)),
                1001
            ),
            Err(Error::RevisionChanged)
        ));
        Ok(())
    }
    #[test]
    fn upload_claim_refuses_changed_policy_without_consuming_intent() -> Result<()> {
        let (mut db, unit) = database()?;
        let mut change = mutation(&unit, Action::Work(serde_json::json!({"upload":"fixture"})))?;
        change.command = "_upload".into();
        change.unit = None;
        let Reply::Intent(operation) = apply(&mut db, Request::Mutate(Box::new(change)), 1000)?
        else {
            return Err(Error::Closed);
        };
        db.execute("UPDATE meta SET policy_revision=1", [])?;
        let before = db.total_changes();
        assert!(matches!(
            apply(
                &mut db,
                Request::ClaimAtPolicy {
                    operation: operation.clone(),
                    policy: 0
                },
                1001
            ),
            Err(Error::RevisionChanged)
        ));
        assert_eq!(db.total_changes(), before);
        let phase: String = db.query_row(
            "SELECT phase FROM unit_session_work WHERE operation=?1",
            [&operation],
            |row| row.get(0),
        )?;
        assert_eq!(phase, "accepted");
        assert!(matches!(
            apply(
                &mut db,
                Request::ClaimAtPolicy {
                    operation,
                    policy: 1
                },
                1001
            ),
            Err(Error::RevisionChanged)
        ));
        assert_eq!(db.total_changes(), before);
        Ok(())
    }

    #[test]
    fn upload_claim_at_current_policy_is_one_use() -> Result<()> {
        let (mut db, unit) = database()?;
        let payload = serde_json::json!({"upload":"fixture"});
        let mut change = mutation(&unit, Action::Work(payload.clone()))?;
        change.command = "_upload".into();
        change.unit = None;
        let Reply::Intent(operation) = apply(&mut db, Request::Mutate(Box::new(change)), 1000)?
        else {
            return Err(Error::Closed);
        };
        let Reply::Work(work) = apply(
            &mut db,
            Request::ClaimAtPolicy {
                operation: operation.clone(),
                policy: 0,
            },
            1001,
        )?
        else {
            return Err(Error::Closed);
        };
        assert_eq!(work, payload);
        assert!(matches!(
            apply(
                &mut db,
                Request::ClaimAtPolicy {
                    operation,
                    policy: 0
                },
                1001
            ),
            Err(Error::InvalidRequest("session_outcome_unknown"))
        ));
        Ok(())
    }

    #[test]
    fn external_intent_fences_unit_and_never_replays_automatically() -> Result<()> {
        let (mut db, unit) = database()?;
        let mut spec = unit.spec.clone();
        spec.launch.unit = "renamed".into();
        let mut change = mutation(
            &unit,
            Action::Rename {
                name: "renamed".into(),
                spec: Box::new(spec),
            },
        )?;
        change.command = "rename".into();
        let Reply::Intent(operation) =
            apply(&mut db, Request::Mutate(Box::new(change.clone())), 1000)?
        else {
            return Err(Error::Closed);
        };
        let fenced = super::super::store::snapshot(&db)?.units[0].clone();
        assert_eq!(fenced.phase, "session_intent");
        assert!(matches!(
            apply(&mut db, Request::Mutate(Box::new(change)), 1001),
            Err(Error::InvalidRequest("session_outcome_unknown"))
        ));
        apply(
            &mut db,
            Request::Finish {
                operation,
                result: serde_json::json!({"unit":"local:renamed"}),
            },
            1001,
        )?;
        let renamed = super::super::store::snapshot(&db)?.units[0].clone();
        assert_eq!(renamed.phase, "live");
        assert_eq!(renamed.name, "renamed");
        assert_eq!(state(&db, &unit.id)?.aliases, vec!["fixture"]);
        Ok(())
    }
}
