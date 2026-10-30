use super::*;
use crate::operations::InspectionScope;
fn database() -> Result<Connection> {
    let connection = Connection::open_in_memory()?;
    connection.execute_batch(storage::SCHEMA)?;
    connection.execute_batch(SCHEMA)?;
    connection.execute(
        "INSERT INTO meta VALUES(1,2,'local','generation',0,0,0,1000,0)",
        [],
    )?;
    Ok(connection)
}
fn begin_request(name: &str) -> Result<Begin> {
    let spec: Spec = serde_json::from_value(
        serde_json::json!({"role":"agent","runtime":"fixture","cwd":"/fixture","tier":null,"weight":"heavy","model":null,"effort":null,"permissions":"ask","framework":"none","parent":null,"tags":{},"capabilities":[],"oneshot":false,"launch":{"unit":name,"cwd":"/fixture","unit_dir":"/fixture/unit","mode":"tui","model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,"session_id":"session-fixture","resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}}}),
    )?;
    Ok(Begin {
        authorization: Authorization {
            principal_key: "external:fixture".into(),
            asker_key: "label:fixture".into(),
            policy_revision: 0,
            inspect: InspectionScope::External,
        },
        generation: "generation".into(),
        key: RequestKey::generate(1000)?,
        command: "start".into(),
        payload: serde_json::json!({"name":name}),
        name: name.into(),
        spec: Some(Box::new(spec)),
        launch_id: crate::units::new_launch_id()?,
        slots: 2,
        heavy_slots: 1,
        dry_run: false,
    })
}
#[test]
fn intent_replay_keeps_launch_and_reservation() -> Result<()> {
    let mut connection = database()?;
    let request = begin_request("fixture")?;
    let Reply::Accepted {
        unit: first,
        launch: original,
        replay: false,
    } = apply(
        &mut connection,
        Request::Begin(Box::new(request.clone())),
        1000,
    )?
    else {
        return Err(Error::Closed);
    };
    let mut retry = request;
    retry.launch_id = crate::units::new_launch_id()?;
    let Reply::Accepted {
        unit: again,
        launch,
        replay: true,
    } = apply(&mut connection, Request::Begin(Box::new(retry)), 1001)?
    else {
        return Err(Error::Closed);
    };
    assert_eq!(first.id, again.id);
    assert_eq!(original.id, launch.id);
    let snapshot = snapshot(&connection)?;
    assert_eq!(snapshot.units.len(), 1);
    assert_eq!(snapshot.launches.len(), 1);
    assert!(matches!(
        apply(
            &mut connection,
            Request::Begin(Box::new(begin_request("fixture")?)),
            1001
        ),
        Err(Error::InvalidRequest("unit_exists"))
    ));
    assert!(matches!(
        apply(
            &mut connection,
            Request::Begin(Box::new(begin_request("other")?)),
            1001
        ),
        Err(Error::InvalidRequest("no_capacity"))
    ));
    Ok(())
}
#[test]
fn validation_is_read_only_and_unknown_preserves_rows() -> Result<()> {
    let mut connection = database()?;
    let mut request = begin_request("fixture")?;
    request.dry_run = true;
    assert!(matches!(
        apply(
            &mut connection,
            Request::Begin(Box::new(request.clone())),
            1000
        )?,
        Reply::Validated
    ));
    assert!(snapshot(&connection)?.units.is_empty());
    let operations: u32 =
        connection.query_row("SELECT count(*) FROM operations", [], |row| row.get(0))?;
    assert_eq!(operations, 0);
    request.dry_run = false;
    let Reply::Accepted { unit, .. } =
        apply(&mut connection, Request::Begin(Box::new(request)), 1000)?
    else {
        return Err(Error::Closed);
    };
    apply(
        &mut connection,
        Request::Transition {
            unit: unit.id.clone(),
            operation: unit.operation_id.clone(),
            phase: "launch_unknown".into(),
            diagnostic: Some("receipt unavailable".into()),
        },
        1001,
    )?;
    let snapshot = snapshot(&connection)?;
    assert_eq!(snapshot.units.len(), 1);
    assert_eq!(snapshot.launches.len(), 1);
    assert_eq!(snapshot.units[0].phase, "launch_unknown");
    let mut restart = begin_request("fixture")?;
    restart.command = "restart".into();
    restart.spec = None;
    assert!(matches!(
        apply(&mut connection, Request::Begin(Box::new(restart)), 1002),
        Err(Error::RevisionChanged)
    ));
    Ok(())
}

#[test]
fn accepted_job_is_inert_and_phase_changes_are_fenced() -> Result<()> {
    let mut connection = database()?;
    let request = begin_request("job")?;
    let Reply::Accepted { unit, .. } = apply(
        &mut connection,
        Request::Begin(Box::new(request.clone())),
        1000,
    )?
    else {
        return Err(Error::Closed);
    };
    let saved = snapshot(&connection)?;
    assert_eq!(saved.jobs[0].phase, "accepted");
    assert!(saved.launches[0].client.is_none());
    assert!(saved.launches[0].root.is_none());
    assert_eq!(saved.jobs[0].launch, request.launch_id);
    assert_eq!(
        saved.jobs[0].spec.launch.session_id,
        request
            .spec
            .as_ref()
            .and_then(|spec| spec.launch.session_id.clone())
    );
    apply(
        &mut connection,
        Request::JobPhase {
            operation: unit.operation_id.clone(),
            from: "accepted".into(),
            phase: "ready".into(),
        },
        1001,
    )?;
    apply(
        &mut connection,
        Request::JobPhase {
            operation: unit.operation_id.clone(),
            from: "ready".into(),
            phase: "prepared".into(),
        },
        1001,
    )?;
    assert!(matches!(
        apply(
            &mut connection,
            Request::JobPhase {
                operation: unit.operation_id.clone(),
                from: "accepted".into(),
                phase: "ready".into()
            },
            1002
        ),
        Err(Error::RevisionChanged)
    ));
    apply(
        &mut connection,
        Request::Transition {
            unit: unit.id,
            operation: unit.operation_id,
            phase: "launch_unknown".into(),
            diagnostic: None,
        },
        1002,
    )?;
    let held: u32 = connection.query_row("SELECT count(*) FROM unit_reservations", [], |row| {
        row.get(0)
    })?;
    assert_eq!(held, 1);
    assert_eq!(snapshot(&connection)?.jobs[0].phase, "prepared");
    Ok(())
}

#[test]
fn unknown_request_replay_keeps_operation_after_unit_progress() -> Result<()> {
    let mut connection = database()?;
    let request = begin_request("progress")?;
    let Reply::Accepted { unit, .. } = apply(
        &mut connection,
        Request::Begin(Box::new(request.clone())),
        1000,
    )?
    else {
        return Err(Error::Closed);
    };
    connection.execute(
        "UPDATE units SET operation_id='later-operation' WHERE id=?1",
        [&unit.id],
    )?;
    let Reply::Accepted {
        unit: replay,
        replay: true,
        ..
    } = apply(
        &mut connection,
        Request::Replay {
            authorization: request.authorization,
            generation: request.generation,
            key: request.key,
            command: request.command,
            payload: request.payload,
        },
        1001,
    )?
    else {
        return Err(Error::Closed);
    };
    assert_eq!(replay.id, unit.id);
    assert_eq!(replay.operation_id, unit.operation_id);
    assert_eq!(snapshot(&connection)?.jobs.len(), 1);
    Ok(())
}
