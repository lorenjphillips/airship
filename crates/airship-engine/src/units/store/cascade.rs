use super::*;
use crate::units::{lineage, session_ops::child_key};

pub(super) fn admit(rows: &[Unit], request: &Begin) -> Result<()> {
    let parent = request.spec.as_ref().and_then(|spec| spec.parent.as_ref());
    let stopping = |unit: &Unit| matches!(&*unit.phase, "stop_intent" | "stopped" | "closed");
    if request.command == "start"
        && rows
            .iter()
            .any(|unit| Some(&unit.id) == parent && stopping(unit))
    {
        return Err(Error::InvalidRequest("owner_stopping"));
    }
    let stops = matches!(request.command.as_str(), "stop" | "close") && !request.dry_run;
    if stops
        && request.payload["arguments"]["with_lanes"] != true
        && let Some(unit) = rows
            .iter()
            .find(|unit| unit.name == request.name && unit.closed.is_none())
        && !lineage::running(rows, &unit.id).is_empty()
    {
        return Err(Error::InvalidRequest("lanes_running"));
    }
    Ok(())
}

pub(super) fn apply(
    connection: &mut Connection,
    operation: &str,
    reap: &[String],
    now: u64,
) -> Result<Reply> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let query = "SELECT unit FROM unit_jobs WHERE operation=?1 AND command IN ('stop','close') AND phase NOT IN ('finished','cancelled')";
    let owner = transaction.query_row(query, [operation], |row| row.get::<_, String>(0));
    let owner = owner.optional()?.ok_or(Error::RevisionChanged)?;
    let payload = serde_json::to_vec(&serde_json::json!({"cascade":operation}))?;
    let rows = units(&transaction)?;
    let (command, targets) = if reap.is_empty() {
        ("stop", lineage::running(&rows, &owner))
    } else {
        let mut lanes = lineage::lanes(&rows, &owner);
        lanes.retain(|lane| lane.phase != "live" && reap.contains(&lane.id));
        ("close", lanes)
    };
    let mut pending = Vec::new();
    for lane in targets {
        let query = "SELECT EXISTS(SELECT 1 FROM unit_jobs WHERE operation=?1 AND phase NOT IN ('finished','cancelled'))";
        let busy: bool = transaction.query_row(query, [&lane.operation_id], |row| row.get(0))?;
        if busy
            || !matches!(lane.phase.as_str(), "live" | "stopped" | "launch_unknown")
            || super::super::move_hooks::admit(&transaction, &lane.name, now).is_err()
        {
            pending.push(lane.operation_id.clone());
            continue;
        }
        let child = format!("op-{}", random_hex(16)?);
        let spec = serde_json::to_string(&lane.spec)?;
        let key = child_key(operation, &format!("{}:{}", lane.id, lane.revision));
        transaction.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) SELECT generation,?1,?2,issued_at,principal_key,?3,?4,?5,'running','unknown',1,?6,?7,?7,policy_revision FROM operations WHERE id=?8",params![child,key,hash(&payload),payload,command,serde_json::json!({"command":command,"result":null}).to_string(),db(now)?,operation])?;
        transaction.execute(
            "INSERT INTO unit_jobs VALUES(?1,?2,?3,?4,?5,'ready')",
            params![child, lane.id, command, lane.launch_id, spec],
        )?;
        transaction.execute(
            "INSERT INTO unit_job_origins VALUES(?1,?2,?3)",
            params![child, lane.phase, lane.operation_id],
        )?;
        transaction.execute("UPDATE units SET phase='stop_intent',revision=revision+1,operation_id=?1,diagnostic=NULL WHERE id=?2",params![child,lane.id])?;
        event(&transaction, &lane.id, "stop_intent", now)?;
        pending.push(child);
    }
    let mut statement = transaction.prepare("SELECT DISTINCT u.name FROM unit_jobs j JOIN operations o ON o.id=j.operation JOIN units u ON u.id=j.unit WHERE o.payload=?1 AND j.command=?2 ORDER BY u.name")?;
    let lanes = statement
        .query_map(params![payload, command], |row| row.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    drop(statement);
    transaction.commit()?;
    Ok(Reply::Cascade { pending, lanes })
}
