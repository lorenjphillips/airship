use super::*;
use crate::units::{lineage, session_ops::child_key};

pub(super) fn admit(rows: &[Unit], request: &Begin) -> Result<()> {
    if let Some(launch) = &request.settled
        && !rows.iter().any(|unit| {
            unit.name == request.name
                && &unit.launch_id == launch
                && unit.phase == "stopped"
                && unit.closed.is_none()
        })
    {
        return Err(Error::RevisionChanged);
    }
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

#[derive(Default, Deserialize)]
#[serde(default)]
struct Progress {
    lane_notes: BTreeMap<String, LaneNotes>,
    failed_lanes: BTreeMap<String, String>,
}

pub(super) fn apply(
    connection: &mut Connection,
    operation: &str,
    reap: Option<&BTreeMap<String, LaneNotes>>,
    now: u64,
) -> Result<Reply> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let query = "SELECT j.unit,o.payload,o.result FROM unit_jobs j JOIN operations o ON o.id=j.operation WHERE j.operation=?1 AND j.command IN ('stop','close') AND j.phase NOT IN ('finished','cancelled')";
    let accepted = transaction.query_row(query, [operation], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<Vec<u8>>>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    });
    let (owner, accepted, saved) = accepted.optional()?.ok_or(Error::RevisionChanged)?;
    let accepted: Value = serde_json::from_slice(&accepted.unwrap_or_else(|| b"null".into()))?;
    let payload = serde_json::to_vec(&serde_json::json!({"cascade":operation}))?;
    let rows = open_units(&transaction)?;
    let Progress {
        lane_notes: mut notes,
        failed_lanes: mut kept,
    } = saved
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default();
    let orphan = "The pending operation has no active job. The lane and its workspace were kept.";
    let mut changed = false;
    let mut left = Vec::new();
    let command = if reap.is_some() { "close" } else { "stop" };
    let mut pending = BTreeSet::new();
    let mut blocked = false;
    let digest = hash(&payload);
    for lane in lineage::lanes(&rows, &owner) {
        if kept.contains_key(&lane.id) {
            continue;
        }
        if let Some(reap) = reap {
            if !reap.contains_key(&lane.id)
                || matches!(lane.phase.as_str(), "live" | "launch_unknown")
            {
                continue;
            }
        } else if lane.phase == "stopped" || !accepted["cascade"].is_null() {
            continue;
        }
        if reap.is_none() && accepted[1]["arguments"]["with_lanes"] != true {
            left.push(lane.name.clone());
            continue;
        }
        match super::super::move_hooks::admit(&transaction, &lane.name, now) {
            Err(Error::InvalidRequest("unit_moving")) => {
                blocked = true;
                continue;
            }
            result => result?,
        }
        let phase: Option<String> = transaction.query_row(
            "SELECT phase FROM unit_jobs WHERE operation=?1 AND unit=?2 AND phase NOT IN ('finished','cancelled')",
            params![lane.operation_id, lane.id], |row| row.get(0)
        ).optional()?;
        if phase.is_none() && !matches!(lane.phase.as_str(), "live" | "stopped" | "launch_unknown")
        {
            kept.insert(lane.id.clone(), orphan.into());
            changed = true;
            continue;
        }
        if let Some(phase) = phase {
            if phase == "accepted" {
                blocked = true;
            } else {
                pending.insert(lane.operation_id.clone());
            }
            continue;
        }
        let child = format!("op-{}", random_hex(16)?);
        let spec = serde_json::to_string(&lane.spec)?;
        let key = child_key(operation, &format!("{}:{}", lane.id, lane.revision));
        transaction.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) SELECT generation,?1,?2,issued_at,principal_key,?3,?4,?5,'running','unknown',1,?6,?7,?7,policy_revision FROM operations WHERE id=?8",params![child,key,digest,payload,command,serde_json::json!({"command":command,"result":null}).to_string(),db(now)?,operation])?;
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
        if let Some(note) = reap.and_then(|lanes| lanes.get(&lane.id)) {
            notes.insert(child, note.clone());
            changed = true;
        }
    }
    let mut diagnostics = BTreeMap::new();
    let mut lanes = BTreeSet::new();
    let mut reaped = BTreeMap::new();
    let mut statement = transaction.prepare(
        "SELECT o.id,j.unit,o.kind,coalesce(j.phase,'cancelled'),u.name,u.diagnostic
         FROM operations o LEFT JOIN unit_jobs j ON o.id=j.operation LEFT JOIN units u ON u.id=j.unit
         WHERE o.kind IN ('stop','close') AND o.payload_hash=?1
           AND (j.phase IS NULL OR j.phase IN ('finished','cancelled')
                OR (j.operation=u.operation_id AND (u.closed IS NULL OR j.command='close')))",
    )?;
    let mut children = statement.query([digest])?;
    while let Some(child) = children.next()? {
        let id: String = child.get(0)?;
        let phase: String = child.get(3)?;
        if phase == "cancelled" {
            if let Some(lane) = rows
                .iter()
                .find(|lane| lane.operation_id == id && lane.phase == "stop_intent")
                && !kept.contains_key(&lane.id)
            {
                kept.insert(lane.id.clone(), orphan.into());
                changed = true;
            }
            continue;
        }
        let kind: String = child.get(2)?;
        if kind == command {
            lanes.insert(child.get::<_, String>(4)?);
        }
        match phase.as_str() {
            "accepted" => blocked = true,
            "finished" if kind == "close" => {
                let unit: String = child.get(1)?;
                if let Some(reason) = child.get(5)? {
                    diagnostics.insert(unit.clone(), reason);
                }
                reaped.insert(unit, notes.get(&id).cloned());
            }
            "finished" => {}
            _ => {
                pending.insert(id);
            }
        }
    }
    drop(children);
    drop(statement);
    if changed {
        transaction.execute(
            "UPDATE operations SET result=json_set(coalesce(result,'{}'),'$.lane_notes',json(?1),'$.failed_lanes',json(?2)) WHERE id=?3",
            params![serde_json::to_string(&notes)?, serde_json::to_string(&kept)?, operation],
        )?;
    }
    kept.extend(diagnostics);
    let ids: Vec<_> = kept.keys().collect();
    let kept_units = select_units(
        &transaction,
        "id IN (SELECT value FROM json_each(?1))",
        [serde_json::to_string(&ids)?],
    )?;
    transaction.commit()?;
    Ok(Reply::Cascade {
        blocked,
        pending: pending.into_iter().collect(),
        lanes: lanes.into_iter().collect(),
        left,
        reaped,
        kept: kept_units
            .into_iter()
            .filter_map(|unit| kept.remove(&unit.id).map(|reason| (unit.name, reason)))
            .collect(),
    })
}
