use super::*;

pub(super) const SAVED_SPEC_BYTES: usize = 64 * 1024 * 1024;

pub(super) fn answer(connection: &mut Connection, request: &Request) -> Result<Option<Reply>> {
    Ok(Some(match request {
        Request::VerificationRoots(query) => {
            Reply::VerificationRoots(verification_roots(connection, query)?)
        }
        Request::LaneActivity(owner) => Reply::LaneActivity(activity::read(connection, owner)?),
        Request::Locations(query) => match query {
            LocationQuery::Projects => Reply::Projects(locations::projects(connection)?),
            LocationQuery::MoveFolders(first) => {
                Reply::MoveFolders(locations::folders(connection, first)?)
            }
            LocationQuery::CheckpointHomes { adapters, home } => {
                Reply::CheckpointHomes(locations::homes(connection, adapters, home.as_deref())?)
            }
        },
        Request::Select(query) => Reply::Selected(select(connection, query)?),
        Request::Read => Reply::Snapshot(std::sync::Arc::new(snapshot(connection)?)),
        Request::Launch { unit, launch: id } => {
            let transaction = connection.transaction()?;
            let launch = launch(&transaction, unit, id)?;
            let other_owner = launch.is_none()
                && transaction.query_row(
                    "SELECT EXISTS(SELECT 1 FROM unit_launches WHERE id=?1 AND unit_id<>?2)",
                    params![id, unit],
                    |row| row.get(0),
                )?;
            let record = LaunchRecord {
                unit: select_units(&transaction, "id=?1", [unit])?.pop(),
                launch,
                other_owner,
            };
            transaction.commit()?;
            Reply::Launch(Box::new(record))
        }
        Request::PendingJobs => Reply::PendingJobs(connection.query_row(
            "SELECT count(*) FROM unit_jobs WHERE phase<>'finished'",
            [],
            |row| unsigned(row, 0),
        )?),
        Request::JobHistory { operation } => job_history(connection.transaction()?, operation)?,
        Request::History(key) => Reply::History(history(connection, 1000, true, key.as_deref())?),
        _ => return Ok(None),
    }))
}

pub(super) fn accepted_unit(connection: &Connection, operation: &str) -> Result<Option<Unit>> {
    Ok(select_units(connection,
        "id IN (SELECT unit FROM unit_jobs WHERE operation=?1 UNION ALL
                SELECT id FROM (SELECT id FROM units WHERE operation_id=?1 ORDER BY name,id LIMIT 1))",
        [operation])?.into_iter().next())
}

pub(super) fn complete(operation_id: String, result: &str) -> Result<Reply> {
    let stored: Value = serde_json::from_str(result)?;
    Ok(Reply::Complete {
        operation_id,
        result: stored["result"].clone(),
    })
}

pub(super) fn job_result(connection: &Connection, operation: String) -> Result<Reply> {
    let phase: Option<String> = connection
        .query_row(
            "SELECT phase FROM unit_jobs WHERE operation=?1",
            [&operation],
            |row| row.get(0),
        )
        .optional()?;
    match phase.as_deref() {
        Some("cancelled") => Ok(Reply::JobCancelled),
        Some("finished") => {
            let result: String = connection.query_row(
                "SELECT result FROM operations WHERE id=?1 AND phase='succeeded'",
                [&operation],
                |row| row.get(0),
            )?;
            complete(operation, &result)
        }
        _ => Ok(Reply::Missing),
    }
}

fn job_history(transaction: Transaction<'_>, operation: &str) -> Result<Reply> {
    let query = "WITH current AS (
        SELECT u.* FROM units u JOIN unit_jobs j ON u.operation_id=j.operation AND u.id=j.unit
        WHERE j.operation=?1 AND j.phase='stopping' AND
            ((j.command='stop' AND u.phase='stopped') OR (j.command='close' AND u.phase='closed'))
    )
    SELECT h.id,h.host,h.name,h.role,h.runtime,h.cwd,h.session_id,h.started,h.closed,h.model,h.tags,h.unit_id,h.launch_id
    FROM current u JOIN unit_history h ON h.unit_id=u.id AND h.launch_id=u.launch_id
    UNION ALL
    SELECT NULL,host,name,json_extract(spec,'$.role'),json_extract(spec,'$.runtime'),json_extract(spec,'$.cwd'),
           session_id,started,closed,json_extract(spec,'$.model'),json_extract(spec,'$.tags'),id,launch_id
    FROM current u WHERE NOT EXISTS (SELECT 1 FROM unit_history h WHERE h.unit_id=u.id AND h.launch_id=u.launch_id)";
    let row = history_rows(&transaction, query, [operation])?
        .pop()
        .ok_or(Error::RevisionChanged)?;
    Ok(Reply::JobHistory(row.record))
}

fn latest_by(field: &str, filter: &str) -> String {
    let key = format!("json_extract(spec,'$.{field}')");
    let rows = format!("FROM units WHERE json_valid(spec) {filter}");
    format!(
        "WITH RECURSIVE keys(k) AS (
        SELECT (SELECT {key} {rows} AND {key} IS NOT NULL ORDER BY {key} LIMIT 1)
        UNION ALL SELECT (SELECT {key} {rows} AND {key}>k ORDER BY {key} LIMIT 1)
        FROM keys WHERE k IS NOT NULL LIMIT 10001)
        SELECT (SELECT id {rows} AND {key}=k ORDER BY started DESC,name,id LIMIT 1) FROM keys"
    )
}

pub(super) fn select(connection: &Connection, query: &Selection) -> Result<Vec<Unit>> {
    match query {
        Selection::Ids(ids) => select_units(connection, "id IN (SELECT value FROM json_each(?1))", [serde_json::to_string(ids)?]),
        Selection::ClosedOwner(id) => select_units(connection,
            "id=?1 AND closed IS NOT NULL AND NOT EXISTS(
                SELECT 1 FROM move_unit_leases WHERE unit_id=?1)", [id]),
        Selection::ClosedLane(key) => select_units(connection,
            "id IN (SELECT id FROM units WHERE id=?1 UNION ALL
                SELECT id FROM (SELECT id FROM units WHERE name=?1 AND closed IS NOT NULL
                AND json_valid(spec) AND json_extract(spec,'$.role')='lane' AND coalesce(diagnostic,'') NOT GLOB 'moved to *'
                ORDER BY closed DESC,id DESC LIMIT 1))
             AND closed IS NOT NULL AND json_extract(spec,'$.role')='lane'
             AND coalesce(diagnostic,'') NOT GLOB 'moved to *'", [key]),
        Selection::PreviousPanes(name) => select_units(connection,
            "id IN (SELECT id FROM units INDEXED BY units_closed_panes WHERE name=?1 AND closed IS NOT NULL AND pane IS NOT NULL
                    UNION ALL SELECT id FROM (SELECT id FROM units WHERE name=?1 AND closed IS NOT NULL LIMIT 1))", [name]),
        Selection::Worktree(path) => select_units(connection,
            "id=(SELECT id FROM units WHERE json_valid(spec) AND
                 coalesce(json_extract(spec,'$.worktree.path'),json_extract(spec,'$.runner.specification.worktree.path'))=?1
                 ORDER BY closed IS NULL DESC,closed DESC,name,id LIMIT 1)", [path]),
        Selection::Workspaces => select_units(connection, &format!(
            "id IN (SELECT id FROM units WHERE closed IS NULL UNION ALL SELECT * FROM ({}) UNION ALL SELECT * FROM ({}))",
            latest_by("cwd", ""),latest_by("launch.cwd", "")), []),
        Selection::Aliases => select_units(connection,
            "id IN (SELECT unit FROM unit_session_state WHERE json_valid(payload) AND json_extract(payload,'$.alias_launches') <> '{}')", []),
        Selection::Fetches { owners, framework, role, until } => select_units(connection,
            "id IN (SELECT units.id FROM json_each(?1) AS owner CROSS JOIN units INDEXED BY units_owner_fetches
             WHERE closed IS NOT NULL AND json_valid(spec) AND json_extract(spec,'$.role')='lane'
             AND json_extract(spec,'$.worktree.detach')=1 AND json_extract(spec,'$.runner.failure') IS NULL
             AND json_extract(spec,'$.runner.specification.base')=json_extract(spec,'$.worktree.base')
             AND json_extract(spec,'$.worktree.default_fetch_started')<=started
             AND json_extract(spec,'$.parent')=owner.key
             AND json_extract(spec,'$.runner.specification.framework')=?2
             AND json_extract(spec,'$.worktree.common_identity')=json_extract(owner.value,'$.common_identity')
             AND json_extract(spec,'$.runner.specification.role')=?4
             AND json_extract(spec,'$.worktree.default_fetch_started') BETWEEN json_extract(owner.value,'$.since') AND ?3)",
             params![serde_json::to_string(owners)?,framework,db(*until)?,role]),
        Selection::Branches { since, known, limit } => select_units(connection,
            "id IN (SELECT id FROM units WHERE closed IS NULL
               UNION ALL SELECT value FROM json_each(?2)
               UNION ALL SELECT id FROM (
                 SELECT id FROM (
                   SELECT id,closed,name,row_number() OVER (PARTITION BY name ORDER BY closed DESC,id) AS rank
                   FROM (SELECT id AS parent FROM units INDEXED BY units_active_name WHERE closed IS NULL) owners
                   CROSS JOIN units INDEXED BY units_owner_branches
                   WHERE closed>?1 AND json_valid(spec) AND json_extract(spec,'$.role')='lane'
                   AND (json_extract(spec,'$.worktree') IS NOT NULL OR json_type(spec,'$.runner.specification.worktree.branch')='text')
                   AND coalesce(json_extract(spec,'$.worktree.detach'),0)=0
                   AND json_extract(spec,'$.parent')=+owners.parent
                   AND name NOT IN (SELECT name FROM units INDEXED BY units_active_name WHERE closed IS NULL)
                 ) WHERE rank=1 ORDER BY closed DESC,name,id LIMIT ?3))",
             params![db(*since)?,serde_json::to_string(known)?,limit]),
    }
}

pub(crate) fn open_units(connection: &Connection) -> Result<Vec<Unit>> {
    select_units(connection, "closed IS NULL", [])
}

pub(crate) fn select_units(
    connection: &Connection,
    filter: &str,
    args: impl rusqlite::Params,
) -> Result<Vec<Unit>> {
    let mut statement = connection.prepare(&format!("SELECT id,name,host,spec,launch_id,session_id,pane,phase,diagnostic,revision,started,closed,operation_id,coalesce((SELECT revision FROM unit_conversation_generations WHERE unit=units.id),0) FROM units WHERE {filter} LIMIT 10001"))?;
    let rows = statement.query_map(args, |row| {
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
        if result.len() >= 10000 || bytes > SAVED_SPEC_BYTES {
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
    result.sort_unstable_by(|left, right| (&left.name, &left.id).cmp(&(&right.name, &right.id)));
    Ok(result)
}

const OPEN_LAUNCHES: &str = "l.unit_id IN (SELECT id FROM units WHERE closed IS NULL)";

pub(super) fn launch_limit(connection: &Connection) -> Result<bool> {
    Ok(connection.query_row(
        &format!("SELECT count(*) >= 10000 FROM unit_launches l WHERE {OPEN_LAUNCHES}"),
        [],
        |row| row.get(0),
    )?)
}

pub(super) fn launch(connection: &Connection, unit: &str, id: &str) -> Result<Option<Launch>> {
    Ok(select_launches(connection, "l.id=?1 AND l.unit_id=?2", [id, unit])?.pop())
}

fn select_launches(
    connection: &Connection,
    filter: &str,
    args: impl rusqlite::Params,
) -> Result<Vec<Launch>> {
    let mut statement = connection.prepare(&format!(
        "SELECT l.id,l.unit_id,l.previous,l.phase,l.client_pid,l.client_start,l.client_boot,l.client_uid,
                l.created_at,l.operation_id,s.spec,
                r.launch_id,r.unit_id,r.pid,r.native_start,r.boot_id,r.uid,r.gid,r.restrictions,r.created_at
         FROM unit_launches l
         LEFT JOIN unit_launch_specs s ON s.launch=l.id
         LEFT JOIN launch_roots r ON r.launch_id=l.root_launch
         WHERE {filter} LIMIT 10001"
    ))?;
    let mut launches = Vec::new();
    let mut launch_bytes = 0usize;
    let mut root_bytes = 0;
    let mut rows = statement.query(args)?;
    while let Some(row) = rows.next()? {
        if launches.len() >= 10000 {
            return Err(Error::StoreBusy);
        }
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
        let root = match row.get_ref(11)? {
            rusqlite::types::ValueRef::Null => None,
            _ => Some(storage::launch_root(row, 11, &mut root_bytes)?),
        };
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
        let launch = Launch {
            id,
            applied_spec,
            operation_id: row.get(9)?,
            unit_id,
            previous: row.get(2)?,
            phase: row.get(3)?,
            client,
            root,
        };
        let created = row.get::<_, i64>(8)?;
        launch_bytes = launch_bytes.saturating_add(serde_json::to_vec(&launch)?.len());
        if launch_bytes > SAVED_SPEC_BYTES {
            return Err(Error::StoreBusy);
        }
        launches.push((created, launch));
    }
    launches.sort_unstable_by(|(left, first), (right, second)| {
        (left, &first.id).cmp(&(right, &second.id))
    });
    Ok(launches.into_iter().map(|(_, launch)| launch).collect())
}

pub fn snapshot(connection: &Connection) -> Result<Snapshot> {
    let launches = select_launches(connection, OPEN_LAUNCHES, [])?;
    let mut statement = connection.prepare(
        "SELECT operation,unit,command,launch,spec,phase,
                CASE WHEN command IN ('stop','close') AND phase NOT IN ('finished','cancelled')
                     THEN COALESCE((SELECT json_extract(CAST(o.payload AS TEXT),'$[1].arguments.with_lanes')
                                    FROM operations o WHERE o.id=operation),0)
                     ELSE 0 END
         FROM unit_jobs WHERE operation IN (
             SELECT operation FROM unit_jobs WHERE phase NOT IN ('finished','cancelled')
             UNION ALL
             SELECT u.operation_id FROM units u JOIN unit_jobs j ON j.operation=u.operation_id
             WHERE u.closed IS NULL AND (
                 (u.phase='stopped' AND j.command='stop' AND json_extract(u.spec,'$.role')='lane')
                 OR (j.phase='cancelled' AND u.phase NOT IN ('stopped','stop_intent','restart_intent'))
             )
         ) ORDER BY operation LIMIT 10001",
    )?;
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
        if jobs.len() >= 10000 || job_bytes > 2 * SAVED_SPEC_BYTES {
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
        units: select_units(connection,
            "id IN (WITH RECURSIVE family(id) AS (
                 SELECT id FROM units WHERE closed IS NULL
                 UNION SELECT substr(json_extract(u.spec,'$.parent'),instr(json_extract(u.spec,'$.parent'),':')+1)
                 FROM family f CROSS JOIN units u ON u.id=f.id
                 WHERE json_valid(u.spec) AND json_extract(u.spec,'$.parent') IS NOT NULL
             )
             SELECT id FROM family
             UNION ALL SELECT name FROM units INDEXED BY units_active_name WHERE closed IS NULL
             UNION ALL SELECT unit FROM unit_jobs WHERE phase NOT IN ('finished','cancelled') AND command='close')",
            [])?,
        launches,
    })
}

fn owner(connection: &Connection, parent: Option<&str>) -> Result<(Value, Value)> {
    let Some(parent) = parent else {
        return Ok(("operator".into(), Value::Null));
    };
    let id = super::super::lineage::unit_id(parent);
    let mut query = connection.prepare_cached("SELECT name FROM units WHERE id=?1")?;
    let name: Option<String> = query.query_row([id], |row| row.get(0)).optional()?;
    let Some(name) = name else {
        return Ok((parent.into(), Value::Null));
    };
    let key = crate::titles::key(connection, id)?;
    let title = crate::titles::read(connection, id, &key)?["title"].take();
    let title = if title.is_null() { name.into() } else { title };
    Ok((parent.into(), title))
}

pub(super) fn record_outcome(transaction: &Transaction<'_>, unit: &Unit) -> Result<()> {
    if unit.spec.role != "lane" {
        return Ok(());
    }
    let saved: Option<String> = transaction.query_row("SELECT json_extract(payload,'$.result.result') FROM runner_steps WHERE unit=?1 AND key='_finish' AND launch=?2 AND unfinished=0 ORDER BY revision DESC LIMIT 1", [&unit.id, &unit.launch_id], |row| row.get(0)).optional()?.flatten();
    let result = match saved {
        Some(saved) => serde_json::from_str(&saved)?,
        None => {
            let runner = unit.spec.runner.as_ref();
            runner
                .and_then(|runner| runner.failure.clone())
                .unwrap_or_default()
        }
    };
    if !result["status"].is_string() {
        return Ok(());
    }
    let field = |value: &Value| -> String {
        let text = value.as_str().unwrap_or_default();
        text.chars().take(512).collect()
    };
    let blocked: Vec<_> = result["blocked"].as_array().into_iter().flatten().take(2)
        .map(|asked| serde_json::json!({"question":field(&asked["question"]),"recommend":field(&asked["recommend"])}))
        .collect();
    let outcome = serde_json::json!({"status":field(&result["status"]),"summary":field(&result["summary"]),"blocked":blocked});
    transaction.execute("INSERT INTO unit_outcomes VALUES(?1,?2) ON CONFLICT(launch) DO UPDATE SET payload=excluded.payload", params![unit.launch_id, outcome.to_string()])?;
    Ok(())
}

fn outcome(connection: &Connection, row: &mut History) -> Result<()> {
    let lane = row.record["role"] == "lane";
    if !lane && row.record["owns_worktree"] != true {
        return Ok(());
    }
    let mut query = connection.prepare_cached("SELECT CASE WHEN u.launch_id=?2 THEN u.diagnostic END,o.payload FROM units u LEFT JOIN unit_outcomes o ON o.launch=?2 WHERE u.id=?1")?;
    let (reason, saved): (Option<String>, Option<String>) = query
        .query_row([&row.unit_id, &row.launch_id], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    if !lane {
        if let Some(reason) = reason {
            row.record["reason"] = reason.into();
        }
        return Ok(());
    }
    row.record["reason"] = reason.unwrap_or_default().into();
    row.record["result"] = saved
        .map(|saved| serde_json::from_str(&saved))
        .transpose()?
        .unwrap_or_default();
    Ok(())
}

pub(crate) fn history(
    connection: &Connection,
    limit: u32,
    open: bool,
    key: Option<&str>,
) -> Result<Vec<History>> {
    let filter = if key.is_some() {
        "id IN (SELECT id FROM unit_history WHERE id=?3
                UNION ALL SELECT id FROM unit_history WHERE launch_id=?3
                UNION ALL SELECT id FROM (SELECT id FROM unit_history WHERE name=?3 ORDER BY closed DESC,id DESC LIMIT ?1))"
    } else {
        "?3 IS NULL"
    };
    let query = format!("SELECT id,host,name,role,runtime,cwd,session_id,started,closed,model,tags,unit_id,launch_id
        FROM unit_history h WHERE {filter} AND (?2 OR role<>'lane' OR NOT EXISTS(
        SELECT 1 FROM units u WHERE u.id=h.unit_id AND u.launch_id=h.launch_id AND u.closed IS NULL))
        ORDER BY closed DESC,id DESC LIMIT ?1");
    history_rows(connection, &query, params![limit, open, key])
}

fn history_rows(
    connection: &Connection,
    query: &str,
    args: impl rusqlite::Params,
) -> Result<Vec<History>> {
    let mut statement = connection.prepare(query)?;
    let mut owners = std::collections::BTreeMap::new();
    let mut history = Vec::new();
    let mut history_bytes = 0;
    let mut delivery_states = std::collections::BTreeMap::new();
    for row in statement.query_map(args, |row| Ok(History {unit_id:row.get(11)?,launch_id:row.get(12)?,record:serde_json::json!({"id":row.get::<_,Option<String>>(0)?,"host":row.get::<_,String>(1)?,"name":row.get::<_,String>(2)?,"role":row.get::<_,String>(3)?,"runtime":row.get::<_,String>(4)?,"cwd":row.get::<_,String>(5)?,"session_id":row.get::<_,Option<String>>(6)?,"started":unsigned(row,7)?,"closed":optional_unsigned(row,8)?,"model":row.get::<_,Option<String>>(9)?,"tags":serde_json::from_str::<Value>(&row.get::<_,String>(10)?).map_err(|error| rusqlite::Error::FromSqlConversionFailure(10,rusqlite::types::Type::Text,Box::new(error)))?,"exit":null,"last_line":"","origin":"launched","moved_to":null,"move_id":null,"adopted_as":null,"resumable":true})}))? { let mut row=row?;
        let spec: Option<String> = connection.query_row("SELECT spec FROM unit_launch_specs WHERE launch=?1",[&row.launch_id],|saved|saved.get(0)).optional()?;
        let mut parent: Option<Option<String>> = None;
        if let Some(spec) = spec {
            let spec: Spec = serde_json::from_str(&spec)?;
            parent = Some(spec.parent.clone());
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
        outcome(connection, &mut row)?;
        let parent = match parent {
            Some(parent) => parent,
            None => connection.query_row("SELECT json_extract(spec,'$.parent') FROM units WHERE id=?1", [&row.unit_id], |saved| saved.get(0))?,
        };
        if !owners.contains_key(&parent) {
            owners.insert(parent.clone(), owner(connection, parent.as_deref())?);
        }
        if let Some((owner, title)) = owners.get(&parent) {
            row.record["owner"] = owner.clone();
            row.record["owner_title"] = title.clone();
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
    query: &RootQuery,
) -> Result<Vec<crate::identity::ManagedRoot>> {
    let (launches, value) = match query {
        RootQuery::Pids(pids) => (
            format!("{} UNION SELECT launch FROM unit_stop_pids WHERE pid IN (SELECT value FROM json_each(?1) UNION ALL SELECT -1)
                UNION SELECT launch FROM unit_stop_pids WHERE launch IS NULL
                UNION SELECT launch FROM unit_stop_evidence WHERE launch IS NULL", storage::PID_LAUNCHES),
            serde_json::to_string(pids)?,
        ),
        RootQuery::Launch(id) => ("SELECT ?1 AS candidate".into(), id.clone()),
    };
    let roots = storage::candidate_roots(connection, &launches, &value)?;
    let owners: Vec<_> = roots.iter().map(|root| &root.unit_id).collect();
    let mut unit_states = std::collections::BTreeMap::new();
    let mut statement = connection.prepare(
        "SELECT id,launch_id,closed IS NOT NULL,phase FROM units WHERE id IN (SELECT value FROM json_each(?1)) LIMIT 10001",
    )?;
    let mut bytes = 0;
    for row in statement.query_map([serde_json::to_string(&owners)?], |row| {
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
    let mut statement = connection.prepare_cached(&format!(
        "SELECT candidate,payload FROM ({launches}) LEFT JOIN unit_stop_evidence ON launch IS candidate
         WHERE candidate IS NULL OR launch IS NOT NULL LIMIT 10001"
    ))?;
    let mut evidence = std::collections::BTreeMap::new();
    let mut bytes = 0;
    for row in statement.query_map([value], |row| {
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
