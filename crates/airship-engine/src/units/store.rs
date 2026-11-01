mod import;
pub(crate) use import::{Stopped, import_stopped};

use super::*;
use crate::operations::{hash, random_hex};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use storage::{Error, Result, db, optional_unsigned, unsigned};

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS unit_session_work(operation TEXT PRIMARY KEY REFERENCES operations(id),payload TEXT NOT NULL,phase TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_session_state(unit TEXT PRIMARY KEY REFERENCES units(id),payload TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_session_intents(operation TEXT PRIMARY KEY REFERENCES operations(id),unit TEXT NOT NULL,revision INTEGER NOT NULL,action TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_job_origins(operation TEXT PRIMARY KEY REFERENCES operations(id),phase TEXT NOT NULL,prior_operation TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_session_bindings(launch TEXT PRIMARY KEY REFERENCES unit_launches(id),session TEXT NOT NULL,evidence TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_conversation_generations(unit TEXT PRIMARY KEY REFERENCES units(id),revision INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS unit_conversation_facts(launch TEXT NOT NULL REFERENCES unit_launches(id),revision INTEGER NOT NULL,cleared INTEGER NOT NULL,input_seen INTEGER NOT NULL,history_seen INTEGER NOT NULL,source_bound INTEGER NOT NULL,PRIMARY KEY(launch,revision));
CREATE INDEX IF NOT EXISTS unit_conversation_events ON events(entity_id,kind,revision);
CREATE TABLE IF NOT EXISTS unit_conversation_transcripts(launch TEXT PRIMARY KEY REFERENCES unit_launches(id));
CREATE TABLE IF NOT EXISTS unit_conversation_inputs(launch TEXT PRIMARY KEY REFERENCES unit_launches(id));
CREATE TABLE IF NOT EXISTS unit_fresh_launches(launch TEXT PRIMARY KEY REFERENCES unit_launches(id));
CREATE TABLE IF NOT EXISTS unit_launch_specs(launch TEXT PRIMARY KEY REFERENCES unit_launches(id),spec TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS runner_steps(unit TEXT NOT NULL REFERENCES units(id),key TEXT NOT NULL,revision INTEGER NOT NULL,launch TEXT NOT NULL REFERENCES unit_launches(id),unfinished INTEGER NOT NULL,payload TEXT NOT NULL,created_at INTEGER NOT NULL,PRIMARY KEY(unit,key,revision));
CREATE TABLE IF NOT EXISTS unit_stop_evidence(launch TEXT PRIMARY KEY REFERENCES unit_launches(id),payload TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_jobs(operation TEXT PRIMARY KEY REFERENCES operations(id),unit TEXT NOT NULL,command TEXT NOT NULL,launch TEXT NOT NULL,spec TEXT NOT NULL,phase TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS units(id TEXT PRIMARY KEY,name TEXT NOT NULL,host TEXT NOT NULL,spec TEXT NOT NULL,launch_id TEXT NOT NULL,session_id TEXT,pane TEXT,phase TEXT NOT NULL,diagnostic TEXT,revision INTEGER NOT NULL,started INTEGER NOT NULL,closed INTEGER,operation_id TEXT NOT NULL);
CREATE UNIQUE INDEX IF NOT EXISTS units_active_name ON units(name) WHERE closed IS NULL;
CREATE TABLE IF NOT EXISTS unit_launches(id TEXT PRIMARY KEY,operation_id TEXT NOT NULL REFERENCES operations(id),unit_id TEXT NOT NULL REFERENCES units(id),previous TEXT,phase TEXT NOT NULL,client_pid INTEGER,client_start TEXT,client_boot TEXT,client_uid INTEGER,root_launch TEXT REFERENCES launch_roots(launch_id),created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS unit_history_details(launch TEXT PRIMARY KEY REFERENCES unit_launches(id),payload TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_history(id TEXT PRIMARY KEY,unit_id TEXT NOT NULL REFERENCES units(id),launch_id TEXT NOT NULL REFERENCES unit_launches(id),name TEXT NOT NULL,host TEXT NOT NULL,role TEXT NOT NULL,runtime TEXT NOT NULL,cwd TEXT NOT NULL,session_id TEXT,started INTEGER NOT NULL,closed INTEGER NOT NULL,model TEXT,tags TEXT NOT NULL,UNIQUE(unit_id,launch_id));
CREATE TABLE IF NOT EXISTS unit_reservations(unit_id TEXT PRIMARY KEY REFERENCES units(id),weight TEXT,created_at INTEGER NOT NULL);
INSERT OR IGNORE INTO unit_conversation_generations SELECT l.unit_id,1 FROM unit_session_bindings b JOIN unit_launches l ON l.id=b.launch WHERE b.evidence='\"ClearingHook\"' GROUP BY l.unit_id;
";

pub(super) fn units(connection: &Connection) -> Result<Vec<Unit>> {
    let mut statement = connection.prepare("SELECT id,name,host,spec,launch_id,session_id,pane,phase,diagnostic,revision,started,closed,operation_id,coalesce((SELECT revision FROM unit_conversation_generations WHERE unit=units.id),0) FROM units ORDER BY name,id LIMIT 10001")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, Option<String>>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, String>(7)?,
            row.get::<_, Option<String>>(8)?,
            unsigned(row, 9)?,
            unsigned(row, 10)?,
            optional_unsigned(row, 11)?,
            row.get::<_, String>(12)?,
            unsigned(row, 13)?,
        ))
    })?;
    let mut result = Vec::new();
    let mut bytes = 0;
    for row in rows {
        let (
            id,
            name,
            host,
            spec,
            launch_id,
            session_id,
            pane,
            phase,
            diagnostic,
            revision,
            started,
            closed,
            operation_id,
            conversation_revision,
        ) = row?;
        bytes += spec.len();
        if result.len() >= 10000 || bytes > 8 * 1024 * 1024 {
            return Err(Error::StoreBusy);
        }
        result.push(Unit {
            conversation_revision,
            id,
            name,
            host,
            spec: serde_json::from_str(&spec)?,
            launch_id,
            session_id,
            pane,
            phase,
            diagnostic,
            revision,
            started,
            closed,
            operation_id,
        });
    }
    Ok(result)
}

pub fn snapshot(connection: &Connection) -> Result<Snapshot> {
    let roots = storage::load_launch_roots(connection)?;
    let mut statement = connection.prepare("SELECT l.id,l.unit_id,l.previous,l.phase,l.client_pid,l.client_start,l.client_boot,l.client_uid,l.root_launch,l.operation_id,s.spec FROM unit_launches l LEFT JOIN unit_launch_specs s ON s.launch=l.id ORDER BY l.created_at,l.id LIMIT 10001")?;
    let mut launches = Vec::new();
    let mut launch_bytes = 0usize;
    for row in statement.query_map([], |row| {
        let id: String = row.get(0)?;
        let unit_id: String = row.get(1)?;
        let client_pid: Option<u32> = row.get(4)?;
        let client = if let Some(pid) = client_pid {
            Some(LaunchRoot {
                launch_id: id.clone(),
                unit_id: unit_id.clone(),
                pid,
                native_start: row.get(5)?,
                boot_id: row.get(6)?,
                uid: row.get(7)?,
                gid: 0,
                capabilities: None,
                oneshot: false,
                read_only: false,
                created_at: 0,
            })
        } else {
            None
        };
        let root_launch: Option<String> = row.get(8)?;
        let applied_spec = row
            .get::<_, Option<String>>(10)?
            .map(|spec| {
                serde_json::from_str::<Spec>(&spec).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        10,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })
            })
            .transpose()?;
        Ok(Launch {
            id,
            applied_spec,
            operation_id: row.get(9)?,
            unit_id,
            previous: row.get(2)?,
            phase: row.get(3)?,
            client,
            root: root_launch
                .and_then(|id| roots.iter().find(|root| root.launch_id == id).cloned()),
        })
    })? {
        if launches.len() >= 10000 {
            return Err(Error::StoreBusy);
        }
        let launch = row?;
        launch_bytes = launch_bytes.saturating_add(serde_json::to_vec(&launch)?.len());
        if launch_bytes > 8 * 1024 * 1024 {
            return Err(Error::StoreBusy);
        }
        launches.push(launch);
    }
    let history = history(connection, 1000)?;
    let mut statement = connection.prepare("SELECT operation,unit,command,launch,spec,phase FROM unit_jobs ORDER BY operation LIMIT 10001")?;
    let mut jobs = Vec::new();
    let mut job_bytes = 0;
    for row in statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
        ))
    })? {
        let (operation, unit, command, launch, spec, phase) = row?;
        job_bytes += spec.len();
        if jobs.len() >= 10000 || job_bytes > 16 * 1024 * 1024 {
            return Err(Error::StoreBusy);
        }
        jobs.push(Job {
            operation,
            unit,
            command,
            launch,
            spec: serde_json::from_str(&spec)?,
            phase,
        });
    }
    Ok(Snapshot {
        jobs,
        units: units(connection)?,
        launches,
        history,
    })
}

pub(super) fn history(connection: &Connection, limit: u32) -> Result<Vec<History>> {
    let mut statement = connection.prepare("SELECT id,host,name,role,runtime,cwd,session_id,started,closed,model,tags,unit_id,launch_id FROM unit_history ORDER BY closed DESC,id DESC LIMIT ?1")?;
    let mut history = Vec::new();
    let mut history_bytes = 0;
    let mut delivery_states = std::collections::BTreeMap::new();
    for row in statement.query_map([limit], |row| Ok(History {unit_id:row.get(11)?,launch_id:row.get(12)?,record:serde_json::json!({"id":row.get::<_,String>(0)?,"host":row.get::<_,String>(1)?,"name":row.get::<_,String>(2)?,"role":row.get::<_,String>(3)?,"runtime":row.get::<_,String>(4)?,"cwd":row.get::<_,String>(5)?,"session_id":row.get::<_,Option<String>>(6)?,"started":unsigned(row,7)?,"closed":unsigned(row,8)?,"model":row.get::<_,Option<String>>(9)?,"tags":serde_json::from_str::<Value>(&row.get::<_,String>(10)?).map_err(|error| rusqlite::Error::FromSqlConversionFailure(10,rusqlite::types::Type::Text,Box::new(error)))?,"exit":null,"last_line":"","origin":"launched","moved_to":null,"move_id":null,"adopted_as":null,"resumable":true})}))? { let mut row=row?;
        let spec: Option<String> = connection.query_row("SELECT spec FROM unit_launch_specs WHERE launch=?1",[&row.launch_id],|saved|saved.get(0)).optional()?;
        if let Some(spec) = spec {
            let spec: Spec = serde_json::from_str(&spec)?;
            row.record["owns_worktree"] = serde_json::json!(super::worktree::owned_path(&spec).is_some());
            row.record["model"] = serde_json::json!(spec.model);
            row.record["effort"] = serde_json::json!(spec.effort);
            row.record["permissions"] = serde_json::json!({"mode":spec.permissions});
            if let Value::Object(inputs) = serde_json::to_value(&spec.inputs)? {
                for (key,value) in inputs { row.record[key] = value; }
            }
        }
        let imported: Option<String> = connection.query_row("SELECT payload FROM unit_history_details WHERE launch=?1",[&row.launch_id],|saved|saved.get(0)).optional()?;
        if let Some(imported) = imported { row.record = serde_json::from_str(&imported)?; }
        row.record["unit_id"] = serde_json::json!(row.unit_id);
        row.record["launch_id"] = serde_json::json!(row.launch_id);
        let unsettled = if let Some(value) = delivery_states.get(&row.unit_id) { *value } else {
            let value = super::move_hooks::unsettled_delivery(connection, &row.unit_id)?;
            delivery_states.insert(row.unit_id.clone(), value);
            value
        };
        row.record["delivery_unsettled"] = serde_json::json!(unsettled);
        history_bytes+=serde_json::to_vec(&row)?.len();if history_bytes>8*1024*1024 {return Err(Error::StoreBusy);} history.push(row); }
    if serde_json::to_vec(&history)?.len() > 8 * 1024 * 1024 {
        return Err(Error::StoreBusy);
    }
    Ok(history)
}

fn verification_roots(connection: &Connection) -> Result<Vec<crate::identity::ManagedRoot>> {
    let mut unit_states = std::collections::BTreeMap::new();
    let mut statement = connection.prepare(
        "SELECT id,launch_id,closed IS NOT NULL,phase FROM units ORDER BY started,id LIMIT 10001",
    )?;
    let mut bytes = 0;
    for row in statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, bool>(2)?,
            row.get::<_, String>(3)?,
        ))
    })? {
        let (id, launch, closed, phase) = row?;
        bytes += id.len() + launch.len() + phase.len();
        if unit_states.len() >= 10000 || bytes > 8 * 1024 * 1024 {
            return Err(Error::StoreBusy);
        }
        unit_states.insert(id, (launch, closed, phase));
    }
    let roots = storage::load_launch_roots(connection)?;
    let mut statement = connection
        .prepare("SELECT launch,payload FROM unit_stop_evidence ORDER BY launch LIMIT 10001")?;
    let mut evidence = std::collections::BTreeMap::new();
    let mut bytes = 0;
    for row in statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })? {
        let (launch, payload) = row?;
        bytes += payload.len();
        if bytes > 8 * 1024 * 1024 || evidence.len() >= 10000 {
            return Err(Error::StoreBusy);
        }
        evidence.insert(
            launch,
            serde_json::from_str::<Vec<super::launch::SavedStopMember>>(&payload)?,
        );
    }
    let mut current = roots
        .into_iter()
        .map(|saved| {
            let mut root = saved.managed()?;
            if let Some(members) = evidence.get(&saved.launch_id) {
                for member in members {
                    if member.root.unit_id != saved.unit_id
                        || member.root.launch_id != saved.launch_id
                    {
                        return Err(Error::SchemaMismatch);
                    }
                    let process = member.root.managed()?.process;
                    if process != root.process {
                        root.known_descendants.push(process);
                    }
                }
            }
            if let Some((launch, closed, phase)) = unit_states.get(&saved.unit_id)
                && (launch != &saved.launch_id
                    || *closed
                    || !matches!(phase.as_str(), "live" | "stop_intent" | "restart_intent"))
            {
                root.launch_id.clear();
            }
            Ok(root)
        })
        .collect::<Result<Vec<_>>>()?;
    current.extend(super::steps::verification_roots(connection)?);
    Ok(current)
}

fn event(transaction: &Transaction<'_>, unit: &str, phase: &str, now: u64) -> Result<()> {
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) SELECT ?1,'unit.changed',id,revision,'public',?2,?3 FROM units WHERE id=?4", params![random_hex(16)?,serde_json::json!({"phase":phase}).to_string(),db(now)?,unit])?;
    Ok(())
}

fn archive(transaction: &Transaction<'_>, unit: &Unit, now: u64) -> Result<()> {
    if let Some(payload) = transaction
        .query_row(
            "SELECT payload FROM unit_session_state WHERE unit=?1",
            [&unit.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    {
        let saved: super::session_ops::State = serde_json::from_str(&payload)?;
        if saved.adoption.is_some() {
            transaction.execute("INSERT INTO unit_history_details VALUES(?1,?2) ON CONFLICT(launch) DO UPDATE SET payload=excluded.payload",params![unit.launch_id,serde_json::json!({"origin":"adopted","adopted_as":unit.name}).to_string()])?;
        }
    }
    transaction.execute("INSERT OR IGNORE INTO unit_history(id,unit_id,launch_id,name,host,role,runtime,cwd,session_id,started,closed,model,tags) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",params![format!("h-{}",random_hex(6)?),unit.id,unit.launch_id,unit.name,unit.host,unit.spec.role,unit.spec.runtime,unit.spec.cwd,unit.session_id,db(unit.started)?,db(now)?,unit.spec.model,serde_json::to_string(&unit.spec.tags)?])?;
    Ok(())
}

fn replay(
    connection: &Connection,
    authorization: &Authorization,
    generation: &str,
    key: &RequestKey,
    payload: &[u8],
) -> Result<Reply> {
    let existing: Option<(String,String,String,Option<String>,String)> = connection.query_row("SELECT id,principal_key,payload_hash,result,phase FROM operations WHERE generation=?1 AND request_key=?2",params![generation,key.random],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?))).optional()?;
    if let Some((id, principal, digest, result, phase)) = existing {
        if principal != authorization.principal_key || digest != hash(payload) {
            return Err(Error::IdempotencyConflict("payload_or_principal"));
        }
        if phase == "failed" {
            return Err(Error::IdempotencyConflict("not_attempted"));
        }
        if phase == "cancelled" {
            return Err(Error::IdempotencyConflict("key_expired"));
        }
        if let Some(result) = result.filter(|_| phase == "succeeded") {
            let stored: Value = serde_json::from_str(&result)?;
            return Ok(Reply::Complete {
                operation_id: id,
                result: stored["result"].clone(),
            });
        }
        let snapshot = snapshot(connection)?;
        let job = snapshot.jobs.iter().find(|job| job.operation == id);
        let mut unit = snapshot
            .units
            .into_iter()
            .find(|unit| unit.operation_id == id || job.is_some_and(|job| job.unit == unit.id))
            .ok_or(Error::NotFound)?;
        unit.operation_id = id.clone();
        let launch = snapshot
            .launches
            .into_iter()
            .find(|launch| launch.id == unit.launch_id)
            .ok_or(Error::NotFound)?;
        return Ok(Reply::Accepted {
            unit: Box::new(unit),
            launch: Box::new(launch),
            replay: true,
        });
    }
    Ok(Reply::Missing)
}

fn begin(connection: &mut Connection, request: Begin, now: u64) -> Result<Reply> {
    let payload = serde_json::to_vec(&(&request.command, &request.payload, request.key.issued_at))?;
    if payload.len() > 1024 * 1024 || !valid_name(&request.name) {
        return Err(Error::InvalidRequest("unit"));
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (generation, policy, host): (String, u64, String) = transaction.query_row(
        "SELECT generation,policy_revision,host_identity FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?, row.get(2)?)),
    )?;
    if generation != request.generation {
        return Err(Error::IdempotencyConflict("generation"));
    }
    match replay(
        &transaction,
        &request.authorization,
        &generation,
        &request.key,
        &payload,
    )? {
        Reply::Missing => {}
        reply => return Ok(reply),
    }
    request.key.validate(now)?;
    super::move_hooks::admit(&transaction, &request.name, now)?;
    if request.authorization.policy_revision != policy {
        return Err(Error::RevisionChanged);
    }
    let launches: u32 =
        transaction.query_row("SELECT count(*) FROM unit_launches", [], |row| row.get(0))?;
    if launches >= 10000 && matches!(request.command.as_str(), "start" | "adopt" | "restart") {
        return Err(Error::StoreBusy);
    }
    let count: u64 = transaction.query_row("SELECT count(*) FROM operations", [], |row| {
        unsigned(row, 0)
    })?;
    let pending:u64 = transaction.query_row("SELECT count(*) FROM operations WHERE phase NOT IN ('succeeded','failed','cancelled') OR outcome='unknown'",[],|row|unsigned(row,0))?;
    if count >= 180000 || pending >= 1024 {
        return Err(Error::StoreBusy);
    }
    let mut rows = units(&transaction)?;
    let prior = rows
        .iter()
        .find(|unit| unit.name == request.name && unit.closed.is_none())
        .map(|unit| (unit.phase.clone(), unit.operation_id.clone()));
    let operation_id = format!("op-{}", random_hex(16)?);
    let unit = if matches!(request.command.as_str(), "start" | "adopt") {
        if rows
            .iter()
            .any(|unit| unit.name == request.name && unit.closed.is_none())
        {
            return Err(Error::InvalidRequest("unit_exists"));
        }
        let spec = *request.spec.clone().ok_or(Error::InvalidRequest("spec"))?;
        let (used, heavy) = super::move_hooks::capacity(&transaction, now)?;
        if used >= request.slots
            || (spec.weight.as_deref() == Some("heavy") && heavy >= request.heavy_slots)
        {
            return Err(Error::InvalidRequest("no_capacity"));
        }
        Unit {
            id: format!("u-{}", random_hex(16)?),
            name: request.name,
            host,
            spec,
            launch_id: request.launch_id.clone(),
            session_id: None,
            conversation_revision: 0,
            pane: None,
            phase: "launch_intent".into(),
            diagnostic: None,
            revision: 1,
            started: now,
            closed: None,
            operation_id: operation_id.clone(),
        }
    } else {
        let mut unit = rows
            .drain(..)
            .find(|unit| unit.name == request.name && unit.closed.is_none())
            .ok_or(Error::NotFound)?;
        if let Some(target) = request
            .payload
            .pointer("/arguments/target")
            .and_then(Value::as_str)
        {
            let target = target
                .strip_prefix(&format!("{}:", unit.host))
                .unwrap_or(target);
            if target != unit.id && target != unit.name {
                return Err(Error::RevisionChanged);
            }
        }
        if !matches!(unit.phase.as_str(), "live" | "stopped") {
            let rooted: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM unit_launches WHERE id=?1 AND unit_id=?2 AND root_launch IS NOT NULL)",
                params![unit.launch_id, unit.id], |row| row.get(0),
            )?;
            if unit.phase != "launch_unknown" || (request.command == "restart" && !rooted) {
                return Err(Error::RevisionChanged);
            }
        }
        if request.command == "restart"
            && unit.spec.runner.is_none()
            && !super::plain::is_plain(&unit.spec)
        {
            let conversation = super::conversation::read(&transaction, &unit.id, &unit.launch_id)?;
            if unit.session_id.is_none()
                && (!conversation.first_input() || unit.spec.launch.prompt.is_some())
            {
                return Err(Error::DeliveryCode("not_submitted"));
            }
            if unit.session_id.is_some()
                && !conversation.transcript_bound
                && !conversation.first_input()
            {
                return Err(Error::InvalidRequest("conversation_unbound"));
            }
        }
        if request.command == "restart" && unit.phase == "stopped" {
            let (used, heavy) = super::move_hooks::capacity(&transaction, now)?;
            if used >= request.slots
                || (unit.spec.weight.as_deref() == Some("heavy") && heavy >= request.heavy_slots)
            {
                return Err(Error::InvalidRequest("no_capacity"));
            }
        }
        unit.operation_id = operation_id.clone();
        unit.revision += 1;
        unit.phase = if request.command == "restart" {
            "restart_intent"
        } else {
            "stop_intent"
        }
        .into();
        unit
    };
    if request.dry_run {
        return Ok(Reply::Validated);
    }
    transaction.execute(
        "UPDATE meta SET clock_floor=max(clock_floor,?1) WHERE singleton=1",
        [db(now)?],
    )?;
    transaction.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'accepted','unknown',1,NULL,?9,?9,?10)", params![generation,operation_id,request.key.random,db(request.key.issued_at)?,request.authorization.principal_key,hash(&payload),payload,request.command,db(now)?,db(policy)?])?;
    transaction.execute(
        "UPDATE operations SET result=?1 WHERE id=?2",
        params![
            serde_json::json!({"command":request.command,"result":null}).to_string(),
            operation_id
        ],
    )?;
    let mut job_spec = unit.spec.clone();
    if request.command == "restart" {
        job_spec.launch.prompt = None;
        if let Some(spec) = &request.spec {
            job_spec = *spec.clone();
        }
    }
    if request.command == "restart" {
        job_spec.launch.resume_id = if super::conversation::read(
            &transaction,
            &unit.id,
            &unit.launch_id,
        )?
        .unused_launch()
        {
            None
        } else {
            unit.session_id.clone()
        };
        job_spec.launch.session_id = unit.session_id.clone();
    }
    transaction.execute(
        "INSERT INTO unit_jobs VALUES(?1,?2,?3,?4,?5,'accepted')",
        params![
            operation_id,
            unit.id,
            request.command,
            request.launch_id,
            serde_json::to_string(&job_spec)?
        ],
    )?;
    if let Some((phase, prior_operation)) = prior {
        transaction.execute(
            "INSERT INTO unit_job_origins VALUES(?1,?2,?3)",
            params![operation_id, phase, prior_operation],
        )?;
    }
    if matches!(request.command.as_str(), "start" | "adopt") {
        transaction.execute(
            "INSERT INTO units VALUES(?1,?2,?3,?4,?5,?6,NULL,?7,NULL,1,?8,NULL,?9)",
            params![
                unit.id,
                unit.name,
                unit.host,
                serde_json::to_string(&unit.spec)?,
                unit.launch_id,
                unit.spec.launch.session_id,
                unit.phase,
                db(now)?,
                operation_id
            ],
        )?;
        transaction.execute(
            "INSERT INTO unit_reservations VALUES(?1,?2,?3)",
            params![unit.id, unit.spec.weight, db(now)?],
        )?;
        transaction.execute(
            "INSERT INTO unit_launches(id,unit_id,phase,created_at,operation_id) VALUES(?1,?2,'intent',?3,?4)",
            params![unit.launch_id, unit.id, db(now)?,operation_id],
        )?;
        super::conversation::initialize(
            &transaction,
            &unit.launch_id,
            unit.conversation_revision,
            None,
        )?;
    } else {
        if request.command == "restart" {
            transaction.execute(
                "INSERT OR IGNORE INTO unit_reservations VALUES(?1,?2,?3)",
                params![unit.id, unit.spec.weight, db(now)?],
            )?;
        }
        transaction.execute(
            "UPDATE units SET phase=?1,revision=?2,operation_id=?3,diagnostic=NULL WHERE id=?4",
            params![unit.phase, db(unit.revision)?, operation_id, unit.id],
        )?;
    }
    if matches!(request.command.as_str(), "start" | "adopt") {
        transaction.execute(
            "INSERT INTO unit_launch_specs VALUES(?1,?2)",
            params![unit.launch_id, serde_json::to_string(&unit.spec)?],
        )?;
    }
    if request.command == "start"
        && unit.spec.runner.is_none()
        && unit.spec.launch.mode == "tui"
        && unit.spec.launch.resume_id.is_none()
        && unit.spec.launch.prompt.is_none()
    {
        transaction.execute(
            "INSERT INTO unit_fresh_launches VALUES(?1)",
            [&unit.launch_id],
        )?;
    }
    event(&transaction, &unit.id, &unit.phase, now)?;
    let snapshot = snapshot(&transaction)?;
    let launch = snapshot
        .launches
        .into_iter()
        .find(|launch| launch.id == unit.launch_id)
        .ok_or(Error::NotFound)?;
    let saved = snapshot
        .units
        .into_iter()
        .find(|row| row.id == unit.id)
        .ok_or(Error::NotFound)?;
    transaction.commit()?;
    Ok(Reply::Accepted {
        unit: Box::new(saved),
        launch: Box::new(launch),
        replay: false,
    })
}

pub fn apply(connection: &mut Connection, request: Request, now: u64) -> Result<Reply> {
    if let Request::Session(request) = request {
        return super::session_ops::apply(connection, *request, now).map(Reply::Session);
    }
    if let Request::Runner(request) = request {
        return super::steps::apply(connection, *request, now)
            .map(|step| Reply::Runner(step.map(Box::new)));
    }
    if matches!(request, Request::VerificationRoots) {
        return Ok(Reply::VerificationRoots(verification_roots(connection)?));
    }
    if let Request::Begin(request) = request {
        return begin(connection, *request, now);
    }
    if let Request::Replay {
        authorization,
        generation,
        key,
        command,
        payload,
    } = request
    {
        let saved: String =
            connection.query_row("SELECT generation FROM meta WHERE singleton=1", [], |row| {
                row.get(0)
            })?;
        if saved != generation {
            return Err(Error::IdempotencyConflict("generation"));
        }
        let payload = serde_json::to_vec(&(command, payload, key.issued_at))?;
        return replay(connection, &authorization, &generation, &key, &payload);
    }
    if let Request::JobResult { operation } = request {
        let result: String = connection.query_row(
            "SELECT result FROM operations WHERE id=?1 AND phase='succeeded'",
            [&operation],
            |row| row.get(0),
        )?;
        let stored: Value = serde_json::from_str(&result)?;
        return Ok(Reply::Complete {
            operation_id: operation,
            result: stored["result"].clone(),
        });
    }
    if let Request::ReadStopEvidence { launch } = request {
        let payload: Option<String> = connection
            .query_row(
                "SELECT payload FROM unit_stop_evidence WHERE launch=?1",
                [launch],
                |row| row.get(0),
            )
            .optional()?;
        return Ok(Reply::StopEvidence(
            payload
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?
                .unwrap_or_else(|| serde_json::json!([])),
        ));
    }
    if let Request::Conversation { unit, launch } = &request {
        return Ok(Reply::Conversation(super::conversation::read(
            connection, unit, launch,
        )?));
    }
    if matches!(request, Request::Capacity) {
        let (occupied, heavy_used) = super::move_hooks::capacity(connection, now)?;
        let used: u64 = connection.query_row(
            "SELECT count(*) FROM unit_reservations r JOIN units u ON u.id=r.unit_id WHERE u.phase='live' AND u.closed IS NULL",
            [], |row| unsigned(row, 0),
        )?;
        return Ok(Reply::Capacity {
            used,
            reserved: occupied.saturating_sub(used),
            heavy_used,
        });
    }
    if matches!(request, Request::View) {
        let transaction = connection.transaction()?;
        let view = super::view::read(&transaction)?;
        transaction.commit()?;
        return Ok(Reply::View(view));
    }
    if matches!(request, Request::Read) {
        return Ok(Reply::Snapshot(snapshot(connection)?));
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    match request {
        Request::NotAttempted {
            unit,
            launch,
            revision,
            client,
        } => {
            let saved = units(&transaction)?
                .into_iter()
                .find(|row| {
                    row.id == unit
                        && row.launch_id == launch
                        && row.revision == revision
                        && row.closed.is_none()
                        && matches!(
                            row.phase.as_str(),
                            "launch_intent" | "launch_unknown" | "stop_intent"
                        )
                })
                .ok_or(Error::RevisionChanged)?;
            let valid = if let Some(client) = client {
                client.unit_id==unit && client.launch_id==launch && transaction.query_row("SELECT EXISTS(SELECT 1 FROM unit_launches WHERE id=?1 AND unit_id=?2 AND client_pid=?3 AND client_start=?4 AND client_boot=?5 AND client_uid=?6 AND root_launch IS NULL AND phase='client')",params![launch,unit,client.pid,client.native_start,client.boot_id,client.uid],|row|row.get::<_,bool>(0))?
            } else {
                transaction.query_row("SELECT EXISTS(SELECT 1 FROM unit_launches WHERE id=?1 AND unit_id=?2 AND client_pid IS NULL AND root_launch IS NULL AND phase='intent')",params![launch,unit],|row|row.get::<_,bool>(0))?
            };
            if !valid {
                return Err(Error::RevisionChanged);
            }
            transaction.execute(
                "UPDATE unit_launches SET phase='not_attempted' WHERE id=?1",
                [&launch],
            )?;
            transaction.execute("UPDATE units SET phase='stopped',session_id=?2,revision=revision+1,diagnostic='Launch was not attempted' WHERE id=?1",params![unit,saved.spec.launch.resume_id])?;
            transaction.execute("DELETE FROM unit_reservations WHERE unit_id=?1", [&unit])?;
            if saved.phase != "stop_intent" {
                transaction.execute(
                    "UPDATE unit_jobs SET phase='finished' WHERE operation=?1",
                    [&saved.operation_id],
                )?;
                transaction.execute("UPDATE operations SET phase='failed',outcome='not_attempted',revision=revision+1,updated_at=?1 WHERE id=?2 AND phase<>'succeeded'",params![db(now)?,saved.operation_id])?;
            }
            event(&transaction, &unit, "not_attempted", now)?;
        }
        Request::ExpireAccepted => {
            let floor: u64 = transaction.query_row(
                "SELECT clock_floor FROM meta WHERE singleton=1",
                [],
                |row| unsigned(row, 0),
            )?;
            let effective = now.max(floor);
            let mut statement=transaction.prepare("SELECT j.operation,j.unit,j.command,j.launch FROM unit_jobs j JOIN operations o ON o.id=j.operation WHERE j.phase='accepted' AND o.phase='accepted' AND o.issued_at<?1 LIMIT 1024")?;
            let candidates = statement
                .query_map([db(effective.saturating_sub(86400))?], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            drop(statement);
            for (operation, unit, command, launch) in candidates {
                let safe: bool=transaction.query_row("SELECT NOT EXISTS(SELECT 1 FROM unit_launches WHERE id=?1 AND (client_pid IS NOT NULL OR root_launch IS NOT NULL OR phase<>'intent'))",[&launch],|row|row.get(0))?;
                if !safe {
                    continue;
                }
                if command == "start" {
                    if transaction.execute("UPDATE units SET phase='closed',closed=?1,revision=revision+1,diagnostic='Acceptance expired before effects' WHERE id=?2 AND operation_id=?3 AND phase='launch_intent'",params![db(effective)?,unit,operation])?!=1 {continue;}
                    transaction
                        .execute("DELETE FROM unit_reservations WHERE unit_id=?1", [&unit])?;
                } else {
                    let mut prior: Option<(String, String)> = transaction
                        .query_row(
                            "SELECT phase,prior_operation FROM unit_job_origins WHERE operation=?1",
                            [&operation],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()?;
                    if prior.is_none() {
                        prior=transaction.query_row("SELECT CASE WHEN EXISTS(SELECT 1 FROM unit_history h WHERE h.unit_id=u.id AND h.launch_id=u.launch_id) THEN 'stopped' ELSE 'live' END,l.operation_id FROM units u JOIN unit_launches l ON l.id=u.launch_id WHERE u.id=?1 AND u.operation_id=?2 AND u.pane IS NOT NULL AND l.root_launch IS NOT NULL",params![unit,operation],|row|Ok((row.get(0)?,row.get(1)?))).optional()?;
                    }
                    let Some((phase, prior_operation)) = prior else {
                        continue;
                    };
                    if transaction.execute("UPDATE units SET phase=?1,operation_id=?2,revision=revision+1,diagnostic=NULL WHERE id=?3 AND operation_id=?4 AND phase IN ('stop_intent','restart_intent')",params![phase,prior_operation,unit,operation])?!=1 {continue;}
                    if phase == "stopped" {
                        transaction
                            .execute("DELETE FROM unit_reservations WHERE unit_id=?1", [&unit])?;
                    }
                }
                transaction.execute("UPDATE unit_jobs SET phase='cancelled' WHERE operation=?1 AND phase='accepted'",[&operation])?;
                transaction.execute("UPDATE operations SET phase='cancelled',outcome='not_attempted',revision=revision+1,updated_at=?1 WHERE id=?2",params![db(effective)?,operation])?;
                event(&transaction, &unit, "acceptance_expired", effective)?;
            }
        }
        Request::BindSession {
            unit,
            launch,
            revision,
            expected,
            session,
            runtime,
            pane,
            root,
            evidence,
        } => {
            let saved = units(&transaction)?
                .into_iter()
                .find(|row| {
                    row.id == unit
                        && row.launch_id == launch
                        && row.revision == revision
                        && row.session_id == expected
                        && row.spec.runtime == runtime
                        && row.pane.as_deref() == Some(pane.as_str())
                        && row.phase == "live"
                        && row.closed.is_none()
                })
                .ok_or(Error::RevisionChanged)?;
            let valid = match &evidence {
                SessionEvidence::Adopted {
                    path,
                    pane_pid,
                    runtime_pid,
                } => {
                    let payload: String = transaction.query_row(
                        "SELECT payload FROM unit_session_state WHERE unit=?1",
                        [&unit],
                        |row| row.get(0),
                    )?;
                    let saved: super::session_ops::State = serde_json::from_str(&payload)?;
                    expected.is_none()
                        && !path.is_empty()
                        && path.len() <= 4096
                        && saved.adoption.is_some_and(|adoption| {
                            adoption.runtime.pid == *runtime_pid
                                && adoption.pane_root.pid == *pane_pid
                                && adoption.pane == pane
                        })
                }
                SessionEvidence::StartingTranscript { path, .. } => {
                    expected
                        .as_deref()
                        .is_none_or(|expected| expected == session)
                        && !path.is_empty()
                        && path.len() <= 4096
                        && !super::conversation::read(&transaction, &unit, &launch)?
                            .transcript_bound
                }
                SessionEvidence::ClearingHook => {
                    super::move_hooks::require_available(&transaction, &unit)?;
                    expected.is_some() && expected.as_deref() != Some(session.as_str())
                }
            };
            if !valid
                || session.is_empty()
                || session.len() > 256
                || session.contains(['/', '\\', '\0'])
                || session == "."
                || session == ".."
            {
                return Err(Error::InvalidRequest("session_binding"));
            }
            let current = storage::load_launch_roots(&transaction)?
                .into_iter()
                .find(|current| current.launch_id == launch && current.unit_id == unit)
                .ok_or(Error::RevisionChanged)?;
            if current.managed()?.process != root.managed()?.process
                || root.launch_id != launch
                || root.unit_id != unit
            {
                return Err(Error::RevisionChanged);
            }
            crate::delivery::store::bind_first_input(
                &transaction,
                &root,
                &runtime,
                &pane,
                &session,
                &evidence,
            )?;
            match &evidence {
                SessionEvidence::ClearingHook => {
                    super::conversation::preserve(&transaction, &launch)?;
                    let revision = super::conversation::revision(&transaction, &unit)?;
                    crate::delivery::store::confirm_clear(
                        &transaction,
                        &crate::delivery::store::ClearBoundary {
                            unit: &unit,
                            launch: &launch,
                            previous: expected.as_deref().ok_or(Error::RevisionChanged)?,
                            session: &session,
                            runtime: &runtime,
                            pane: &pane,
                            root: &root,
                            revision,
                        },
                        now,
                    )?;
                    crate::delivery::store::close_receipt_owner(
                        &transaction,
                        &unit,
                        "The native conversation changed before this input was confirmed",
                        now,
                    )?;
                    crate::delivery::store::bind_queue_generation(
                        &transaction,
                        &unit,
                        revision,
                        true,
                        now,
                    )?;
                    transaction.execute("INSERT INTO unit_conversation_generations VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET revision=excluded.revision", params![unit, db(revision.checked_add(1).ok_or(Error::StoreBusy)?)?])?;
                    super::conversation::clear(
                        &transaction,
                        &unit,
                        &launch,
                        revision.checked_add(1).ok_or(Error::StoreBusy)?,
                    )?;
                }
                SessionEvidence::StartingTranscript { .. } => {
                    crate::delivery::controls::bind_startup_trust(
                        &transaction,
                        &saved,
                        &root,
                        &session,
                    )?;
                    crate::delivery::store::bind_queue_generation(
                        &transaction,
                        &unit,
                        saved.conversation_revision,
                        false,
                        now,
                    )?;
                    super::conversation::record_source(&transaction, &launch)?;
                }
                SessionEvidence::Adopted { .. } => {
                    super::conversation::record_source(&transaction, &launch)?
                }
            }
            let mut spec = saved.spec;
            spec.launch.session_id = Some(session.clone());
            let payload = serde_json::to_string(&spec)?;
            transaction.execute(
                "UPDATE units SET session_id=?1,spec=?2,revision=revision+1 WHERE id=?3",
                params![session, payload, unit],
            )?;
            transaction.execute("INSERT INTO unit_session_bindings VALUES(?1,?2,?3) ON CONFLICT(launch) DO UPDATE SET session=excluded.session,evidence=excluded.evidence",params![launch,session,serde_json::to_string(&evidence)?])?;
            transaction.execute("INSERT INTO unit_launch_specs VALUES(?1,?2) ON CONFLICT(launch) DO UPDATE SET spec=excluded.spec",params![launch,payload])?;
            transaction.execute(
                "UPDATE unit_jobs SET spec=?1 WHERE launch=?2",
                params![payload, launch],
            )?;
            event(&transaction, &unit, "session_bound", now)?;
        }
        Request::AppliedSpec {
            unit,
            launch,
            revision,
            spec,
        } => {
            let saved = units(&transaction)?
                .into_iter()
                .find(|row| {
                    row.id == unit
                        && row.launch_id == launch
                        && row.revision == revision
                        && row.closed.is_none()
                        && row.phase == "live"
                })
                .ok_or(Error::RevisionChanged)?;
            let mut expected = saved.spec.clone();
            expected.model = spec.model.clone();
            expected.effort = spec.effort.clone();
            expected.permissions = spec.permissions.clone();
            expected.inputs = spec.inputs.clone();
            expected.launch.model = spec.launch.model.clone();
            expected.launch.effort = spec.launch.effort.clone();
            expected.launch.permission = spec.launch.permission.clone();
            if serde_json::to_value(&expected)? != serde_json::to_value(&spec)?
                || spec.model != spec.launch.model
                || spec.effort != spec.launch.effort
                || spec.permissions != spec.launch.permission
            {
                return Err(Error::InvalidRequest("applied_spec"));
            }
            let payload = serde_json::to_string(&spec)?;
            if payload.len() > 512 * 1024 {
                return Err(Error::StoreBusy);
            }
            transaction.execute(
                "UPDATE units SET spec=?1,revision=revision+1 WHERE id=?2",
                params![payload, unit],
            )?;
            transaction.execute("INSERT INTO unit_launch_specs VALUES(?1,?2) ON CONFLICT(launch) DO UPDATE SET spec=excluded.spec",params![launch,payload])?;
            transaction.execute(
                "UPDATE unit_jobs SET spec=?1 WHERE launch=?2",
                params![payload, launch],
            )?;
            event(&transaction, &unit, "spec_applied", now)?;
        }
        Request::StopEvidence { launch, evidence } => {
            let payload = serde_json::to_string(&evidence)?;
            if payload.len() > 8 * 1024 * 1024
                || evidence
                    .as_array()
                    .is_none_or(|members| members.len() > 8192)
            {
                return Err(Error::InvalidRequest("stop_evidence"));
            }
            let unit: String = transaction.query_row(
                "SELECT unit_id FROM unit_launches WHERE id=?1",
                [&launch],
                |row| row.get(0),
            )?;
            let changed=transaction.execute("INSERT INTO unit_stop_evidence VALUES(?1,?2) ON CONFLICT(launch) DO UPDATE SET payload=excluded.payload WHERE payload<>excluded.payload",params![launch,payload])?;
            if changed != 0 {
                transaction.execute("UPDATE units SET revision=revision+1 WHERE id=?1", [&unit])?;
                event(&transaction, &unit, "stop_evidence", now)?;
            }
        }
        Request::JobPhase {
            operation,
            from,
            phase,
        } => {
            if !matches!(
                (from.as_str(), phase.as_str()),
                ("accepted", "ready")
                    | ("ready", "prepared")
                    | ("prepared", "dispatching")
                    | ("prepared", "stopping")
            ) {
                return Err(Error::InvalidRequest("job_phase"));
            }
            if transaction.execute(
                "UPDATE unit_jobs SET phase=?1 WHERE operation=?2 AND phase=?3",
                params![phase, operation, from],
            )? != 1
            {
                return Err(Error::RevisionChanged);
            }
            transaction.execute("UPDATE operations SET phase='running',updated_at=?1,revision=revision+1 WHERE id=?2 AND phase<>'succeeded'",params![db(now)?,operation])?;
        }
        Request::Released { launch } => {
            let phase: String = transaction.query_row(
                "SELECT phase FROM unit_launches WHERE id=?1",
                [&launch],
                |row| row.get(0),
            )?;
            if phase == "released" {
                return Ok(Reply::Updated);
            }
            if transaction.execute(
                "UPDATE unit_launches SET phase='released' WHERE id=?1 AND phase='receipt'",
                [launch],
            )? != 1
            {
                return Err(Error::RevisionChanged);
            }
        }
        Request::Replace {
            unit,
            operation,
            launch,
            permissions,
        } => {
            let saved = units(&transaction)?
                .into_iter()
                .find(|row| {
                    row.id == unit
                        && row.operation_id == operation
                        && row.phase == "stopped"
                        && row.closed.is_none()
                })
                .ok_or(Error::RevisionChanged)?;
            let adoption: Option<String> = transaction
                .query_row(
                    "SELECT payload FROM unit_session_state WHERE unit=?1",
                    [&unit],
                    |row| row.get(0),
                )
                .optional()?;
            let mut adoption = adoption
                .map(|payload| serde_json::from_str::<super::session_ops::State>(&payload))
                .transpose()?;
            let was_adopted = adoption
                .as_ref()
                .is_some_and(|state| state.adoption.is_some());
            if let Some(state) = adoption.as_mut().filter(|state| state.adoption.is_some()) {
                state.adoption = None;
                state.in_place = false;
                transaction.execute(
                    "UPDATE unit_session_state SET payload=?1 WHERE unit=?2",
                    params![serde_json::to_string(state)?, unit],
                )?;
                transaction.execute("UPDATE units SET pane=NULL WHERE id=?1", [&unit])?;
            }
            transaction.execute("INSERT INTO unit_launches(id,unit_id,previous,phase,created_at,operation_id) VALUES(?1,?2,?3,'intent',?4,?5)",params![launch,unit,if was_adopted || saved.pane.is_none(){None}else{Some(&saved.launch_id)},db(now)?,operation])?;
            transaction.execute(
                "INSERT OR IGNORE INTO unit_reservations VALUES(?1,?2,?3)",
                params![unit, saved.spec.weight, db(now)?],
            )?;
            let payload: String = transaction.query_row("SELECT spec FROM unit_jobs WHERE operation=?1 AND unit=?2 AND launch=?3 AND command='restart'",params![operation,unit,launch],|row|row.get(0))?;
            let mut spec: Spec = serde_json::from_str(&payload)?;
            if spec.permissions != permissions {
                return Err(Error::RevisionChanged);
            }
            spec.launch.prompt = None;
            let prior_conversation =
                super::conversation::read(&transaction, &unit, &saved.launch_id)?;
            if spec.launch.resume_id.is_none() && prior_conversation.unused_launch() {
                transaction.execute("INSERT INTO unit_fresh_launches VALUES(?1)", [&launch])?;
            }
            super::conversation::initialize(
                &transaction,
                &launch,
                saved.conversation_revision,
                Some(&prior_conversation),
            )?;
            transaction.execute(
                "INSERT INTO unit_launch_specs VALUES(?1,?2)",
                params![launch, serde_json::to_string(&spec)?],
            )?;
            transaction.execute("UPDATE units SET launch_id=?1,phase='launch_intent',revision=revision+1,spec=?3 WHERE id=?2",params![launch,unit,serde_json::to_string(&spec)?])?;
            transaction.execute(
                "UPDATE unit_jobs SET phase='prepared' WHERE operation=?1",
                [&operation],
            )?;
            super::steps::rebind(&transaction, &unit, &saved.launch_id, &launch, now)?;
            event(&transaction, &saved.id, "launch_intent", now)?;
        }
        Request::Client { launch, root } => {
            root.managed()?;
            if transaction.execute("UPDATE unit_launches SET client_pid=?1,client_start=?2,client_boot=?3,client_uid=?4,phase='client' WHERE id=?5 AND phase='intent'",params![root.pid,root.native_start,root.boot_id,root.uid,launch])? != 1 {return Err(Error::RevisionChanged);}
        }
        Request::Recover {
            unit,
            launch,
            operation,
            revision,
            pane,
            root,
        } => {
            root.managed()?;
            let saved = units(&transaction)?
                .into_iter()
                .find(|saved| {
                    saved.id == unit
                        && saved.launch_id == launch
                        && saved.operation_id == operation
                        && saved.revision == revision
                        && saved.pane.as_deref() == Some(pane.as_str())
                        && saved.closed.is_none()
                        && matches!(saved.phase.as_str(), "live" | "launch_unknown")
                })
                .ok_or(Error::RevisionChanged)?;
            let verified: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM unit_launches l JOIN launch_roots r ON r.launch_id=l.root_launch WHERE l.id=?1 AND l.unit_id=?2 AND l.phase IN ('receipt','released') AND r.pid=?3 AND r.native_start=?4 AND r.boot_id=?5 AND r.uid=?6 AND r.gid=?7)", params![launch,unit,root.pid,root.native_start,root.boot_id,root.uid,root.gid], |row| row.get(0))?;
            if !verified || root.launch_id != launch || root.unit_id != unit {
                return Err(Error::RevisionChanged);
            }
            if saved.phase == "live" && saved.diagnostic.is_none() {
                return Ok(Reply::Updated);
            }
            transaction.execute(
                "UPDATE units SET phase='live',diagnostic=NULL,revision=revision+1 WHERE id=?1",
                [&unit],
            )?;
            event(&transaction, &unit, "live", now)?;
        }
        Request::Receipt { launch, pane, root } => {
            let unit_id: String = transaction.query_row(
                "SELECT unit_id FROM unit_launches WHERE id=?1",
                [&launch],
                |row| row.get(0),
            )?;
            if root.launch_id != launch || root.unit_id != unit_id {
                return Err(Error::InvalidRequest("launch_root"));
            }
            root.managed()?;
            let existing: Option<(u32, String, String)> = transaction
                .query_row(
                    "SELECT pid,native_start,boot_id FROM launch_roots WHERE launch_id=?1",
                    [&launch],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            if let Some((pid, start, boot)) = existing {
                if (pid, start, boot) != (root.pid, root.native_start.clone(), root.boot_id.clone())
                {
                    return Err(Error::RevisionChanged);
                }
            } else {
                let restrictions =
                    serde_json::to_string(&(&root.capabilities, root.oneshot, root.read_only))?;
                transaction.execute(
                    "INSERT INTO launch_roots VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                    params![
                        launch,
                        unit_id,
                        root.pid,
                        root.native_start,
                        root.boot_id,
                        root.uid,
                        root.gid,
                        restrictions,
                        db(now)?
                    ],
                )?;
            }
            transaction.execute(
                "UPDATE unit_launches SET phase=CASE WHEN phase='released' THEN 'released' ELSE 'receipt' END,root_launch=?1 WHERE id=?1 AND (root_launch IS NOT ?1 OR phase NOT IN ('receipt','released'))",
                [&launch],
            )?;
            let changed = transaction.execute("UPDATE units SET pane=?1,phase='live',diagnostic=NULL,revision=revision+1 WHERE id=?2 AND launch_id=?3 AND closed IS NULL AND (pane IS NOT ?1 OR phase<>'live' OR diagnostic IS NOT NULL)",params![pane,unit_id,launch])?;
            if changed != 0 {
                event(&transaction, &unit_id, "live", now)?;
            }
        }
        Request::RetirePane { unit, launch, pane } => {
            super::move_hooks::require_available(&transaction, &unit)?;
            let saved = units(&transaction)?
                .into_iter()
                .find(|saved| {
                    saved.id == unit
                        && saved.launch_id == launch
                        && saved.closed.is_some()
                        && saved.phase == "closed"
                })
                .ok_or(Error::RevisionChanged)?;
            if let Some(current) = saved.pane {
                if current != pane {
                    return Err(Error::RevisionChanged);
                }
                transaction.execute(
                    "UPDATE units SET pane=NULL,revision=revision+1 WHERE id=?1",
                    [&unit],
                )?;
                event(&transaction, &unit, "terminal_retired", now)?;
            }
        }
        Request::Transition {
            unit,
            operation,
            phase,
            diagnostic,
        } => {
            let saved = units(&transaction)?
                .into_iter()
                .find(|row| row.id == unit && row.operation_id == operation && row.closed.is_none())
                .ok_or(Error::RevisionChanged)?;
            if !["stopped", "launch_unknown", "closed"].contains(&phase.as_str())
                && !(phase == "live" && saved.phase == "live")
            {
                return Err(Error::InvalidRequest("phase"));
            }
            if saved.phase == phase && saved.diagnostic == diagnostic {
                return Ok(Reply::Updated);
            }
            if matches!(phase.as_str(), "stopped" | "closed") {
                archive(&transaction, &saved, now)?;
            }
            if matches!(phase.as_str(), "stopped" | "closed") {
                transaction.execute("DELETE FROM unit_reservations WHERE unit_id=?1 AND NOT EXISTS(SELECT 1 FROM unit_jobs WHERE operation=?2 AND command='restart' AND phase<>'finished')",params![unit,operation])?;
            }
            transaction.execute(
                "UPDATE units SET phase=?1,diagnostic=?2,revision=revision+1,closed=?3 WHERE id=?4",
                params![
                    phase,
                    diagnostic,
                    if phase == "closed" {
                        Some(db(now)?)
                    } else {
                        None
                    },
                    unit
                ],
            )?;
            event(&transaction, &unit, &phase, now)?;
        }
        Request::Complete {
            unit,
            operation,
            command,
            result,
        } => {
            let saved = units(&transaction)?
                .into_iter()
                .find(|row| row.id == unit && row.operation_id == operation)
                .ok_or(Error::RevisionChanged)?;
            if !matches!(saved.phase.as_str(), "live" | "stopped" | "closed") {
                return Err(Error::RevisionChanged);
            }
            let completed: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM operations o JOIN unit_jobs j ON j.operation=o.id WHERE o.id=?1 AND o.phase='succeeded' AND o.outcome='confirmed' AND j.phase='finished')", [&operation], |row| row.get(0))?;
            if completed {
                return Ok(Reply::Updated);
            }
            if command == "restart" {
                crate::notifications::emit(
                    &transaction,
                    &crate::notifications::Event {
                        kind: "restarted".into(),
                        level: "quiet".into(),
                        unit: Some(saved.name.clone()),
                        title: format!("{} restarted", saved.name),
                        body: String::new(),
                        key: format!("restarted:{}:{}", saved.name, saved.launch_id),
                        data: serde_json::json!({"launch":saved.launch_id}),
                    },
                    now,
                )?;
            }
            transaction.execute("UPDATE operations SET phase='succeeded',outcome='confirmed',revision=revision+1,result=?1,updated_at=?2 WHERE id=?3",params![serde_json::json!({"command":command,"result":result}).to_string(),db(now)?,operation])?;
            transaction.execute(
                "UPDATE unit_jobs SET phase='finished' WHERE operation=?1",
                [&operation],
            )?;
            event(&transaction, &unit, &saved.phase, now)?;
        }
        Request::Conversation { .. }
        | Request::Capacity
        | Request::Session(_)
        | Request::Runner(_)
        | Request::Begin(_)
        | Request::VerificationRoots
        | Request::ReadStopEvidence { .. }
        | Request::Replay { .. }
        | Request::JobResult { .. }
        | Request::Read
        | Request::View => return Err(Error::InvalidRequest("request")),
    }
    transaction.execute(
        "UPDATE meta SET clock_floor=?1 WHERE singleton=1 AND clock_floor<?1",
        [db(now)?],
    )?;
    transaction.commit()?;
    Ok(Reply::Updated)
}

#[cfg(test)]
mod tests;
