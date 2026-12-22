use super::Fence;
use crate::{
    operations::{Authorization, InspectionScope, RequestKey, hash, random_hex},
    storage::{Error, Result, db, unsigned},
    units::{Begin, Spec, Unit},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub struct Change {
    pub fence: Fence,
    pub authorization: Authorization,
    pub generation: String,
    pub key: RequestKey,
    pub spec: Spec,
    pub limits: Value,
    pub apply: String,
    pub payload: Value,
    pub dry_run: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pending {
    pub fence: Fence,
    pub generation: String,
    pub key: RequestKey,
    pub restart_key: RequestKey,
    pub replacement_launch: String,
    pub spec: Spec,
    pub limits: Value,
    pub apply: String,
    pub operation: Option<String>,
    pub applied: bool,
    #[serde(default)]
    pub failure: Option<String>,
    pub applied_launch: Option<String>,
    pub armed: bool,
    revision: u64,
    principal: String,
    asker: String,
    scope: String,
    scope_unit: Option<String>,
    policy_revision: u64,
}
impl Pending {
    pub fn outstanding(&self) -> bool {
        !self.applied && self.failure.is_none()
    }

    pub fn settings(&self) -> Value {
        json!({"model":self.spec.model,"effort":self.spec.effort,
            "provider":self.spec.launch.provider_id().unwrap_or_default(),"apply":self.apply,
            "ctx_limit":self.spec.inputs.ctx_limit,"ctx_limit_source":self.spec.inputs.ctx_limit_source})
    }

    pub fn authorization(&self) -> Authorization {
        Authorization {
            principal_key: self.principal.clone(),
            asker_key: self.asker.clone(),
            policy_revision: self.policy_revision,
            inspect: match self.scope.as_str() {
                "unit" => InspectionScope::Unit(self.scope_unit.clone().unwrap_or_default()),
                "operator" => InspectionScope::Operator,
                _ => InspectionScope::External,
            },
        }
    }
    pub fn payload(&self) -> Value {
        json!({"pending_policy":self.key.random})
    }
    pub fn matches_session(&self, unit: &Unit) -> bool {
        match self.fence.session.as_ref() {
            Some(session) => unit.session_id.as_ref() == Some(session),
            None => unit.conversation_revision == 0,
        }
    }
    pub fn admission(&self, unit: &Unit, slots: u64, heavy_slots: u64) -> Result<Begin> {
        if unit.id != self.fence.unit
            || unit.launch_id != self.fence.launch
            || !self.matches_session(unit)
            || unit.phase != "live"
            || unit.session_id.is_none()
        {
            return Err(Error::RevisionChanged);
        }
        let mut spec = unit.spec.clone();
        spec.model = self.spec.model.clone();
        spec.effort = self.spec.effort.clone();
        spec.permissions = self.spec.permissions.clone();
        spec.inputs = self.spec.inputs.clone();
        spec.launch.model = self.spec.launch.model.clone();
        spec.launch.effort = self.spec.launch.effort.clone();
        spec.launch.provider = self.spec.launch.provider.clone();
        spec.launch.inherit_context_observation(&self.spec.launch);
        spec.launch.permission = self.spec.launch.permission.clone();
        spec.launch.prompt = None;
        Ok(Begin {
            authorization: self.authorization(),
            generation: self.generation.clone(),
            key: self.restart_key.clone(),
            command: "restart".into(),
            payload: self.payload(),
            name: unit.name.clone(),
            spec: Some(Box::new(spec)),
            launch_id: self.replacement_launch.clone(),
            slots,
            heavy_slots,
            settled: None,
            dry_run: false,
        })
    }
}

pub enum Request {
    Presence,
    Read(String),
    Queue(Box<Change>),
    Operation {
        unit: String,
        key: String,
        operation: String,
    },
    Applied {
        unit: String,
        key: String,
        launch: String,
    },
    Failed {
        unit: String,
        key: String,
        reason: String,
    },
    Arm {
        unit: String,
        key: String,
    },
}
#[derive(Clone, Debug)]
pub enum Reply {
    Presence(bool),
    Pending(Option<Box<Pending>>),
    Queued { operation: String, result: Value },
    Updated,
    Validated,
}
impl Request {
    pub(crate) fn bytes(&self) -> Result<usize> {
        Ok(match self {
            Self::Presence => 0,
            Self::Read(unit) => unit.len(),
            Self::Queue(change) => {
                serde_json::to_vec(&change.spec)?.len()
                    + serde_json::to_vec(&change.payload)?.len()
                    + 4096
            }
            Self::Operation {
                unit,
                key,
                operation,
            } => unit.len() + key.len() + operation.len(),
            Self::Applied { unit, key, launch } => unit.len() + key.len() + launch.len(),
            Self::Arm { unit, key } => unit.len() + key.len(),
            Self::Failed { unit, key, reason } => unit.len() + key.len() + reason.len(),
        })
    }
}
pub(crate) fn read(connection: &Connection, unit: &str) -> Result<Option<Pending>> {
    connection
        .query_row(
            "SELECT payload FROM runtime_pending_policy WHERE unit=?1",
            [unit],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str(&payload).map_err(Error::from))
        .transpose()
}
pub fn apply(connection: &mut Connection, request: Request, now: u64) -> Result<Reply> {
    match request {
        Request::Presence => connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM runtime_pending_policy)",
                [],
                |row| row.get(0),
            )
            .map(Reply::Presence)
            .map_err(Error::from),
        Request::Read(unit) => Ok(Reply::Pending(read(connection, &unit)?.map(Box::new))),
        Request::Queue(change) => queue(connection, *change, now),
        request => {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let applied_launch = if let Request::Applied { launch, .. } = &request {
                Some(launch.clone())
            } else {
                None
            };
            let failure = match &request {
                Request::Failed { reason, .. } => Some(reason.clone()),
                _ => None,
            };
            let (unit, key, operation) = match request {
                Request::Operation {
                    unit,
                    key,
                    operation,
                } => (unit, key, Some(operation)),
                Request::Applied { unit, key, .. } | Request::Failed { unit, key, .. } => {
                    (unit, key, None)
                }
                Request::Arm { unit, key } => (unit, key, Some(String::new())),
                _ => return Err(Error::InvalidRequest("pending policy request")),
            };
            let mut pending = read(&transaction, &unit)?.ok_or(Error::NotFound)?;
            if pending.key.random != key {
                return Ok(Reply::Updated);
            }
            if let Some(reason) = failure {
                if pending.failure.as_ref() == Some(&reason) {
                    return Ok(Reply::Updated);
                }
                pending.failure = Some(reason);
            } else if let Some(operation) = operation {
                if operation.is_empty() {
                    if pending.armed {
                        return Ok(Reply::Updated);
                    }
                    pending.armed = true;
                } else {
                    if pending.operation.as_ref() == Some(&operation) {
                        return Ok(Reply::Updated);
                    }
                    pending.operation = Some(operation);
                }
            } else {
                if pending.applied && pending.applied_launch == applied_launch {
                    return Ok(Reply::Updated);
                }
                pending.applied = true;
                pending.applied_launch = applied_launch;
            }
            pending.revision = pending.revision.checked_add(1).ok_or(Error::StoreBusy)?;
            transaction.execute(
                "UPDATE runtime_pending_policy SET payload=?1 WHERE unit=?2",
                params![serde_json::to_string(&pending)?, unit],
            )?;
            transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'runtime.policy_changed',?2,?3,'public',?4,?5)",params![random_hex(16)?,unit,db(pending.revision)?,json!({"armed":pending.armed,"applied":pending.applied,"failure":pending.failure}).to_string(),db(now)?])?;
            transaction.execute(
                "UPDATE meta SET clock_floor=max(clock_floor,?1) WHERE singleton=1",
                [db(now)?],
            )?;
            transaction.commit()?;
            Ok(Reply::Updated)
        }
    }
}
fn queue(connection: &mut Connection, change: Change, now: u64) -> Result<Reply> {
    if !["idle", "now", "next-restart"].contains(&change.apply.as_str())
        || serde_json::to_vec(&change.spec)?.len() > 512 * 1024
    {
        return Err(Error::InvalidRequest("pending policy"));
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (generation, policy): (String, u64) = transaction.query_row(
        "SELECT generation,policy_revision FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?)),
    )?;
    if change.generation != generation || change.authorization.policy_revision != policy {
        return Err(Error::RevisionChanged);
    }
    let digest = hash(&serde_json::to_vec(&(
        "set",
        &change.payload,
        change.key.issued_at,
    ))?);
    let existing:Option<(String,String,String,String)>=transaction.query_row("SELECT id,principal_key,payload_hash,result FROM operations WHERE generation=?1 AND request_key=?2",params![generation,change.key.random],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?;
    if let Some((operation, principal, stored, result)) = existing {
        if principal != change.authorization.principal_key || stored != digest {
            return Err(Error::IdempotencyConflict("payload_or_principal"));
        }
        let result: Value = serde_json::from_str(&result)?;
        return Ok(Reply::Queued {
            operation,
            result: result["result"].clone(),
        });
    }
    change.key.validate(now)?;
    crate::units::move_hooks::require_available(&transaction, &change.fence.unit)?;
    let valid:bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND session_id IS ?3 AND revision=?4 AND phase='live' AND closed IS NULL)",params![change.fence.unit,change.fence.launch,change.fence.session,db(change.fence.unit_revision)?],|row|row.get(0))?;
    if !valid {
        return Err(Error::RevisionChanged);
    }
    let args = change.payload["arguments"].as_object();
    if let Some(args) = args {
        if args
            .get("launch_id")
            .is_some_and(|id| id != &change.fence.launch)
        {
            return Err(Error::RevisionChanged);
        }
        if let Some(expected) = args.get("conversation_revision")
            && expected.as_str().and_then(|s| s.parse().ok())
                != Some(crate::units::conversation::revision(
                    &transaction,
                    &change.fence.unit,
                )?)
        {
            return Err(Error::RevisionChanged);
        }
    }
    let guarded = args.is_some_and(crate::units::change_is_guarded);
    if read(&transaction, &change.fence.unit)?
        .is_some_and(|pending| pending.outstanding() && (pending.operation.is_some() || guarded))
    {
        return Err(Error::StoreBusy);
    }
    if change.dry_run {
        return Ok(Reply::Validated);
    }
    let count: u64 = transaction.query_row("SELECT count(*) FROM operations", [], |row| {
        unsigned(row, 0)
    })?;
    if count >= 180000 {
        return Err(Error::StoreBusy);
    }
    let (scope, scope_unit) = match &change.authorization.inspect {
        InspectionScope::Unit(unit) => ("unit", Some(unit.clone())),
        InspectionScope::Operator => ("operator", None),
        InspectionScope::External => ("external", None),
        InspectionScope::Unverified => return Err(Error::Refused),
    };
    let pending = Pending {
        fence: change.fence,
        generation: generation.clone(),
        key: change.key.clone(),
        restart_key: RequestKey::generate(now)?,
        replacement_launch: random_hex(16)?,
        spec: change.spec,
        limits: change.limits,
        apply: change.apply,
        operation: None,
        applied: false,
        failure: None,
        applied_launch: None,
        armed: false,
        revision: 1,
        principal: change.authorization.principal_key.clone(),
        asker: change.authorization.asker_key,
        scope: scope.into(),
        scope_unit,
        policy_revision: policy,
    };
    let operation = format!("op-{}", random_hex(16)?);
    let result = json!({"pending":true,"apply":pending.apply,"unit":pending.spec.launch.unit});
    transaction.execute("INSERT INTO runtime_pending_policy(unit,payload) VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload",params![pending.fence.unit,serde_json::to_string(&pending)?])?;
    transaction.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) VALUES(?1,?2,?3,?4,?5,?6,?7,'set','succeeded','confirmed',1,?8,?9,?9,?10)",params![generation,operation,change.key.random,db(change.key.issued_at)?,change.authorization.principal_key,digest,serde_json::to_vec(&change.payload)?,json!({"command":"set","result":result}).to_string(),db(now)?,db(policy)?])?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'runtime.policy_pending',?2,?3,'public',?4,?5)",params![random_hex(16)?,pending.fence.unit,db(pending.fence.unit_revision)?,json!({"apply":pending.apply}).to_string(),db(now)?])?;
    transaction.execute(
        "UPDATE meta SET clock_floor=max(clock_floor,?1) WHERE singleton=1",
        [db(now)?],
    )?;
    transaction.commit()?;
    Ok(Reply::Queued { operation, result })
}

pub(crate) fn queue_host_permissions(
    transaction: &rusqlite::Transaction<'_>,
    authorization: &Authorization,
    generation: &str,
    operation: &str,
    mode: crate::config::permissions::Mode,
    apply: &str,
    now: u64,
) -> Result<()> {
    let rows = transaction.prepare("SELECT id,launch_id,session_id,revision,spec FROM units WHERE closed IS NULL AND phase='live'")?.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, unsigned(r, 3)?, r.get::<_, String>(4)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for (unit, launch, session, revision, bytes) in rows {
        crate::units::move_hooks::require_available(transaction, &unit)?;
        let previous = read(transaction, &unit)?;
        if previous
            .as_ref()
            .is_some_and(|p| !p.applied && (p.operation.is_some() || p.apply != apply))
        {
            return Err(Error::StoreBusy);
        }
        let mut spec: Spec = previous
            .as_ref()
            .filter(|p| !p.applied)
            .map(|p| p.spec.clone())
            .unwrap_or(serde_json::from_str(&bytes)?);
        let requested = spec
            .permission_override
            .as_deref()
            .map(crate::config::permissions::Mode::parse)
            .transpose()
            .map_err(|_| Error::InvalidRequest("permission override"))?;
        let effective = requested.map_or(mode, |requested| requested.min(mode));
        if spec.permissions == effective.name() && previous.as_ref().is_none_or(|p| p.applied) {
            continue;
        }
        spec.permissions = effective.name().into();
        spec.launch.permission = effective.name().into();
        spec.launch.prompt = None;
        let pending = Pending {
            fence: Fence {
                unit: unit.clone(),
                launch,
                session,
                unit_revision: revision,
                revision: 0,
            },
            generation: generation.into(),
            key: RequestKey::generate(now)?,
            restart_key: RequestKey::generate(now)?,
            replacement_launch: random_hex(16)?,
            limits: serde_json::to_value(&spec.inputs)?,
            spec,
            apply: apply.into(),
            operation: None,
            applied: false,
            failure: None,
            applied_launch: None,
            armed: true,
            revision: 1,
            principal: authorization.principal_key.clone(),
            asker: authorization.asker_key.clone(),
            scope: "external".into(),
            scope_unit: None,
            policy_revision: authorization.policy_revision,
        };
        transaction.execute("INSERT INTO runtime_pending_policy VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload", params![unit,serde_json::to_string(&pending)?])?;
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'runtime.policy_pending',?2,?3,'public',?4,?5)", params![operation,unit,db(revision)?,json!({"apply":apply,"permissions":effective}).to_string(),db(now)?])?;
    }
    Ok(())
}

#[cfg(test)]
mod host_permission_tests {
    use super::*;
    #[test]
    fn host_policy_retains_stricter_overrides_and_exact_session_restart() -> Result<()> {
        let mut connection = Connection::open_in_memory()?;
        for schema in [
            crate::storage::SCHEMA,
            crate::units::store::SCHEMA,
            crate::units::move_hooks::SCHEMA,
            crate::observations::store::SCHEMA,
        ] {
            connection.execute_batch(schema)?;
        }
        connection.execute(
            "INSERT INTO meta VALUES(1,2,'box-a','generation',0,0,1,1000,0)",
            [],
        )?;
        let spec: Spec = serde_json::from_value(
            json!({"role":"fixture","runtime":"fixture","cwd":"/fixture","tier":null,"weight":null,"model":null,"effort":null,"permissions":"unattended","framework":"none","parent":null,"tags":{},"capabilities":[],"oneshot":false,"launch":{"unit":"fixture","cwd":"/fixture","unit_dir":"/fixture/unit","mode":"tui","model":null,"effort":null,"permission":"unattended","allow":[],"brief":null,"prompt":null,"session_id":"session-fixture","resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}}}),
        )?;
        connection.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES('generation','operation','request',1000,'external:fixture','hash','start','succeeded','confirmed',1,1000,1000,0)",[])?;
        connection.execute("INSERT INTO units VALUES('unit','fixture','box-a',?1,'launch','session-fixture','%1','live',NULL,2,1000,NULL,'operation')",[serde_json::to_string(&spec)?])?;
        let mut strict = spec.clone();
        strict.permissions = "ask".into();
        strict.permission_override = Some("ask".into());
        strict.launch.permission = "ask".into();
        strict.launch.unit = "strict".into();
        connection.execute("INSERT INTO units VALUES('strict','strict','box-a',?1,'strict-launch','strict-session','%2','live',NULL,2,1000,NULL,'operation')",[serde_json::to_string(&strict)?])?;
        let authorization = Authorization {
            principal_key: "external:fixture".into(),
            asker_key: "fixture".into(),
            policy_revision: 0,
            inspect: InspectionScope::External,
        };
        let transaction = connection.transaction()?;
        queue_host_permissions(
            &transaction,
            &authorization,
            "generation",
            "host-operation",
            crate::config::permissions::Mode::Auto,
            "idle",
            1001,
        )?;
        transaction.commit()?;
        let pending = read(&connection, "unit")?.ok_or(Error::NotFound)?;
        assert!(pending.armed);
        assert_eq!(pending.spec.permissions, "auto");
        assert_eq!(pending.spec.launch.permission, "auto");
        assert_eq!(pending.fence.session.as_deref(), Some("session-fixture"));
        assert!(read(&connection, "strict")?.is_none());
        let transaction = connection.transaction()?;
        assert!(matches!(
            queue_host_permissions(
                &transaction,
                &authorization,
                "generation",
                "other",
                crate::config::permissions::Mode::Ask,
                "next-restart",
                1002
            ),
            Err(Error::StoreBusy)
        ));
        let mut renamed = spec.clone();
        renamed.launch.unit = "renamed".into();
        let unit = Unit {
            id: "unit".into(),
            name: "renamed".into(),
            host: "box-a".into(),
            spec: renamed,
            launch_id: "launch".into(),
            session_id: Some("session-fixture".into()),
            conversation_revision: 0,
            pane: Some("%1".into()),
            phase: "live".into(),
            diagnostic: None,
            revision: 3,
            started: 1000,
            closed: None,
            operation_id: "operation".into(),
        };
        let mut unbound = pending.clone();
        unbound.fence.session = None;
        assert!(unbound.admission(&unit, 2, 1).is_ok());
        let mut cleared = unit.clone();
        cleared.conversation_revision = 1;
        assert!(unbound.admission(&cleared, 2, 1).is_err());
        assert_ne!(unit.revision, pending.fence.unit_revision);
        let begin = pending.admission(&unit, 2, 1)?;
        let admitted = begin.spec.ok_or(Error::NotFound)?;
        assert_eq!(begin.name, "renamed");
        assert_eq!(admitted.launch.unit, "renamed");
        assert_eq!(admitted.permissions, "auto");
        assert_eq!(admitted.launch.permission, "auto");
        let mut replaced = unit.clone();
        replaced.launch_id = "other-launch".into();
        assert!(matches!(
            pending.admission(&replaced, 2, 1),
            Err(Error::RevisionChanged)
        ));
        drop(transaction);
        apply(
            &mut connection,
            Request::Failed {
                unit: unit.id.clone(),
                key: pending.key.random.clone(),
                reason: "Conversation changed".into(),
            },
            1003,
        )?;
        assert_eq!(
            read(&connection, &unit.id)?
                .and_then(|pending| pending.failure)
                .as_deref(),
            Some("Conversation changed")
        );
        Ok(())
    }
}
