use super::*;
use crate::operations::{hash, random_hex};
use crate::storage::{db, unsigned};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS move_records(id TEXT NOT NULL,role TEXT NOT NULL,state TEXT NOT NULL,revision INTEGER NOT NULL,payload TEXT NOT NULL,terminal INTEGER NOT NULL,updated_at INTEGER NOT NULL,PRIMARY KEY(id,role));
CREATE TABLE IF NOT EXISTS move_steps(move_id TEXT NOT NULL,role TEXT NOT NULL,phase TEXT NOT NULL,phase_epoch INTEGER NOT NULL,payload_hash TEXT NOT NULL,payload TEXT NOT NULL,PRIMARY KEY(move_id,role,phase,phase_epoch),FOREIGN KEY(move_id,role) REFERENCES move_records(id,role));
CREATE TABLE IF NOT EXISTS move_unit_leases(unit_id TEXT PRIMARY KEY REFERENCES units(id),move_id TEXT NOT NULL,launch_id TEXT NOT NULL,role TEXT NOT NULL,revision INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS move_reservations(move_id TEXT PRIMARY KEY,name TEXT NOT NULL UNIQUE,weight TEXT,expires_at INTEGER NOT NULL);
";

fn token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn frozen(proof: &FreezeProof, binding: &Binding) -> bool {
    proof.launch == binding.source_launch
        && token(&proof.process_identity)
        && proof.source_stopped_at > 0
        && proof.session_quiescent_at >= proof.source_stopped_at
}

fn same_driver(left: &Driver, right: &Driver) -> bool {
    left.host == right.host
        && left.operation == right.operation
        && left.service_generation == right.service_generation
        && left.epoch == right.epoch
}

fn validate_driver(driver: &Driver) -> Result<()> {
    if !token(&driver.host)
        || !token(&driver.operation)
        || !token(&driver.service_generation)
        || driver.epoch == 0
        || driver.epoch > i64::MAX as u64
    {
        return Err(Error::InvalidRequest("move_driver"));
    }
    Ok(())
}

pub(crate) fn read(connection: &Connection, id: &str, role: Role) -> Result<Record> {
    let payload: String = connection
        .query_row(
            "SELECT payload FROM move_records WHERE id=?1 AND role=?2",
            params![id, role.key()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    Ok(serde_json::from_str(&payload)?)
}

fn check_owner(record: &Record, driver: &Driver) -> Result<()> {
    validate_driver(driver)?;
    if !same_driver(&record.driver, driver) {
        return Err(Error::RevisionChanged);
    }
    Ok(())
}

fn check_revision(record: &Record, revision: u64) -> Result<()> {
    if record.revision != revision {
        return Err(Error::RevisionChanged);
    }
    Ok(())
}

fn renew(transaction: &Transaction<'_>, record: &mut Record, now: u64) -> Result<()> {
    if record.role == Role::Destination && !record.state.terminal() {
        record.expires = Some(now.saturating_add(7200));
        transaction.execute(
            "UPDATE move_reservations SET expires_at=?1 WHERE move_id=?2",
            params![db(now.saturating_add(7200))?, record.binding.id],
        )?;
    }
    Ok(())
}

fn event(
    transaction: &Transaction<'_>,
    record: &Record,
    phase: Option<Phase>,
    now: u64,
) -> Result<()> {
    let notification = match record.state {
        State::RolledBack => Some(("rolled_back", "normal")),
        State::Released if record.error.is_some() => Some(("release_pending", "normal")),
        State::Committed => Some(("moved", "quiet")),
        State::Frozen | State::Snapshotted | State::Committing if record.error.is_some() => {
            Some(("frozen", "urgent"))
        }
        _ => None,
    };
    if let Some((state, level)) = notification {
        crate::notifications::emit(
            transaction,
            &crate::notifications::Event {
                kind: "move".into(),
                level: level.into(),
                unit: Some(record.name.clone()),
                title: format!("{}: move {state}", record.name),
                body: record.error.clone().unwrap_or_default(),
                key: format!("move:{}:{state}", record.binding.id),
                data: serde_json::json!({"move_id":record.binding.id,"state":state}),
            },
            now,
        )?;
    }
    let payload = serde_json::json!({"move_id":record.binding.id,"role":record.role,
        "state":record.state,"phase":phase,"wait_reason":record.wait_reason});
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'move.changed',?2,?3,'public',?4,?5)",
        params![random_hex(16)?,record.binding.id,db(record.revision)?,payload.to_string(),db(now)?])?;
    Ok(())
}

pub(super) fn persist(
    transaction: &Transaction<'_>,
    record: &Record,
    phase: Option<Phase>,
    now: u64,
) -> Result<()> {
    let payload = serde_json::to_string(record)?;
    if payload.len() > 256 * 1024 {
        return Err(Error::InvalidRequest("move_record"));
    }
    transaction.execute("INSERT INTO move_records(id,role,state,revision,payload,terminal,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(id,role) DO UPDATE SET state=excluded.state,revision=excluded.revision,payload=excluded.payload,terminal=excluded.terminal,updated_at=excluded.updated_at",
        params![record.binding.id,record.role.key(),serde_json::to_string(&record.state)?,db(record.revision)?,payload,record.state.terminal(),db(now)?])?;
    event(transaction, record, phase, now)
}

fn create(transaction: &Transaction<'_>, request: Create, now: u64) -> Result<Record> {
    let upgrading: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM operations WHERE kind='host upgrade' AND outcome='unknown')",
        [],
        |row| row.get(0),
    )?;
    if upgrading {
        return Err(Error::StoreBusy);
    }
    validate_driver(&request.driver)?;
    let binding = &request.binding;
    for value in [
        &binding.id,
        &binding.unit,
        &binding.source,
        &binding.destination,
        &binding.source_generation,
        &binding.destination_generation,
        &binding.source_launch,
    ] {
        if !token(value) {
            return Err(Error::InvalidRequest("move_binding"));
        }
    }
    if !crate::units::valid_name(&request.destination_name) {
        return Err(Error::InvalidRequest("move_name"));
    }
    let (generation, host): (String, String) = transaction.query_row(
        "SELECT generation,host_identity FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let (expected_generation, expected_host) = match request.role {
        Role::Source => (&binding.source_generation, &binding.source),
        Role::Destination => (&binding.destination_generation, &binding.destination),
    };
    if &generation != expected_generation || &host != expected_host {
        return Err(Error::IdempotencyConflict("generation"));
    }
    let existing = read(transaction, &binding.id, request.role);
    match existing {
        Ok(record) => {
            let stored: String = transaction.query_row(
                "SELECT payload_hash FROM move_steps WHERE move_id=?1 AND role=?2 AND phase='create' AND phase_epoch=0",
                params![binding.id,request.role.key()], |row| row.get(0),
            )?;
            if stored != hash(&serde_json::to_vec(&request)?) {
                return Err(Error::IdempotencyConflict("move_create"));
            }
            return Ok(record);
        }
        Err(Error::NotFound) => {}
        Err(error) => return Err(error),
    }
    let count: u64 = transaction.query_row("SELECT count(*) FROM move_records", [], |row| {
        unsigned(row, 0)
    })?;
    if count >= 10000 {
        return Err(Error::StoreBusy);
    }
    match request.role {
        Role::Source => {
            crate::units::move_hooks::require_settled_delivery(transaction, &binding.unit)?;
            let revision = request
                .expected_unit_revision
                .ok_or(Error::InvalidRequest("unit_revision"))?;
            let leased: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM move_unit_leases WHERE unit_id=?1)",
                [&binding.unit],
                |row| row.get(0),
            )?;
            if leased {
                return Err(Error::InvalidRequest("unit_moving"));
            }
            let changed = transaction.execute("UPDATE units SET revision=revision+1 WHERE id=?1 AND launch_id=?2 AND revision=?3 AND phase='live' AND closed IS NULL",
                params![binding.unit,binding.source_launch,db(revision)?])?;
            if changed != 1 {
                return Err(Error::RevisionChanged);
            }
            transaction.execute(
                "INSERT INTO move_unit_leases VALUES(?1,?2,?3,'source',1)",
                params![binding.unit, binding.id, binding.source_launch],
            )?;
        }
        Role::Destination => {
            let exists: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM units WHERE name=?1 AND closed IS NULL AND NOT (id=?2 AND ?3=?4))",
                params![request.destination_name,binding.unit,binding.source,binding.destination],
                |row| row.get(0),
            )?;
            if exists {
                return Err(Error::InvalidRequest("unit_exists"));
            }
            let (used, heavy): (u64, u64) = transaction.query_row(
                "SELECT count(*),coalesce(sum(weight='heavy'),0) FROM (SELECT weight FROM unit_reservations UNION ALL SELECT weight FROM move_reservations WHERE expires_at>?1)", [db(now)?],
                |row| Ok((unsigned(row,0)?, unsigned(row,1)?)),
            )?;
            let own: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM unit_reservations WHERE unit_id=?1) AND ?2=?3",
                params![binding.unit, binding.source, binding.destination],
                |row| row.get(0),
            )?;
            let own_heavy: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM unit_reservations WHERE unit_id=?1 AND weight='heavy') AND ?2=?3", params![binding.unit,binding.source,binding.destination], |row| row.get(0))?;
            if used.saturating_sub(u64::from(own)) >= request.slots
                || (request.weight.as_deref() == Some("heavy")
                    && heavy.saturating_sub(u64::from(own_heavy)) >= request.heavy_slots)
            {
                return Err(Error::InvalidRequest("no_capacity"));
            }
            transaction.execute(
                "INSERT INTO move_reservations VALUES(?1,?2,?3,?4)",
                params![
                    binding.id,
                    request.destination_name,
                    request.weight,
                    db(now.saturating_add(7200))?
                ],
            )?;
        }
    }
    let mut driver = request.driver.clone();
    driver.beat = now;
    let name = if request.role == Role::Source {
        transaction.query_row(
            "SELECT name FROM units WHERE id=?1",
            [&binding.unit],
            |row| row.get(0),
        )?
    } else {
        request.destination_name.clone()
    };
    let mut record = Record {
        binding: request.binding.clone(),
        role: request.role,
        state: if request.role == Role::Source {
            State::Leased
        } else {
            State::Reserved
        },
        phase: Phase::Reserve,
        name,
        revision: 1,
        driver,
        spec: request.spec.clone(),
        report: request.report.clone(),
        freeze: None,
        manifest_sha256: None,
        fence: None,
        destination_launch: None,
        verified_launch: None,
        session_id: None,
        wait_reason: None,
        created: now,
        updated: now,
        expires: (request.role == Role::Destination).then_some(now.saturating_add(7200)),
        failed_phase: None,
        error: None,
        hint: None,
    };
    if record.role == Role::Source {
        crate::units::move_conversation::capture(transaction, &mut record, false)?;
    }
    persist(transaction, &record, Some(Phase::Reserve), now)?;
    transaction.execute(
        "INSERT INTO move_steps VALUES(?1,?2,'create',0,?3,?4)",
        params![
            binding.id,
            request.role.key(),
            hash(&serde_json::to_vec(&request)?),
            serde_json::to_string(&request)?
        ],
    )?;
    Ok(record)
}

fn phase_key(phase: Phase) -> Result<String> {
    Ok(serde_json::to_string(&phase)?)
}

fn attempt(connection: &Connection, key: &StepKey) -> Result<Option<Attempt>> {
    let payload: Option<String> = connection.query_row("SELECT payload FROM move_steps WHERE move_id=?1 AND role=?2 AND phase=?3 AND phase_epoch=?4",
        params![key.move_id,key.role.key(),phase_key(key.phase)?,db(key.phase_epoch)?], |row| row.get(0)).optional()?;
    payload
        .map(|payload| serde_json::from_str(&payload).map_err(Error::from))
        .transpose()
}

pub(crate) fn input_authorized(
    connection: &Connection,
    step: &Step,
    fence: &crate::observations::Fence,
) -> Result<bool> {
    let Some(saved) = attempt(connection, &step.key)? else {
        return Ok(false);
    };
    let record = read(connection, &step.key.move_id, step.key.role)?;
    let source = authoritative(connection, &step.key.move_id, Role::Source)?;
    let Evidence::GoPrepared {
        launch, session, ..
    } = &step.evidence
    else {
        return Ok(false);
    };
    let valid = match step.key.role {
        Role::Source => {
            record.state == State::Leased
                && record.spec["strategy"] == "handoff"
                && step.key.phase == Phase::Quiesce
                && launch == &record.binding.source_launch
                && step.to == State::Quiescing
        }
        Role::Destination => {
            record.state == State::Verified
                && step.key.phase == Phase::Go
                && record.verified_launch.as_ref() == Some(launch)
                && record.session_id.as_ref() == Some(session)
                && step.to == State::Live
                && source.state == State::Committing
                && record.fence.is_some()
                && record.fence == source.fence
        }
    };
    Ok(valid
        && saved.step == *step
        && saved.outcome == Outcome::Intended
        && record.revision == saved.record.revision
        && record.binding == source.binding
        && same_driver(&record.driver, &step.driver)
        && same_driver(&source.driver, &step.driver)
        && !super::rollback::quarantined(&record)
        && !super::rollback::quarantined(&source)
        && fence.unit == record.binding.unit
        && &fence.launch == launch
        && fence.session.as_ref() == Some(session)
        && crate::units::move_hooks::lease(connection, &fence.unit)?.as_deref()
            == Some(&step.key.move_id))
}

pub(crate) fn trust_authorized(
    connection: &Connection,
    trust: &crate::delivery::controls::MoveTrust,
    fence: &crate::observations::Fence,
) -> Result<bool> {
    let step = &trust.step();
    if step.key.role != Role::Destination
        || step.key.phase != Phase::Verify
        || step.to != State::Verified
    {
        return Ok(false);
    }
    let Some(saved) = attempt(connection, &step.key)? else {
        return Ok(false);
    };
    let record = read(connection, &step.key.move_id, Role::Destination)?;
    let source = authoritative(connection, &step.key.move_id, Role::Source)?;
    let directory = trust.directory.to_str().ok_or(Error::Refused)?;
    let created = record.report["created"].as_array().is_some_and(|entries| {
        entries.iter().any(|entry| {
            entry["kind"] == "workspace" && entry["path"] == directory && entry["created"] == true
        })
    });
    let current: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND session_id IS ?3 AND json_extract(spec,'$.cwd')=?4 AND phase='live' AND closed IS NULL)",params![fence.unit,fence.launch,fence.session,directory],|row|row.get(0))?;
    Ok(current
        && created
        && record.report["trust_dialog"] == true
        && record.report["workspace_created"] == true
        && record.state == State::Starting
        && source.state == State::Committing
        && record.destination_launch.as_ref() == Some(&fence.launch)
        && fence.launch != record.binding.source_launch
        && record.binding.unit == fence.unit
        && record.binding == source.binding
        && record.fence.is_some()
        && record.fence == source.fence
        && saved.step == *step
        && matches!(saved.outcome, Outcome::Intended | Outcome::Unknown)
        && record.revision == saved.record.revision
        && same_driver(&record.driver, &step.driver)
        && same_driver(&source.driver, &step.driver)
        && !super::rollback::quarantined(&record)
        && !super::rollback::quarantined(&source)
        && crate::units::move_hooks::lease(connection, &fence.unit)?.as_deref()
            == Some(&step.key.move_id))
}

pub(crate) fn record_trust_control(
    transaction: &Transaction<'_>,
    trust: &crate::delivery::controls::MoveTrust,
    receipt: &str,
    confirmed: bool,
    now: u64,
) -> Result<()> {
    let mut saved = attempt(transaction, &trust.key)?.ok_or(Error::Refused)?;
    let mut record = read(transaction, &trust.key.move_id, Role::Destination)?;
    let entries = record.report["created"]
        .as_array_mut()
        .ok_or(Error::Refused)?;
    let value = serde_json::json!({"kind":"trust","path":trust.directory,"via":"runtime_dialog","receipt":receipt,"outcome":if confirmed {"confirmed"} else {"unknown"},"cleanup":"runtime_owned"});
    if let Some(entry) = entries.iter_mut().find(|entry| entry["receipt"] == receipt) {
        *entry = value;
    } else {
        entries.push(value);
    }
    record.revision += 1;
    record.updated = now;
    persist(transaction, &record, Some(Phase::Verify), now)?;
    saved.record = record;
    save_attempt(transaction, &saved)
}

fn save_attempt(transaction: &Transaction<'_>, attempt: &Attempt) -> Result<()> {
    let key = &attempt.step.key;
    transaction.execute("INSERT INTO move_steps VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(move_id,role,phase,phase_epoch) DO UPDATE SET payload=excluded.payload",
        params![key.move_id,key.role.key(),phase_key(key.phase)?,db(key.phase_epoch)?,hash(&serde_json::to_vec(&attempt.step)?),serde_json::to_string(attempt)?])?;
    Ok(())
}

pub(crate) fn active(connection: &Connection) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM move_records WHERE terminal=0)",
        [],
        |row| row.get(0),
    )?)
}

pub(crate) fn authoritative(connection: &Connection, id: &str, role: Role) -> Result<Record> {
    match read(connection, id, role) {
        Ok(record) => Ok(record),
        Err(Error::NotFound) => {
            let local_role = if role == Role::Source {
                Role::Destination
            } else {
                Role::Source
            };
            let payload: String = connection.query_row("SELECT payload FROM move_steps WHERE move_id=?1 AND role=?2 AND phase='peer' ORDER BY phase_epoch DESC LIMIT 1", params![id,local_role.key()], |row| row.get(0)).optional()?.ok_or(Error::NotFound)?;
            Ok(serde_json::from_str(&payload)?)
        }
        Err(failure) => Err(failure),
    }
}

fn peer(transaction: &Transaction<'_>, incoming: Record, now: u64) -> Result<Record> {
    let local_role = if incoming.role == Role::Source {
        Role::Destination
    } else {
        Role::Source
    };
    let local = read(transaction, &incoming.binding.id, local_role)?;
    if local.binding != incoming.binding
        || !same_driver(&local.driver, &incoming.driver)
        || incoming.state.role() != incoming.role
        || incoming.revision == 0
        || local.manifest_sha256.as_ref().is_some_and(|digest| {
            incoming
                .manifest_sha256
                .as_ref()
                .is_some_and(|peer| peer != digest)
        })
    {
        return Err(Error::Refused);
    }
    let (generation, host): (String, String) = transaction.query_row(
        "SELECT generation,host_identity FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let expected = match incoming.role {
        Role::Source => (
            &incoming.binding.destination_generation,
            &incoming.binding.destination,
        ),
        Role::Destination => (
            &incoming.binding.source_generation,
            &incoming.binding.source,
        ),
    };
    if (&generation, &host) != expected {
        return Err(Error::Refused);
    }
    if let Ok(previous) = authoritative(transaction, &incoming.binding.id, incoming.role)
        && (previous.revision > incoming.revision
            || previous.revision == incoming.revision && previous != incoming)
    {
        return Err(Error::RevisionChanged);
    }
    let payload = serde_json::to_string(&incoming)?;
    transaction.execute(
        "DELETE FROM move_steps WHERE move_id=?1 AND role=?2 AND phase='peer' AND phase_epoch<?3",
        params![
            incoming.binding.id,
            local_role.key(),
            db(incoming.revision)?
        ],
    )?;
    transaction.execute(
        "INSERT OR IGNORE INTO move_steps VALUES(?1,?2,'peer',?3,?4,?5)",
        params![
            incoming.binding.id,
            local_role.key(),
            db(incoming.revision)?,
            hash(payload.as_bytes()),
            payload
        ],
    )?;
    super::rollback::observe(transaction, local, &incoming, now)?;
    Ok(incoming)
}

fn optional_record(connection: &Connection, id: &str, role: Role) -> Result<Option<Record>> {
    match authoritative(connection, id, role) {
        Ok(record) => Ok(Some(record)),
        Err(Error::NotFound) => Ok(None),
        Err(failure) => Err(failure),
    }
}

fn inspect(connection: &mut Connection, id: &str) -> Result<View> {
    let transaction = connection.transaction()?;
    let source = optional_record(&transaction, id, Role::Source)?;
    let destination = optional_record(&transaction, id, Role::Destination)?;
    if source.is_none() && destination.is_none() {
        return Err(Error::NotFound);
    }
    let mut attempts = Vec::new();
    let mut bytes = 0;
    {
        let mut statement = transaction.prepare("SELECT payload FROM move_steps WHERE move_id=?1 AND phase NOT IN ('create','peer') ORDER BY role,phase_epoch,phase LIMIT 1001")?;
        for payload in statement.query_map([id], |row| row.get::<_, String>(0))? {
            let payload = payload?;
            bytes += payload.len();
            if attempts.len() >= 1000 || bytes > 8 * 1024 * 1024 {
                return Err(Error::StoreBusy);
            }
            attempts.push(serde_json::from_str(&payload)?);
        }
    }
    let mut events = Vec::new();
    {
        let mut statement = transaction.prepare("SELECT payload,created_at,revision FROM (SELECT seq,payload,created_at,revision FROM events WHERE entity_id=?1 AND kind='move.changed' ORDER BY seq DESC LIMIT 1000) ORDER BY seq")?;
        for row in statement.query_map([id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                unsigned(row, 1)?,
                unsigned(row, 2)?,
            ))
        })? {
            let (payload, ts, revision) = row?;
            let payload: Value = serde_json::from_str(&payload)?;
            let role: Role = serde_json::from_value(payload["role"].clone())?;
            let record = if role == Role::Source {
                source.as_ref()
            } else {
                destination.as_ref()
            }
            .ok_or(Error::NotFound)?;
            events.push(MoveEvent {
                ts,
                revision,
                host: if role == Role::Source {
                    record.binding.source.clone()
                } else {
                    record.binding.destination.clone()
                },
                phase: serde_json::from_value(payload["phase"].clone())?,
                status: "info".into(),
                msg: payload["state"].as_str().unwrap_or_default().into(),
            });
        }
    }
    transaction.commit()?;
    Ok(View {
        source,
        destination,
        attempts,
        events,
    })
}

fn destination_proof(
    transaction: &Transaction<'_>,
    record: &Record,
    proof: &DestinationProof,
    abort: bool,
) -> Result<()> {
    if proof.binding != record.binding
        || record.manifest_sha256.as_ref() != Some(&proof.manifest_sha256)
        || proof.destination_revision == 0
    {
        return Err(Error::Refused);
    }
    let destination = authoritative(transaction, &record.binding.id, Role::Destination)?;
    if destination.binding != record.binding
        || destination.revision < proof.destination_revision
        || destination.manifest_sha256 != record.manifest_sha256
    {
        return Err(Error::Refused);
    }
    if abort {
        if !matches!(proof.state, State::Aborted | State::Expired)
            || destination.state != proof.state
            || !proof.process_stopped
        {
            return Err(Error::Refused);
        }
    } else if !matches!(
        proof.state,
        State::Verified | State::Live | State::Committed
    ) || !matches!(
        destination.state,
        State::Verified | State::Live | State::Committed
    ) {
        return Err(Error::Refused);
    }
    Ok(())
}

fn transition(transaction: &Transaction<'_>, record: &mut Record, step: &Step) -> Result<()> {
    if !record.state.permits(step.to) || step.to.role() != record.role {
        return Err(Error::InvalidRequest("move_transition"));
    }
    if matches!(
        step.to,
        State::Frozen | State::Snapshotted | State::Committing
    ) {
        crate::units::move_conversation::capture(transaction, record, true)?;
    }
    match (step.to, &step.evidence) {
        (State::Frozen, Evidence::Frozen(proof)) if frozen(proof, &record.binding) => {
            record.freeze = Some(proof.clone());
        }
        (State::Snapshotted | State::Staged, Evidence::Manifest { sha256, freeze })
            if digest(sha256) && frozen(freeze, &record.binding) =>
        {
            if step.to == State::Snapshotted && record.freeze.as_ref() != Some(freeze) {
                return Err(Error::Refused);
            }
            record.freeze = Some(freeze.clone());
            record.manifest_sha256 = Some(sha256.clone());
        }
        (
            State::Prepared,
            Evidence::Prepared {
                workspace_digest,
                created,
            },
        ) if digest(workspace_digest)
            && created.len() <= 10000
            && record.freeze.is_some()
            && record.manifest_sha256.is_some() => {}
        (State::Committing, Evidence::None) => {
            let manifest = record.manifest_sha256.clone().ok_or(Error::Refused)?;
            if record.freeze.is_none() {
                return Err(Error::Refused);
            }
            record.fence = Some(FenceProof {
                binding: record.binding.clone(),
                manifest_sha256: manifest,
                source_revision: record.revision + 1,
                driver_epoch: record.driver.epoch,
            });
        }
        (State::Starting, Evidence::Fence(proof)) => {
            let reserved: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM move_reservations WHERE move_id=?1 AND expires_at>?2)",
                params![record.binding.id, db(record.updated)?],
                |row| row.get(0),
            )?;
            if !reserved {
                return Err(Error::Refused);
            }
            let source = authoritative(transaction, &record.binding.id, Role::Source)?;
            if source.state != State::Committing
                || source.binding != record.binding
                || source.fence.as_ref() != Some(proof)
                || record.manifest_sha256.as_ref() != Some(&proof.manifest_sha256)
            {
                return Err(Error::Refused);
            }
            record.fence = Some(proof.clone());
            let launch = step
                .launch_id
                .as_ref()
                .filter(|id| token(id))
                .ok_or(Error::InvalidRequest("move_launch"))?;
            record.destination_launch = Some(launch.clone());
        }
        (
            State::Verified,
            Evidence::Verified {
                launch,
                session_id,
                receipt,
            },
        ) if token(launch)
            && record.destination_launch.as_ref() == Some(launch)
            && token(receipt)
            && record.fence.is_some()
            && session_id.as_ref().is_none_or(|id| token(id)) =>
        {
            let expected = record
                .spec
                .get("destination_session_id")
                .or_else(|| record.spec.get("session_id"))
                .and_then(Value::as_str);
            if expected.is_some() && expected != session_id.as_deref() {
                return Err(Error::Refused);
            }
            record.verified_launch = Some(launch.clone());
            record.session_id = session_id.clone();
        }
        (
            State::Live,
            Evidence::Continuation {
                launch,
                session,
                attempt: input_id,
                receipt,
                reason,
            },
        ) => {
            let saved = attempt(transaction, &step.key)?.ok_or(Error::Refused)?;
            let source = authoritative(transaction, &record.binding.id, Role::Source)?;
            let live = transaction.query_row(
    "SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND session_id=?3 AND phase='live' AND closed IS NULL)",
    params![record.binding.unit, launch, session], |row| row.get::<_, bool>(0))?;
            if record.role != Role::Destination
                || record.state != State::Verified
                || step.key.phase != Phase::Go
                || record.verified_launch.as_ref() != Some(launch)
                || record.session_id.as_ref() != Some(session)
                || source.state != State::Committing
                || source.binding != record.binding
                || source.fence.is_none()
                || source.fence != record.fence
                || !matches!(&saved.step.evidence, Evidence::GoPrepared { launch: original, session: id, .. } if original == launch && id == session)
                || !live
            {
                return Err(Error::Refused);
            }
            let input = crate::delivery::store::move_attempt(transaction, &step.key)?;
            if input.as_ref().map(|input| &input.id) != input_id.as_ref() {
                return Err(Error::Refused);
            }
            if let Some(receipt) = receipt {
                let native = transaction.query_row(
    "SELECT EXISTS(SELECT 1 FROM delivery_native_receipts WHERE attempt=?1 AND native_id=?2 AND session=?3)",
    params![input_id, receipt, session], |row| row.get::<_, bool>(0))?;
                if reason.is_some()
                    || !token(receipt)
                    || input.as_ref().is_none_or(|input| !input.confirmed)
                    || !native
                {
                    return Err(Error::Refused);
                }
            } else if reason
                .as_ref()
                .is_none_or(|reason| reason.is_empty() || reason.len() > 4096)
                || input
                    .as_ref()
                    .is_some_and(|input| input.confirmed || !input.receipt_closed)
            {
                return Err(Error::Refused);
            }
            record.report["continuation"] = serde_json::json!({"status":if receipt.is_some() {"delivered"} else if input.as_ref().is_some_and(|input| input.input_stage == Some(crate::delivery::InputStage::NotAttempted)) {"not_attempted"} else {"unknown"},"attempt":input_id,"receipt":receipt,"reason":reason});
        }
        (State::Live, Evidence::Delivered { attempt, receipt })
            if token(attempt) && token(receipt) => {}
        (State::Released, Evidence::Destination(proof)) => {
            destination_proof(transaction, record, proof, false)?
        }
        (State::RollingBack, Evidence::Destination(proof)) if record.state == State::Committing => {
            destination_proof(transaction, record, proof, true)?;
        }
        (State::RollingBack, Evidence::ForcedDestinationDown { host })
            if matches!(
                record.state,
                State::Frozen | State::Snapshotted | State::Committing
            ) && host == &record.binding.destination
                && record.binding.source != record.binding.destination =>
        {
            record.report["forced_dest_down"] = Value::String(host.clone());
            record.report["losing_copy"] = Value::String(host.clone());
            record.report["reconciliation"] = serde_json::json!({"status":"pending"});
        }
        (State::RollingBack, Evidence::None)
            if matches!(record.state, State::Frozen | State::Snapshotted) => {}
        (State::RolledBack, Evidence::Restored { launch, receipt })
            if token(launch) && token(receipt) => {}
        (
            State::Aborted,
            Evidence::Stopped {
                launch,
                process_identity,
            },
        ) if record.state == State::Starting
            && record.destination_launch.as_ref() == Some(launch)
            && token(launch)
            && token(process_identity) => {}
        (State::Aborted, Evidence::None) if record.state != State::Starting => {}
        (State::Expired, Evidence::None)
            if record
                .expires
                .is_some_and(|expires| expires <= record.updated) => {}
        (State::Quiescing, Evidence::Delivered { attempt, receipt })
            if token(attempt) && token(receipt) => {}
        (State::Quiescing | State::Cancelled | State::Committed, Evidence::None) => {}
        _ => return Err(Error::InvalidRequest("move_proof")),
    }
    if step.to == State::RollingBack
        && let Ok(destination) = authoritative(transaction, &record.binding.id, Role::Destination)
        && destination.failed_phase.is_some()
    {
        record.failed_phase = destination.failed_phase;
        record.error = destination.error;
        record.hint = destination.hint;
    }
    record.state = step.to;
    record.wait_reason = None;
    Ok(())
}

pub(crate) fn apply(connection: &mut Connection, request: Request, wall: u64) -> Result<Reply> {
    request.bytes()?;
    match request {
        Request::Active => return Ok(Reply::Active(active(connection)?)),
        Request::Carry { id } => {
            let source = read(connection, &id, Role::Source)?;
            let mut statement = connection.prepare("SELECT payload FROM runner_steps s WHERE unit=?1 AND revision=(SELECT max(revision) FROM runner_steps WHERE unit=s.unit AND key=s.key) LIMIT 1001")?;
            let steps = statement
                .query_map([&source.binding.unit], |row| row.get::<_, String>(0))?
                .map(|row| Ok(serde_json::from_str::<crate::units::steps::Step>(&row?)?))
                .collect::<Result<Vec<_>>>()?;
            if steps.len() > 1000 {
                return Err(Error::StoreBusy);
            }
            let decisions = storage::read_decisions(connection,std::time::Instant::now(),1024*1024)?.into_iter().filter(|decision| decision.status == "moving" && matches!(&decision.input.asker,crate::decisions::Asker::Unit { unit } if unit == &source.binding.unit)).map(|decision|serde_json::to_value(decision).map_err(Error::from)).collect::<Result<Vec<_>>>()?;
            return Ok(Reply::Carry { steps, decisions });
        }
        Request::Inspect { id } => return Ok(Reply::View(Box::new(inspect(connection, &id)?))),
        Request::Read { id, role } => {
            return Ok(Reply::Record(Box::new(authoritative(
                connection, &id, role,
            )?)));
        }
        Request::List { active_only } => {
            let mut statement = connection.prepare("SELECT payload FROM move_records WHERE (?1=0 OR terminal=0 OR json_extract(payload,'$.report.quarantined')=1) ORDER BY updated_at DESC,id,role LIMIT 1001")?;
            let mut records = Vec::new();
            let mut bytes = 0;
            for payload in statement.query_map([active_only], |row| row.get::<_, String>(0))? {
                let payload = payload?;
                bytes += payload.len();
                if records.len() >= 1000 || bytes > 8 * 1024 * 1024 {
                    return Err(Error::StoreBusy);
                }
                records.push(serde_json::from_str(&payload)?);
            }
            return Ok(Reply::Records(records));
        }
        _ => {}
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = storage::update_floor(&transaction, wall)?;
    let reply = match request {
        Request::DestinationTrust {
            id,
            driver,
            revision,
            created,
            workspace_created,
            runtime_dialog,
        } => {
            let mut record = read(&transaction, &id, Role::Destination)?;
            check_owner(&record, &driver)?;
            check_revision(&record, revision)?;
            let source = authoritative(&transaction, &id, Role::Source)?;
            check_owner(&source, &driver)?;
            if record.state != State::Reserved
                || !matches!(source.state, State::Leased | State::Quiescing)
                || source.binding != record.binding
                || created.len() > 2
                || (!workspace_created && (!created.is_empty() || runtime_dialog))
                || created.iter().any(|entry| {
                    !matches!(entry["kind"].as_str(), Some("trust" | "workspace"))
                        || !entry["path"].is_string()
                })
            {
                return Err(Error::Refused);
            }
            record.report["created"] = serde_json::json!(created);
            record.report["workspace_created"] = serde_json::json!(workspace_created);
            record.report["trust_prepared"] = serde_json::json!(true);
            record.report["trust_dialog"] = serde_json::json!(runtime_dialog);
            record.revision += 1;
            record.updated = now;
            persist(&transaction, &record, Some(Phase::Reserve), now)?;
            Reply::Record(Box::new(record))
        }
        Request::TransportFailure {
            id,
            driver,
            message,
            window,
        } => {
            let mut record = read(&transaction, &id, Role::Source)?;
            check_owner(&record, &driver)?;
            let since = record.report["transport"]["since"].as_u64().unwrap_or(now);
            let tries = record.report["transport"]["tries"]
                .as_u64()
                .unwrap_or(0)
                .saturating_add(1);
            record.report["transport"] = serde_json::json!({"since":since,"tries":tries,"next":now.saturating_add((1u64<<tries.min(5)).min(60)),"window":window});
            record.wait_reason = Some("waiting for the authenticated destination service".into());
            if now.saturating_sub(since) >= window {
                record.failed_phase = Some(record.phase);
                record.error = Some(message.chars().take(4096).collect());
                record.hint = Some(format!("airship move resume {}", record.binding.id));
            }
            record.revision += 1;
            record.updated = now;
            persist(&transaction, &record, None, now)?;
            Reply::Record(Box::new(record))
        }
        Request::SelfHeal {
            id,
            revision,
            stale_before,
        } => {
            let mut record = read(&transaction, &id, Role::Source)?;
            check_revision(&record, revision)?;
            if !matches!(record.state, State::Frozen | State::Snapshotted)
                || record.driver.beat > stale_before
            {
                return Err(Error::Refused);
            }
            let mut statement = transaction.prepare("SELECT payload FROM move_steps WHERE move_id=?1 AND role='source' AND phase NOT IN ('create','peer') AND json_extract(payload,'$.outcome') IN ('intended','unknown')")?;
            let pending = statement
                .query_map([&id], |row| row.get::<_, String>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            drop(statement);
            for payload in pending {
                let mut attempt: Attempt = serde_json::from_str(&payload)?;
                attempt.outcome = Outcome::Failed;
                attempt.failure = Some("source self-healed before the fence".into());
                attempt.receipt = Some(Evidence::None);
                save_attempt(&transaction, &attempt)?;
            }
            record.state = State::RollingBack;
            record.phase = Phase::Freeze;
            record.revision += 1;
            record.updated = now;
            record.failed_phase = Some(Phase::Freeze);
            record.error = Some("source self-healed before the fence".into());
            persist(&transaction, &record, Some(Phase::Freeze), now)?;
            Reply::Record(Box::new(record))
        }
        Request::ImportCarry {
            id,
            driver,
            steps,
            decisions,
        } => {
            let source = authoritative(&transaction, &id, Role::Source)?;
            let destination = read(&transaction, &id, Role::Destination)?;
            check_owner(&destination, &driver)?;
            if !matches!(destination.state, State::Staged | State::Prepared) {
                return Err(Error::Refused);
            }
            if source.binding.source != source.binding.destination {
                crate::units::move_hooks::import_move(&transaction, &source, &destination, now)?;
                crate::units::move_hooks::import_carry(
                    &transaction,
                    &source,
                    &steps,
                    &decisions,
                    now,
                )?;
            }
            Reply::Record(Box::new(destination))
        }
        Request::RunnerHold { unit, launch } => {
            let payload:Option<String> = transaction.query_row("SELECT payload FROM move_records WHERE role='destination' AND terminal=0 AND json_extract(payload,'$.binding.unit')=?1",[&unit],|row|row.get(0)).optional()?;
            if let Some(payload) = payload {
                let mut record: Record = serde_json::from_str(&payload)?;
                if record.destination_launch.as_deref() != Some(&launch) {
                    return Err(Error::RevisionChanged);
                }
                if matches!(record.state, State::Starting | State::Verified)
                    && record.report["runner_held_launch"] != launch
                {
                    record.report["runner_held_launch"] = serde_json::json!(launch);
                    record.report["runner_held_at"] = serde_json::json!(now);
                    record.revision += 1;
                    record.updated = now;
                    persist(&transaction, &record, Some(Phase::Verify), now)?;
                }
                Reply::Active(matches!(record.state, State::Live | State::Committed))
            } else {
                Reply::Active(true)
            }
        }
        Request::Peer(record) => Reply::Record(Box::new(peer(&transaction, *record, now)?)),
        Request::Reconcile { id } => Reply::Record(Box::new(super::rollback::reconcile(
            &transaction,
            &id,
            now,
        )?)),
        Request::Reconciled {
            id,
            role,
            salvage,
            stopped,
        } => Reply::Record(Box::new(super::rollback::complete(
            &transaction,
            &id,
            role,
            salvage,
            stopped,
            now,
        )?)),
        Request::Create(request) => Reply::Record(Box::new(create(&transaction, *request, now)?)),
        Request::UnitLaunch {
            id,
            driver,
            launch,
            rollback,
            spec,
        } => {
            let source = authoritative(&transaction, &id, Role::Source)?;
            check_owner(&source, &driver)?;
            let destination = match authoritative(&transaction, &id, Role::Destination) {
                Ok(destination) => Some(destination),
                Err(Error::NotFound) if rollback && super::rollback::forced(&source) => None,
                Err(failure) => return Err(failure),
            };
            let (name, allowed) = if rollback {
                (
                    &source.name,
                    source.state == State::RollingBack
                        && (source.fence.is_none()
                            || super::rollback::forced(&source)
                            || destination.as_ref().is_some_and(|destination| {
                                matches!(destination.state, State::Aborted | State::Expired)
                            })),
                )
            } else {
                let destination = destination.as_ref().ok_or(Error::NotFound)?;
                (
                    &destination.name,
                    !super::rollback::quarantined(destination)
                        && source.state == State::Committing
                        && destination.destination_launch.as_deref() == Some(&launch)
                        && (matches!(destination.state, State::Prepared | State::Starting)
                            || destination.state == State::Verified
                                && source.spec["command"] == true),
                )
            };
            if !allowed
                || spec.launch.prompt.is_some()
                || spec.launch.session_id
                    != if rollback {
                        source.spec["session_id"].as_str().map(String::from)
                    } else {
                        source
                            .spec
                            .get("destination_session_id")
                            .unwrap_or(&source.spec["session_id"])
                            .as_str()
                            .map(String::from)
                    }
            {
                return Err(Error::Refused);
            }
            if !rollback && source.binding.source != source.binding.destination {
                crate::units::move_hooks::import_move(
                    &transaction,
                    &source,
                    destination.as_ref().ok_or(Error::NotFound)?,
                    now,
                )?;
            }
            let (unit, launch) = crate::units::move_hooks::move_launch(
                &transaction,
                &source,
                name,
                &launch,
                &spec,
                rollback,
                now,
            )?;
            event(
                &transaction,
                &source,
                Some(if rollback {
                    Phase::Freeze
                } else {
                    Phase::Start
                }),
                now,
            )?;
            Reply::Launch {
                unit: Box::new(unit),
                launch: Box::new(launch),
            }
        }
        Request::Decisions {
            id,
            driver,
            restore,
        } => {
            let source = authoritative(&transaction, &id, Role::Source)?;
            check_owner(&source, &driver)?;
            crate::units::move_hooks::decisions(
                &transaction,
                &source.binding.unit,
                &source.binding.destination,
                restore,
                now,
            )?;
            event(&transaction, &source, Some(Phase::Freeze), now)?;
            Reply::Record(Box::new(source))
        }
        Request::Claim {
            id,
            role,
            expected_revision,
            mut driver,
            take_over,
        } => {
            validate_driver(&driver)?;
            let mut record = read(&transaction, &id, role)?;
            check_revision(&record, expected_revision)?;
            if record.state.terminal() {
                return Err(Error::Refused);
            }
            if !same_driver(&record.driver, &driver) {
                if !take_over || now.saturating_sub(record.driver.beat) < 120 {
                    return Err(Error::InvalidRequest("move_lease_held"));
                }
                if driver.epoch != record.driver.epoch.saturating_add(1) {
                    return Err(Error::RevisionChanged);
                }
            }
            driver.beat = now;
            record.driver = driver;
            record.updated = now;
            record.revision += 1;
            if role == Role::Destination {
                record.expires = Some(now.saturating_add(7200));
                transaction.execute(
                    "UPDATE move_reservations SET expires_at=?1 WHERE move_id=?2",
                    params![db(now.saturating_add(7200))?, id],
                )?;
            }
            persist(&transaction, &record, None, now)?;
            Reply::Record(Box::new(record))
        }
        Request::Wait {
            id,
            expected_revision,
            driver,
            reason,
        } => {
            if reason
                .as_ref()
                .is_some_and(|reason| reason.is_empty() || reason.len() > 4096)
            {
                return Err(Error::InvalidRequest("move_wait_reason"));
            }
            let mut record = read(&transaction, &id, Role::Source)?;
            check_owner(&record, &driver)?;
            check_revision(&record, expected_revision)?;
            if !matches!(record.state, State::Leased | State::Quiescing) {
                return Err(Error::Refused);
            }
            record.wait_reason = reason;
            record.phase = Phase::Quiesce;
            record.updated = now;
            record.revision += 1;
            record.driver.beat = now;
            persist(&transaction, &record, Some(Phase::Quiesce), now)?;
            Reply::Record(Box::new(record))
        }
        Request::Intent(step) => {
            let step = *step;
            if step.key.phase_epoch == 0 {
                return Err(Error::InvalidRequest("phase_epoch"));
            }
            let mut record = read(&transaction, &step.key.move_id, step.key.role)?;
            check_owner(&record, &step.driver)?;
            if super::rollback::quarantined(&record) {
                return Err(Error::Refused);
            }
            if let Some(existing) = attempt(&transaction, &step.key)? {
                if existing.step != step {
                    return Err(Error::IdempotencyConflict("move_step"));
                }
                Reply::Attempt {
                    attempt: Box::new(existing),
                    replay: true,
                }
            } else {
                check_revision(&record, step.expected_revision)?;
                if record.role == Role::Source {
                    let leased: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM move_unit_leases l JOIN units u ON u.id=l.unit_id WHERE l.move_id=?1 AND l.unit_id=?2 AND l.launch_id=?3 AND (u.launch_id=l.launch_id OR EXISTS(SELECT 1 FROM move_records d WHERE d.id=l.move_id AND d.role='destination' AND json_extract(d.payload,'$.destination_launch')=u.launch_id) OR EXISTS(SELECT 1 FROM move_records s WHERE s.id=l.move_id AND s.role='source' AND json_extract(s.payload,'$.state')='rolling_back')) AND u.closed IS NULL)",
                        params![record.binding.id,record.binding.unit,record.binding.source_launch],|row|row.get(0))?;
                    if !leased {
                        return Err(Error::RevisionChanged);
                    }
                }
                let busy: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM move_steps WHERE move_id=?1 AND role=?2 AND phase!='create' AND json_extract(payload,'$.outcome') IN ('intended','unknown'))",
                    params![step.key.move_id,step.key.role.key()], |row| row.get(0))?;
                if busy {
                    return Err(Error::InvalidRequest("move_effect_unresolved"));
                }
                if !record.state.permits(step.to) || step.to.role() != record.role {
                    return Err(Error::InvalidRequest("move_transition"));
                }
                if record.failed_phase.is_some()
                    && matches!(record.state, State::Leased | State::Quiescing)
                    && step.to != State::Cancelled
                {
                    return Err(Error::Refused);
                }
                if matches!(
                    step.to,
                    State::Starting | State::Released | State::RollingBack | State::Committing
                ) {
                    let mut projected = record.clone();
                    projected.updated = now;
                    transition(&transaction, &mut projected, &step)?;
                    if step.to == State::Starting {
                        record.destination_launch = projected.destination_launch;
                        record.fence = projected.fence;
                    }
                }
                record.revision += 1;
                record.phase = step.key.phase;
                record.updated = now;
                record.driver.beat = now;
                if step.to != State::Expired {
                    renew(&transaction, &mut record, now)?;
                }
                persist(&transaction, &record, Some(step.key.phase), now)?;
                let attempt = Attempt {
                    step,
                    outcome: Outcome::Intended,
                    record,
                    failure: None,
                    receipt: None,
                };
                save_attempt(&transaction, &attempt)?;
                Reply::Attempt {
                    attempt: Box::new(attempt),
                    replay: false,
                }
            }
        }
        Request::Resolve {
            key,
            driver,
            outcome,
            failure,
            evidence,
        } => {
            let evidence = *evidence;
            let mut record = read(&transaction, &key.move_id, key.role)?;
            check_owner(&record, &driver)?;
            if super::rollback::quarantined(&record) {
                return Err(Error::Refused);
            }
            if failure.as_ref().is_some_and(|failure| failure.len() > 4096)
                || outcome == Outcome::Intended
            {
                return Err(Error::InvalidRequest("move_outcome"));
            }
            let mut attempt = attempt(&transaction, &key)?.ok_or(Error::NotFound)?;
            let replay = matches!(attempt.outcome, Outcome::Completed | Outcome::Failed);
            if attempt.outcome == Outcome::Unknown
                && outcome == Outcome::Unknown
                && attempt.failure == failure
                && attempt.receipt.as_ref() == Some(&evidence)
            {
                return Ok(Reply::Attempt {
                    attempt: Box::new(attempt),
                    replay: true,
                });
            }
            if matches!(attempt.outcome, Outcome::Completed | Outcome::Failed) {
                if attempt.outcome != outcome
                    || attempt.failure != failure
                    || attempt.receipt.as_ref() != Some(&evidence)
                {
                    return Err(Error::IdempotencyConflict("move_outcome"));
                }
            } else {
                if attempt.record.state != record.state {
                    return Err(Error::RevisionChanged);
                }
                if outcome != Outcome::Unknown {
                    record.updated = now;
                }
                record.phase = key.phase;
                if outcome == Outcome::Completed {
                    let mut completed = attempt.step.clone();
                    completed.evidence = evidence.clone();
                    if matches!(
                        completed.to,
                        State::Starting | State::Released | State::RollingBack | State::Committing
                    ) && completed.evidence != attempt.step.evidence
                    {
                        return Err(Error::IdempotencyConflict("move_authority"));
                    }
                    transition(&transaction, &mut record, &completed)?;
                    if let Some(report) = record.report.as_object_mut() {
                        let _ = report.remove("transport");
                        let _ = report.remove("effect_outcome");
                    }
                    if !matches!(
                        record.state,
                        State::Cancelled
                            | State::RollingBack
                            | State::RolledBack
                            | State::Aborted
                            | State::Expired
                    ) {
                        record.failed_phase = None;
                        record.error = None;
                        record.hint = None;
                    }
                } else if outcome == Outcome::Failed || outcome == Outcome::Unknown {
                    record.failed_phase = Some(key.phase);
                    record.report["effect_outcome"] = serde_json::to_value(&outcome)?;
                    record.error = failure.clone();
                    record.hint = Some(
                        if outcome == Outcome::Failed
                            && matches!(record.state, State::Leased | State::Quiescing)
                        {
                            "Fix the reported error and start a new move".into()
                        } else {
                            format!("airship move resume {}", key.move_id)
                        },
                    );
                }
                record.revision += 1;
                record.driver.beat = now;
                if attempt.step.to != State::Expired {
                    renew(&transaction, &mut record, now)?;
                }
                if record.state.terminal() {
                    if record.state == State::Released {
                        crate::units::move_hooks::release_source(&transaction, &record, now)?;
                    }
                    transaction.execute(
                        "DELETE FROM move_unit_leases WHERE move_id=?1 AND role=?2",
                        params![key.move_id, key.role.key()],
                    )?;
                    if key.role == Role::Destination {
                        transaction.execute(
                            "DELETE FROM move_reservations WHERE move_id=?1",
                            [&key.move_id],
                        )?;
                    }
                }
                persist(&transaction, &record, Some(key.phase), now)?;
                attempt.record = record;
                attempt.outcome = outcome;
                attempt.failure = failure;
                attempt.receipt = Some(evidence);
                save_attempt(&transaction, &attempt)?;
            }
            Reply::Attempt {
                attempt: Box::new(attempt),
                replay,
            }
        }
        Request::Read { .. }
        | Request::List { .. }
        | Request::Active
        | Request::Inspect { .. }
        | Request::Carry { .. } => {
            return Err(Error::Closed);
        }
    };
    transaction.commit()?;
    Ok(reply)
}
