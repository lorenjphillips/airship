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

fn live(connection: &mut Connection, name: &str) -> Result<Unit> {
    let request = begin_request(name)?;
    let Reply::Accepted { unit, .. } = apply(connection, Request::Begin(Box::new(request)), 1000)?
    else {
        return Err(Error::Closed);
    };
    let root = LaunchRoot {
        launch_id: unit.launch_id.clone(),
        unit_id: unit.id.clone(),
        pid: 42,
        native_start: "ticks:100".into(),
        boot_id: "fixture-boot".into(),
        uid: 1000,
        gid: 1000,
        capabilities: None,
        oneshot: false,
        read_only: false,
        created_at: 1000,
    };
    apply(
        connection,
        Request::Receipt {
            launch: unit.launch_id,
            pane: "%1".into(),
            root,
        },
        1001,
    )?;
    snapshot(connection)?
        .units
        .into_iter()
        .next()
        .ok_or(Error::NotFound)
}

#[test]
fn replacement_applies_job_spec_and_preserves_each_launch_history() -> Result<()> {
    let mut connection = database()?;
    let unit = live(&mut connection, "replacement")?;
    let mut replacement = begin_request("replacement")?;
    replacement.command = "restart".into();
    let mut spec = unit.spec.clone();
    spec.model = Some("fixture-model".into());
    spec.launch.model = spec.model.clone();
    spec.effort = Some("high".into());
    spec.launch.effort = spec.effort.clone();
    spec.inputs.ctx_limit = Some(100000);
    spec.inputs.ctx_window = Some(200000);
    spec.inputs.effort_source = Some("explicit".into());
    replacement.spec = Some(Box::new(spec.clone()));
    let next_launch = replacement.launch_id.clone();
    let Reply::Accepted { unit: admitted, .. } =
        apply(&mut connection, Request::Begin(Box::new(replacement)), 1002)?
    else {
        return Err(Error::Closed);
    };
    apply(
        &mut connection,
        Request::Transition {
            unit: unit.id.clone(),
            operation: admitted.operation_id.clone(),
            phase: "stopped".into(),
            diagnostic: None,
        },
        1003,
    )?;
    apply(
        &mut connection,
        Request::Replace {
            unit: unit.id.clone(),
            operation: admitted.operation_id.clone(),
            launch: next_launch.clone(),
            permissions: spec.permissions.clone(),
        },
        1004,
    )?;
    let current = snapshot(&connection)?;
    assert_eq!(current.units[0].spec.model, spec.model);
    assert_eq!(current.units[0].spec.inputs.ctx_limit, Some(100000));
    assert_eq!(public_unit(&current.units[0])["effort"], "high");
    assert_eq!(current.history[0].record["model"], Value::Null);
    apply(
        &mut connection,
        Request::Transition {
            unit: unit.id,
            operation: admitted.operation_id,
            phase: "stopped".into(),
            diagnostic: None,
        },
        1005,
    )?;
    let current = snapshot(&connection)?;
    let history = current
        .history
        .iter()
        .find(|row| row.launch_id == next_launch)
        .ok_or(Error::NotFound)?;
    assert_eq!(history.record["model"], "fixture-model");
    assert_eq!(history.record["effort"], "high");
    assert_eq!(history.record["ctx_limit"], 100000);
    Ok(())
}

#[test]
fn applied_inputs_check_revision_and_leave_identity_unchanged() -> Result<()> {
    let mut connection = database()?;
    let unit = live(&mut connection, "inputs")?;
    let mut spec = unit.spec.clone();
    spec.inputs.ctx_limit = Some(100000);
    let request = Request::AppliedSpec {
        unit: unit.id.clone(),
        launch: unit.launch_id.clone(),
        revision: unit.revision,
        spec: Box::new(spec.clone()),
    };
    apply(&mut connection, request.clone(), 1002)?;
    assert!(matches!(
        apply(&mut connection, request, 1003),
        Err(Error::RevisionChanged)
    ));
    let current = snapshot(&connection)?.units.remove(0);
    assert_eq!(public_unit(&current)["ctx_limit"], 100000);
    spec.runtime = "different".into();
    assert!(matches!(
        apply(
            &mut connection,
            Request::AppliedSpec {
                unit: unit.id,
                launch: unit.launch_id,
                revision: current.revision,
                spec: Box::new(spec)
            },
            1004
        ),
        Err(Error::InvalidRequest("applied_spec"))
    ));
    Ok(())
}

#[test]
fn session_binding_requires_current_launch_revision_prior_session_and_transition() -> Result<()> {
    let mut connection = database()?;
    let unit = live(&mut connection, "binding")?;
    connection.execute("UPDATE units SET session_id=NULL WHERE id=?1", [&unit.id])?;
    let current = snapshot(&connection)?;
    let root = current.launches[0].root.clone().ok_or(Error::NotFound)?;
    let request = Request::BindSession {
        unit: unit.id.clone(),
        launch: unit.launch_id.clone(),
        revision: unit.revision,
        expected: None,
        session: "fresh-session".into(),
        runtime: unit.spec.runtime.clone(),
        pane: "%1".into(),
        root: root.clone(),
        evidence: SessionEvidence::StartingTranscript {
            path: "/fixture/rollout.jsonl".into(),
            device: 1,
            inode: 2,
        },
    };
    apply(&mut connection, request.clone(), 1002)?;
    assert!(matches!(
        apply(&mut connection, request, 1003),
        Err(Error::RevisionChanged)
    ));
    let bound = snapshot(&connection)?.units.remove(0);
    assert_eq!(bound.session_id.as_deref(), Some("fresh-session"));
    assert_eq!(bound.spec.launch.session_id, bound.session_id);
    let mut clear = Request::BindSession {
        unit: unit.id.clone(),
        launch: unit.launch_id.clone(),
        revision: bound.revision,
        expected: bound.session_id,
        session: "cleared-session".into(),
        runtime: unit.spec.runtime,
        pane: "%1".into(),
        root,
        evidence: SessionEvidence::ClearingHook,
    };
    if let Request::BindSession { expected, .. } = &mut clear {
        *expected = Some("stale-session".into());
    }
    assert!(matches!(
        apply(&mut connection, clear.clone(), 1003),
        Err(Error::RevisionChanged)
    ));
    if let Request::BindSession { expected, .. } = &mut clear {
        *expected = Some("fresh-session".into());
    }
    apply(&mut connection, clear.clone(), 1004)?;
    assert!(matches!(
        apply(&mut connection, clear, 1005),
        Err(Error::RevisionChanged)
    ));
    let bound = snapshot(&connection)?.units.remove(0);
    assert_eq!(bound.session_id.as_deref(), Some("cleared-session"));
    assert_eq!(bound.spec.launch.session_id, bound.session_id);
    Ok(())
}

#[test]
fn runner_steps_preserve_session_and_fence_launch_key_and_completion() -> Result<()> {
    use super::super::steps::{self, Step};
    use std::os::unix::fs::OpenOptionsExt;
    let path = std::env::temp_dir().join(format!(
        "airship-runner-{}.sqlite3",
        crate::operations::random_hex(16)?
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    let mut connection = Connection::open(&path)?;
    connection.execute_batch(storage::SCHEMA)?;
    connection.execute_batch(SCHEMA)?;
    connection.execute(
        "INSERT INTO meta VALUES(1,2,'local','generation',0,0,0,1000,0)",
        [],
    )?;
    let mut request = begin_request("runner")?;
    let specification = request.spec.as_mut().ok_or(Error::Closed)?;
    specification.oneshot = true;
    specification.role = "lane".into();
    specification.runner = Some(Runner {
        argv: vec!["/fixture/runner".into()],
        directory: "/fixture".into(),
        specification: serde_json::json!({}),
        login_shell: None,
        failure: None,
    });
    let Reply::Accepted { unit, .. } =
        apply(&mut connection, Request::Begin(Box::new(request)), 1000)?
    else {
        return Err(Error::Closed);
    };
    connection.execute("UPDATE units SET phase='live' WHERE id=?1", [&unit.id])?;
    let authorization = Authorization {
        principal_key: format!("unit:{}:{}", unit.id, unit.launch_id),
        asker_key: format!("unit:{}", unit.id),
        policy_revision: 0,
        inspect: InspectionScope::Unit(unit.id.clone()),
    };
    let intent = Step {
        revision: 0,
        unit_id: unit.id.clone(),
        launch_id: unit.launch_id.clone(),
        key: "agent".into(),
        session_id: "native-session".into(),
        runtime: "fixture".into(),
        provider: Some("synthetic".into()),
        phase: "intent".into(),
        result: None,
    };
    let first = steps::apply(
        &mut connection,
        steps::Request::Begin {
            authorization: authorization.clone(),
            step: intent.clone(),
            again: false,
        },
        1001,
    )?
    .ok_or(Error::Closed)?;
    assert_eq!(first.revision, 1);
    let mut substitute = intent.clone();
    substitute.session_id = "fresh-session".into();
    assert_eq!(
        steps::apply(
            &mut connection,
            steps::Request::Begin {
                authorization: authorization.clone(),
                step: substitute,
                again: true
            },
            1002
        )?
        .ok_or(Error::Closed)?
        .session_id,
        "native-session"
    );
    let mut stale = authorization.clone();
    stale.principal_key = "unit:other:launch".into();
    assert!(matches!(
        steps::apply(
            &mut connection,
            steps::Request::Begin {
                authorization: stale,
                step: intent.clone(),
                again: false
            },
            1002
        ),
        Err(Error::Refused)
    ));
    let transition = |revision, phase: &str, result| steps::Request::Transition {
        authorization: authorization.clone(),
        unit: unit.id.clone(),
        launch: unit.launch_id.clone(),
        key: "agent".into(),
        revision,
        phase: phase.into(),
        result,
    };
    let running = steps::apply(&mut connection, transition(1, "running", None), 1003)?
        .ok_or(Error::Closed)?;
    assert!(running.authority().unfinished);
    assert!(matches!(
        steps::apply(
            &mut connection,
            transition(1, "finished", Some(serde_json::json!({}))),
            1004
        ),
        Err(Error::RevisionChanged)
    ));
    let finished = steps::apply(
        &mut connection,
        transition(2, "finished", Some(serde_json::json!({"exit":0}))),
        1004,
    )?
    .ok_or(Error::Closed)?;
    assert!(!finished.authority().unfinished);
    assert!(matches!(
        steps::apply(&mut connection, transition(3, "running", None), 1005),
        Err(Error::Refused)
    ));
    assert_eq!(
        steps::apply(
            &mut connection,
            steps::Request::Begin {
                authorization: authorization.clone(),
                step: intent.clone(),
                again: false
            },
            1005
        )?
        .ok_or(Error::Closed)?
        .result,
        finished.result
    );
    let again = steps::apply(
        &mut connection,
        steps::Request::Begin {
            authorization,
            step: intent,
            again: true,
        },
        1006,
    )?
    .ok_or(Error::Closed)?;
    assert_eq!(again.revision, 4);
    let new_launch = crate::units::new_launch_id()?;
    let transaction = connection.transaction()?;
    transaction.execute("INSERT INTO unit_launches(id,operation_id,unit_id,previous,phase,created_at) VALUES(?1,?2,?3,?4,'intent',1007)",params![new_launch,unit.operation_id,unit.id,unit.launch_id])?;
    steps::rebind(&transaction, &unit.id, &unit.launch_id, &new_launch, 1007)?;
    transaction.commit()?;
    let rebound = steps::apply(
        &mut connection,
        steps::Request::Read {
            unit: unit.id.clone(),
            key: "agent".into(),
        },
        1008,
    )?
    .ok_or(Error::Closed)?;
    assert_eq!(rebound.session_id, "native-session");
    assert_eq!(rebound.launch_id, new_launch);
    let count: u64 = connection.query_row("SELECT count(*) FROM runner_steps", [], |row| {
        unsigned(row, 0)
    })?;
    assert_eq!(count, 5);
    let events: u64 = connection.query_row(
        "SELECT count(*) FROM events WHERE kind='runner.step'",
        [],
        |row| unsigned(row, 0),
    )?;
    assert_eq!(events, count);
    drop(connection);
    let mut reopened = Connection::open(&path)?;
    let recovered = steps::apply(
        &mut reopened,
        steps::Request::Read {
            unit: unit.id,
            key: "agent".into(),
        },
        1009,
    )?
    .ok_or(Error::Closed)?;
    assert_eq!(recovered.session_id, rebound.session_id);
    assert_eq!(recovered.launch_id, rebound.launch_id);
    assert!(recovered.authority().unfinished);
    drop(reopened);
    std::fs::remove_file(path)?;
    Ok(())
}
