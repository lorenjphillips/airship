use super::*;

pub(super) fn create(transaction: &Transaction<'_>, request: Create, now: u64) -> Result<Record> {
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
        record.spec["display_title"] = crate::titles::export(transaction, &binding.unit)?;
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
