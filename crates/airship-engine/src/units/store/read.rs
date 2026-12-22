use super::*;

pub(crate) fn units(connection: &Connection) -> Result<Vec<Unit>> {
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
    let mut statement = connection.prepare("SELECT operation,unit,command,launch,spec,phase,CASE WHEN command IN ('stop','close') AND phase NOT IN ('finished','cancelled') THEN COALESCE((SELECT json_extract(CAST(o.payload AS TEXT),'$[1].arguments.with_lanes') FROM operations o WHERE o.id=operation),0) ELSE 0 END FROM unit_jobs ORDER BY operation LIMIT 10001")?;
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
            row.get::<_, bool>(6)?,
        ))
    })? {
        let (operation, unit, command, launch, spec, phase, with_lanes) = row?;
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
            with_lanes,
        });
    }
    Ok(Snapshot {
        jobs,
        units: units(connection)?,
        launches,
        history,
    })
}

pub(crate) fn history(connection: &Connection, limit: u32) -> Result<Vec<History>> {
    let mut statement = connection.prepare("SELECT id,host,name,role,runtime,cwd,session_id,started,closed,model,tags,unit_id,launch_id FROM unit_history ORDER BY closed DESC,id DESC LIMIT ?1")?;
    let mut history = Vec::new();
    let mut history_bytes = 0;
    let mut delivery_states = std::collections::BTreeMap::new();
    for row in statement.query_map([limit], |row| Ok(History {unit_id:row.get(11)?,launch_id:row.get(12)?,record:serde_json::json!({"id":row.get::<_,String>(0)?,"host":row.get::<_,String>(1)?,"name":row.get::<_,String>(2)?,"role":row.get::<_,String>(3)?,"runtime":row.get::<_,String>(4)?,"cwd":row.get::<_,String>(5)?,"session_id":row.get::<_,Option<String>>(6)?,"started":unsigned(row,7)?,"closed":unsigned(row,8)?,"model":row.get::<_,Option<String>>(9)?,"tags":serde_json::from_str::<Value>(&row.get::<_,String>(10)?).map_err(|error| rusqlite::Error::FromSqlConversionFailure(10,rusqlite::types::Type::Text,Box::new(error)))?,"exit":null,"last_line":"","origin":"launched","moved_to":null,"move_id":null,"adopted_as":null,"resumable":true})}))? { let mut row=row?;
        let spec: Option<String> = connection.query_row("SELECT spec FROM unit_launch_specs WHERE launch=?1",[&row.launch_id],|saved|saved.get(0)).optional()?;
        if let Some(spec) = spec {
            let spec: Spec = serde_json::from_str(&spec)?;
            row.record["owns_worktree"] = serde_json::json!(super::super::worktree::owned_path(&spec).is_some());
            row.record["model"] = serde_json::json!(spec.model);
            row.record["effort"] = serde_json::json!(spec.effort);
            row.record["permissions"] = serde_json::json!({"mode":spec.permissions});
            if let Value::Object(inputs) = serde_json::to_value(&spec.inputs)? {
                for (key,value) in inputs { row.record[key] = value; }
            }
        }
        let imported: Option<String> = connection.query_row("SELECT payload FROM unit_history_details WHERE launch=?1",[&row.launch_id],|saved|saved.get(0)).optional()?;
        if let Some(imported) = imported { row.record = serde_json::from_str(&imported)?; }
        if let Some(session) = row.record["session_id"].as_str() {
            let key = format!("session:{session}");
            crate::titles::decorate(connection, &row.unit_id, &key, &mut row.record)?;
        }
        row.record["unit_id"] = serde_json::json!(row.unit_id);
        row.record["launch_id"] = serde_json::json!(row.launch_id);
        let unsettled = if let Some(value) = delivery_states.get(&row.unit_id) { *value } else {
            let value = super::super::move_hooks::unsettled_delivery(connection, &row.unit_id)?;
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

pub(super) fn verification_roots(
    connection: &Connection,
) -> Result<Vec<crate::identity::ManagedRoot>> {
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
            serde_json::from_str::<Vec<super::super::launch::SavedStopMember>>(&payload)?,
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
    current.extend(super::super::steps::verification_roots(connection)?);
    Ok(current)
}
