use super::{Record, Role, State, store};
use crate::storage::{Error, Result, db};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::json;

pub fn abandoned(beat: u64, now: u64, minutes: u64, elapsed: fn(u64, u64) -> u64) -> bool {
    elapsed(beat, now) >= minutes.saturating_mul(60)
}

pub fn ending(record: &Record) -> bool {
    record.role == Role::Destination
        && record.phase == super::Phase::Finalize
        && record.state != State::Live
        && !record.state.terminal()
}

pub fn ended_before_takeover(source: &Record, destination: &Record) -> bool {
    source.role == Role::Source
        && destination.role == Role::Destination
        && matches!(destination.state, State::Aborted | State::Expired)
        && source.binding == destination.binding
        && source.driver.host == destination.driver.host
        && source.driver.service_generation == destination.driver.service_generation
        && destination.driver.epoch.checked_add(1) == Some(source.driver.epoch)
}

pub fn forced(record: &Record) -> bool {
    record.report["forced_dest_down"].as_str() == Some(record.binding.destination.as_str())
        && record.binding.source != record.binding.destination
}

pub fn quarantined(record: &Record) -> bool {
    record.report["quarantined"] == true
}

pub fn pending(record: &Record) -> bool {
    record.role == Role::Source
        && forced(record)
        && record.state == State::RolledBack
        && record.report["reconciliation"]["status"] != "complete"
}

fn save(transaction: &Transaction<'_>, record: &mut Record, now: u64) -> Result<()> {
    record.revision += 1;
    record.updated = now;
    store::persist(transaction, record, None, now)
}

fn quarantine(transaction: &Transaction<'_>, record: &mut Record) -> Result<()> {
    record.report["quarantined"] = json!(true);
    transaction.execute(
        "INSERT INTO move_unit_leases(unit_id,move_id,launch_id,role,revision) SELECT id,?1,launch_id,?2,1 FROM units WHERE id=?3 AND closed IS NULL ON CONFLICT(unit_id) DO NOTHING",
        params![record.binding.id, record.role.key(), record.binding.unit],
    )?;
    let other: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM move_unit_leases WHERE unit_id=?1 AND move_id!=?2)",
        params![record.binding.unit, record.binding.id],
        |row| row.get(0),
    )?;
    if other {
        return Err(Error::RevisionChanged);
    }
    Ok(())
}

pub(super) fn observe(
    transaction: &Transaction<'_>,
    mut local: Record,
    incoming: &Record,
    now: u64,
) -> Result<()> {
    if local.role == Role::Destination
        && forced(incoming)
        && matches!(incoming.state, State::RollingBack | State::RolledBack)
        && !forced(&local)
    {
        local.report["forced_dest_down"] = json!(local.binding.destination);
        local.report["losing_copy"] = json!(local.binding.destination);
        local.report["reconciliation"] =
            json!({"status":"quarantined","observed_state":local.state});
        quarantine(transaction, &mut local)?;
        save(transaction, &mut local, now)?;
    } else if local.role == Role::Source
        && forced(&local)
        && forced(incoming)
        && quarantined(incoming)
        && local.report["reconciliation"]["status"] == "pending"
    {
        if matches!(
            incoming.state,
            State::Starting | State::Verified | State::Live | State::Committed
        ) || incoming.destination_launch.is_some()
            && !matches!(incoming.state, State::Aborted | State::Expired)
        {
            let id = format!("d-{}", crate::operations::random_hex(6)?);
            let question = format!(
                "{} runs on both {} (forced rollback) and {}. Keep which?",
                local.name, local.binding.source, local.binding.destination
            );
            let options = json!([
                format!("Keep {}", local.binding.source),
                format!("Keep {}", local.binding.destination)
            ]);
            let recommendation = format!("Keep {}", local.binding.source);
            transaction.execute(
                "INSERT INTO decisions(id,host,asker_key,asker_kind,asker,question,recommendation,options,context,status,revision,created_at,updated_at,delivery) VALUES(?1,?2,'core:moves','core',?3,?4,?5,?6,?7,'open',1,?8,?8,'poll')",
                params![id,local.binding.source,json!({"kind":"core","label":"moves"}).to_string(),question,recommendation,options.to_string(),format!("Move {}. Both workspaces are retained. The losing copy is salvaged before it is stopped.",local.binding.id),db(now)?],
            )?;
            transaction.execute(
                "INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'decision.created',?2,1,'public',?3,?4)",
                params![crate::operations::random_hex(16)?,id,json!({"status":"open","move_id":local.binding.id}).to_string(),db(now)?],
            )?;
            crate::notifications::emit(
                transaction,
                &crate::notifications::Event {
                    kind: crate::notifications::Kind::Decision,
                    unit: Some(local.name.clone()),
                    title: "Move reconciliation required".into(),
                    body: question,
                    key: format!("decision:{id}"),
                    data: json!({"id":id,"move_id":local.binding.id}),
                },
                now,
            )?;
            local.report["reconciliation"] = json!({"status":"decision","decision":id});
        } else {
            local.report["reconciliation"] =
                json!({"status":"complete","destination":"quarantined"});
        }
        save(transaction, &mut local, now)?;
    }
    Ok(())
}

pub(super) fn reconcile(transaction: &Transaction<'_>, id: &str, now: u64) -> Result<Record> {
    let mut record = store::read(transaction, id, Role::Source)?;
    if !forced(&record) || record.state != State::RolledBack {
        return Err(Error::Refused);
    }
    if record.report["reconciliation"]["status"] == "decision" {
        let decision = record.report["reconciliation"]["decision"]
            .as_str()
            .ok_or(Error::Refused)?;
        let answer: Option<String> = transaction.query_row(
            "SELECT answer FROM decisions WHERE id=?1 AND status IN ('answered','resolved') AND answered_at IS NOT NULL",
            [decision], |row| row.get(0),
        ).optional()?.flatten();
        if let Some(answer) = answer {
            let winner = if answer == format!("Keep {}", record.binding.source) {
                record.binding.source.clone()
            } else if answer == format!("Keep {}", record.binding.destination) {
                record.binding.destination.clone()
            } else {
                return Err(Error::Refused);
            };
            record.report["reconciliation"]["winner"] = json!(winner);
            record.report["reconciliation"]["status"] = json!("resolving");
            record.report["losing_copy"] = json!(if winner == record.binding.source {
                &record.binding.destination
            } else {
                &record.binding.source
            });
            if winner != record.binding.source {
                quarantine(transaction, &mut record)?;
            }
            save(transaction, &mut record, now)?;
        }
    }
    Ok(record)
}

pub(super) fn complete(
    transaction: &Transaction<'_>,
    id: &str,
    role: Role,
    salvage: Option<String>,
    stopped: bool,
    now: u64,
) -> Result<Record> {
    let mut record = store::read(transaction, id, role)?;
    let source = store::authoritative(transaction, id, Role::Source)?;
    if !forced(&source) || source.state != State::RolledBack {
        return Err(Error::Refused);
    }
    let winner = source.report["reconciliation"]["winner"]
        .as_str()
        .ok_or(Error::Refused)?;
    if winner != source.binding.source && winner != source.binding.destination {
        return Err(Error::Refused);
    }
    let local_host = if role == Role::Source {
        &source.binding.source
    } else {
        &source.binding.destination
    };
    if local_host != winner {
        if !quarantined(&record) || !stopped || salvage.as_ref().is_none_or(|path| path.is_empty())
        {
            return Err(Error::Refused);
        }
        record.report["reconciliation"]["salvage"] = json!(salvage);
        record.report["reconciliation"]["stopped"] = json!(true);
        record.report["reconciliation"]["status"] = json!(if role == Role::Source {
            "resolving"
        } else {
            "complete"
        });
    } else {
        let loser = store::authoritative(
            transaction,
            id,
            if role == Role::Source {
                Role::Destination
            } else {
                Role::Source
            },
        )?;
        if loser.report["reconciliation"]["stopped"] != true
            || !loser.report["reconciliation"]["salvage"].is_string()
        {
            return Err(Error::Refused);
        }
        record.report["quarantined"] = json!(false);
        record.report["reconciliation"]["status"] = json!("complete");
        transaction.execute(
            "DELETE FROM move_unit_leases WHERE move_id=?1 AND unit_id=?2",
            params![id, record.binding.unit],
        )?;
    }
    if role == Role::Destination {
        record.report["reconciliation"]["winner"] = json!(winner);
    } else if winner != local_host {
        let destination = store::authoritative(transaction, id, Role::Destination)?;
        if destination.report["reconciliation"]["status"] == "complete" {
            record.report["reconciliation"]["status"] = json!("complete");
        }
    }
    if record.report["reconciliation"]["status"] == "complete"
        && role == Role::Source
        && let Some(decision) = record.report["reconciliation"]["decision"].as_str()
    {
        transaction.execute("UPDATE decisions SET status='resolved',revision=revision+1,updated_at=?2 WHERE id=?1 AND status='answered'",params![decision,db(now)?])?;
    }
    if record != store::read(transaction, id, role)? {
        save(transaction, &mut record, now)?;
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sleeping_through_the_self_heal_window_does_not_abandon_a_move() {
        fn slept_an_hour(since: u64, now: u64) -> u64 {
            now.saturating_sub(since).saturating_sub(3600)
        }
        assert!(!abandoned(1000, 1000 + 3600, 30, slept_an_hour));
        assert!(!abandoned(1000, 1000 + 3600 + 1799, 30, slept_an_hour));
        assert!(abandoned(1000, 1000 + 3600 + 1800, 30, slept_an_hour));
        assert!(abandoned(1000, 1000 + 1800, 30, u64::abs_diff));
    }
}
