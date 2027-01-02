use super::*;
fn verification_roots(db: &Connection) -> Result<Vec<crate::identity::ManagedRoot>> {
    read::verification_roots(db, &RootQuery::Pids(vec![42]))
}
use crate::operations::InspectionScope;
mod cascade;
mod conversation_cost;
mod location_cost;
pub(crate) mod moving;
mod progress;
mod trust;
fn database() -> Result<Connection> {
    let connection = crate::storage::open_connection(":memory:", rusqlite::OpenFlags::default())?;
    connection.execute_batch(storage::SCHEMA)?;
    connection.execute_batch(crate::notifications::SCHEMA)?;
    connection.execute_batch(SCHEMA)?;
    connection.execute_batch(crate::delivery::store::SCHEMA)?;
    connection.execute_batch(crate::observations::store::SCHEMA)?;
    connection.execute_batch(super::super::move_hooks::SCHEMA)?;
    connection.execute(
        "INSERT INTO meta VALUES(1,2,'local','generation',0,0,0,1000,0)",
        [],
    )?;
    Ok(connection)
}
pub(crate) fn begin_request(name: &str) -> Result<Begin> {
    let spec: Spec = serde_json::from_value(
        serde_json::json!({"role":"agent","runtime":"fixture","cwd":"/fixture","tier":null,"model":null,"effort":null,"permissions":"ask","framework":"none","parent":null,"tags":{},"capabilities":[],"oneshot":false,"launch":{"unit":name,"cwd":"/fixture","unit_dir":"/fixture/unit","mode":"tui","model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,"session_id":"session-fixture","resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}}}),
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
        settled: None,
        dry_run: false,
    })
}
fn recorded(connection: &Connection) -> Result<Vec<History>> {
    history(connection, 1000, true, None)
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
    let mut other = begin_request("other")?;
    other.slots = 1;
    assert!(matches!(
        apply(&mut connection, Request::Begin(Box::new(other)), 1001),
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
            root: root.clone(),
        },
        1001,
    )?;
    connection.execute(
        "INSERT INTO unit_session_bindings VALUES(?1,'session-fixture','{}')",
        [&root.launch_id],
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
    spec.inputs
        .runtime_capabilities
        .insert("fixture_capability".into());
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
    assert_eq!(
        current
            .launches
            .iter()
            .find(|launch| launch.id == next_launch)
            .and_then(|launch| launch.applied_spec.as_ref())
            .map(|spec| spec.inputs.ctx_limit),
        Some(Some(100000))
    );
    assert_eq!(current.units[0].spec.inputs.ctx_limit, Some(100000));
    assert_eq!(public_unit(&current.units[0])["effort"], "high");
    assert_eq!(recorded(&connection)?[0].record["model"], Value::Null);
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
    let rows = recorded(&connection)?;
    let history = rows
        .iter()
        .find(|row| row.launch_id == next_launch)
        .ok_or(Error::NotFound)?;
    assert_eq!(history.record["model"], "fixture-model");
    assert_eq!(history.record["effort"], "high");
    assert_eq!(history.record["ctx_limit"], 100000);
    assert_eq!(
        history.record["runtime_capabilities"],
        serde_json::json!(["fixture_capability"])
    );
    Ok(())
}

#[test]
fn launch_reconciliation_repeated_unknown_is_idempotent() -> Result<()> {
    let mut connection = database()?;
    let unit = live(&mut connection, "reconcile")?;
    let request = Request::Transition {
        unit: unit.id.clone(),
        operation: unit.operation_id,
        phase: "launch_unknown".into(),
        diagnostic: Some("terminal evidence contradicted".into()),
    };
    apply(&mut connection, request.clone(), 1002)?;
    let changes = connection.total_changes();
    let revision = snapshot(&connection)?.units[0].revision;
    for _ in 0..5 {
        apply(&mut connection, request.clone(), 1003)?;
    }
    assert_eq!(connection.total_changes(), changes);
    assert_eq!(snapshot(&connection)?.units[0].revision, revision);
    Ok(())
}

#[test]
fn launch_reconciliation_recovers_old_unknown_with_one_transition() -> Result<()> {
    let mut connection = database()?;
    let unit = live(&mut connection, "recover")?;
    let complete = Request::Complete {
        unit: unit.id.clone(),
        operation: unit.operation_id.clone(),
        command: "start".into(),
        result: super::super::start_result(&unit),
    };
    apply(
        &mut connection,
        Request::Released {
            launch: unit.launch_id.clone(),
        },
        1002,
    )?;
    apply(&mut connection, complete.clone(), 1002)?;
    connection.execute("UPDATE units SET phase='launch_unknown',diagnostic='Launch evidence is incomplete; storage IO failure'", [])?;
    let saved = snapshot(&connection)?;
    assert!(verification_roots(&connection)?[0].launch_id.is_empty());
    let before: i64 = connection.query_row("SELECT count(*) FROM events", [], |row| row.get(0))?;
    let root = saved.launches[0].root.clone().ok_or(Error::NotFound)?;
    for _ in 0..3 {
        let current = snapshot(&connection)?.units.remove(0);
        apply(
            &mut connection,
            recovery_request(&current, root.clone())?,
            1003,
        )?;
        apply(
            &mut connection,
            Request::Released {
                launch: unit.launch_id.clone(),
            },
            1003,
        )?;
        apply(&mut connection, complete.clone(), 1003)?;
    }
    let recovered = snapshot(&connection)?;
    let after: i64 = connection.query_row("SELECT count(*) FROM events", [], |row| row.get(0))?;
    assert_eq!(after - before, 1);
    assert_eq!(recovered.units[0].revision, saved.units[0].revision + 1);
    assert_eq!(recovered.units[0].phase, "live");
    assert!(recovered.units[0].diagnostic.is_none());
    assert_eq!(recovered.units[0].session_id, unit.session_id);
    assert_eq!(recovered.units[0].launch_id, unit.launch_id);
    assert_eq!(recovered.launches[0].phase, "released");
    assert_eq!(
        verification_roots(&connection)?[0].launch_id,
        unit.launch_id
    );
    Ok(())
}

fn recovery_request(unit: &Unit, root: LaunchRoot) -> Result<Request> {
    Ok(Request::Recover {
        unit: unit.id.clone(),
        launch: unit.launch_id.clone(),
        operation: unit.operation_id.clone(),
        revision: unit.revision,
        pane: unit.pane.clone().ok_or(Error::NotFound)?,
        root,
    })
}

#[test]
fn launch_recovery_refuses_changed_native_identity_and_snapshot() -> Result<()> {
    for change in [
        "pid",
        "start",
        "boot",
        "uid",
        "gid",
        "unit",
        "launch",
        "pane",
        "revision",
        "operation",
    ] {
        let mut connection = database()?;
        let mut unit = live(&mut connection, "proof")?;
        let mut root = snapshot(&connection)?.launches[0]
            .root
            .clone()
            .ok_or(Error::NotFound)?;
        match change {
            "pid" => root.pid += 1,
            "start" => root.native_start = "ticks:101".into(),
            "boot" => root.boot_id = "different-boot".into(),
            "uid" => root.uid += 1,
            "gid" => root.gid += 1,
            "unit" => root.unit_id = "different-unit".into(),
            "launch" => root.launch_id = "different-launch".into(),
            "pane" => unit.pane = Some("%2".into()),
            "revision" => unit.revision += 1,
            "operation" => unit.operation_id = "different-operation".into(),
            _ => return Err(Error::InvalidRequest("fixture")),
        }
        let changes = connection.total_changes();
        assert!(
            matches!(
                apply(&mut connection, recovery_request(&unit, root)?, 1003),
                Err(Error::RevisionChanged)
            ),
            "{change}"
        );
        assert_eq!(connection.total_changes(), changes, "{change}");
    }
    Ok(())
}

#[test]
fn launch_recovery_refuses_a_concurrent_stop_without_changing_queue() -> Result<()> {
    for status in ["pending", "delivery_unknown"] {
        let mut connection = database()?;
        let unit = live(&mut connection, "race")?;
        apply(
            &mut connection,
            Request::Released {
                launch: unit.launch_id.clone(),
            },
            1002,
        )?;
        let captured = snapshot(&connection)?;
        let root = captured.launches[0].root.clone().ok_or(Error::NotFound)?;
        let recovery = recovery_request(&unit, root)?;
        let payload = serde_json::json!({"messages":[{"id":"message","text":"retained work","status":status}]}).to_string();
        connection.execute(
            "INSERT INTO delivery_queues VALUES(?1,1,?2)",
            params![unit.id, payload],
        )?;
        let mut stop = begin_request("race")?;
        stop.command = "stop".into();
        stop.spec = None;
        apply(&mut connection, Request::Begin(Box::new(stop)), 1003)?;
        let stopped = snapshot(&connection)?.units.remove(0);
        assert_eq!(stopped.phase, "stop_intent");
        let changes = connection.total_changes();
        assert!(matches!(
            apply(&mut connection, recovery, 1004),
            Err(Error::RevisionChanged)
        ));
        assert_eq!(connection.total_changes(), changes);
        let after = snapshot(&connection)?.units.remove(0);
        assert_eq!(after.phase, "stop_intent");
        assert_eq!(after.revision, stopped.revision);
        assert_eq!(after.operation_id, stopped.operation_id);
        assert_eq!(after.session_id, unit.session_id);
        let saved: String =
            connection.query_row("SELECT payload FROM delivery_queues", [], |row| row.get(0))?;
        assert_eq!(saved, payload);
    }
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
    connection.execute(
        "DELETE FROM unit_session_bindings WHERE launch=?1",
        [&unit.launch_id],
    )?;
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
    assert_eq!(bound.conversation_revision, 0);
    assert_eq!(bound.spec.launch.session_id, bound.session_id);
    let retained = serde_json::json!({"unit":unit.id,"revision":1,"messages":[{"id":"pending","text":"old pending work","attachments":[],"status":"pending","created":1002,"operation":"pending-operation","draft":false},{"id":"unknown","text":"old uncertain work","attachments":[],"status":"delivery_unknown","created":1002,"operation":"unknown-operation","draft":false}]}).to_string();
    connection.execute(
        "INSERT INTO delivery_queues VALUES(?1,1,?2)",
        params![unit.id, retained],
    )?;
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
    assert_eq!(bound.conversation_revision, 1);
    assert_eq!(bound.spec.launch.session_id, bound.session_id);
    let retained: String = connection.query_row(
        "SELECT payload FROM delivery_queues WHERE unit=?1",
        [&unit.id],
        |row| row.get(0),
    )?;
    let retained: Value = serde_json::from_str(&retained)?;
    assert_eq!(retained["messages"][0]["status"], "pending");
    assert_eq!(retained["messages"][1]["status"], "delivery_unknown");
    assert!(retained["messages"].as_array().is_some_and(|rows| {
        rows.iter()
            .all(|row| row["conversation_revision"] == 0 && row["error"]["code"] == "busy")
    }));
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
    connection.execute_batch(crate::notifications::SCHEMA)?;
    connection.execute_batch(SCHEMA)?;
    connection.execute_batch(super::super::move_hooks::SCHEMA)?;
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
        policy_revision: 0,
        runner: None,
        execution: None,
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
            step: Box::new(intent.clone()),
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
                step: Box::new(substitute),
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
                step: Box::new(intent.clone()),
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
                step: Box::new(intent.clone()),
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
            step: Box::new(intent),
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

#[test]
fn expired_inert_jobs_release_capacity_and_cannot_be_armed_or_replayed() -> Result<()> {
    let mut connection = database()?;
    let request = begin_request("inert")?;
    apply(
        &mut connection,
        Request::Begin(Box::new(request.clone())),
        1000,
    )?;
    apply(&mut connection, Request::ExpireAccepted, 87400)?;
    let pending = snapshot(&connection)?;
    assert_eq!(pending.jobs[0].phase, "accepted");
    apply(&mut connection, Request::ExpireAccepted, 87401)?;
    let saved = snapshot(&connection)?;
    assert!(saved.jobs.is_empty());
    assert_eq!(
        select_units(&connection, "id=?1", [&pending.units[0].id])?[0].phase,
        "closed"
    );
    let count: u64 = connection.query_row("SELECT count(*) FROM unit_reservations", [], |row| {
        unsigned(row, 0)
    })?;
    assert_eq!(count, 0);
    assert!(matches!(
        apply(
            &mut connection,
            Request::JobPhase {
                operation: pending.jobs[0].operation.clone(),
                from: "accepted".into(),
                phase: "ready".into()
            },
            87402
        ),
        Err(Error::RevisionChanged)
    ));
    assert!(matches!(
        apply(&mut connection, Request::Begin(Box::new(request)), 87403),
        Err(Error::IdempotencyConflict("key_expired"))
    ));
    apply(&mut connection, Request::ExpireAccepted, 1001)?;
    let floor: u64 = connection.query_row(
        "SELECT clock_floor FROM meta WHERE singleton=1",
        [],
        |row| unsigned(row, 0),
    )?;
    assert_eq!(floor, 87401);
    Ok(())
}

#[test]
fn accepted_lifecycle_expiry_restores_live_or_stopped_and_never_cancels_ready() -> Result<()> {
    for initial in ["live", "stopped"] {
        for command in ["stop", "close", "restart"] {
            let mut connection = database()?;
            let unit = live(&mut connection, "lifecycle")?;
            if initial == "stopped" {
                apply(
                    &mut connection,
                    Request::Transition {
                        unit: unit.id.clone(),
                        operation: unit.operation_id.clone(),
                        phase: "stopped".into(),
                        diagnostic: None,
                    },
                    1001,
                )?;
            }
            let mut request = begin_request("lifecycle")?;
            request.command = command.into();
            let Reply::Accepted { unit: admitted, .. } =
                apply(&mut connection, Request::Begin(Box::new(request)), 1002)?
            else {
                return Err(Error::Closed);
            };
            if command == "restart" {
                connection.execute(
                    "DELETE FROM unit_job_origins WHERE operation=?1",
                    [&admitted.operation_id],
                )?;
            }
            apply(&mut connection, Request::ExpireAccepted, 87401)?;
            let saved = snapshot(&connection)?;
            assert_eq!(saved.units[0].phase, initial, "{initial} {command}");
            assert_eq!(saved.units[0].operation_id, unit.operation_id);
            let count: u64 =
                connection.query_row("SELECT count(*) FROM unit_reservations", [], |row| {
                    unsigned(row, 0)
                })?;
            assert_eq!(count, u64::from(initial == "live"));
            let mut request = begin_request("lifecycle")?;
            request.command = command.into();
            request.key = RequestKey::generate(87401)?;
            let Reply::Accepted { unit: next, .. } =
                apply(&mut connection, Request::Begin(Box::new(request)), 87401)?
            else {
                return Err(Error::Closed);
            };
            apply(
                &mut connection,
                Request::JobPhase {
                    operation: next.operation_id.clone(),
                    from: "accepted".into(),
                    phase: "ready".into(),
                },
                87401,
            )?;
            apply(&mut connection, Request::ExpireAccepted, 173802)?;
            let saved = snapshot(&connection)?;
            let ready = saved
                .jobs
                .iter()
                .find(|job| job.operation == next.operation_id);
            assert_eq!(ready.map(|job| job.phase.as_str()), Some("ready"));
            let expired = Request::JobResult {
                operation: admitted.operation_id,
            };
            assert!(matches!(
                apply(&mut connection, expired, 173802)?,
                Reply::JobCancelled
            ));
        }
    }
    Ok(())
}

#[test]
fn not_attempted_requires_recorded_client_and_fences_stale_proofs() -> Result<()> {
    let mut connection = database()?;
    let Reply::Accepted { unit, .. } = apply(
        &mut connection,
        Request::Begin(Box::new(begin_request("unattempted")?)),
        1000,
    )?
    else {
        return Err(Error::Closed);
    };
    let client = LaunchRoot {
        unit_id: unit.id.clone(),
        launch_id: unit.launch_id.clone(),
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
    let proof = Request::NotAttempted {
        unit: unit.id.clone(),
        launch: unit.launch_id.clone(),
        revision: unit.revision,
        client: Some(client.clone()),
    };
    assert!(matches!(
        apply(&mut connection, proof.clone(), 1001),
        Err(Error::RevisionChanged)
    ));
    apply(
        &mut connection,
        Request::Client {
            launch: unit.launch_id.clone(),
            root: client,
        },
        1001,
    )?;
    apply(&mut connection, proof.clone(), 1002)?;
    assert!(matches!(
        apply(&mut connection, proof, 1003),
        Err(Error::RevisionChanged)
    ));
    let saved = snapshot(&connection)?;
    assert_eq!(saved.units[0].phase, "stopped");
    assert_eq!(saved.launches[0].phase, "not_attempted");
    let mut restart = begin_request("unattempted")?;
    restart.command = "restart".into();
    let Reply::Accepted { unit: next, .. } =
        apply(&mut connection, Request::Begin(Box::new(restart)), 1003)?
    else {
        return Err(Error::Closed);
    };
    apply(
        &mut connection,
        Request::Transition {
            unit: unit.id.clone(),
            operation: next.operation_id.clone(),
            phase: "stopped".into(),
            diagnostic: None,
        },
        1004,
    )?;
    let job = snapshot(&connection)?
        .jobs
        .into_iter()
        .find(|job| job.operation == next.operation_id)
        .ok_or(Error::NotFound)?;
    assert!(job.spec.launch.resume_id.is_none());
    let launch = job.launch.clone();
    let unit_id = unit.id.clone();
    apply(
        &mut connection,
        Request::Replace {
            unit: unit.id,
            operation: next.operation_id,
            launch: job.launch,
            permissions: job.spec.permissions,
        },
        1005,
    )?;
    assert!(
        snapshot(&connection)?
            .launches
            .iter()
            .any(|launch| launch.id != unit.launch_id && launch.previous.is_none())
    );
    assert!(super::super::conversation::read(&connection, &unit_id, &launch)?.first_input());
    Ok(())
}

#[test]
fn stopped_import_preserves_history_session_and_has_no_jobs() -> Result<()> {
    let mut connection = database()?;
    let request = begin_request("sample")?;
    let mut spec = *request.spec.ok_or(Error::MigrationRequired)?;
    spec.launch.resume_id = spec.launch.session_id.clone();
    let mut history = serde_json::json!({"id":"h-fixture","name":"sample","last_line":"retained text","exit":7,"resumable":true,"owner":"operator","owner_title":null});
    let launch_id = request.launch_id.clone();
    let unit = Unit {
        id: "imported".into(),
        name: "sample".into(),
        host: "local".into(),
        spec,
        launch_id: request.launch_id,
        session_id: Some("session-fixture".into()),
        conversation_revision: 0,
        pane: None,
        phase: "closed".into(),
        diagnostic: None,
        revision: 1,
        started: 1,
        closed: Some(2),
        operation_id: "import-operation".into(),
    };
    let tx = connection.transaction()?;
    import_stopped(
        &tx,
        &[Stopped {
            unit,
            history: Some(history.clone()),
        }],
    )?;
    tx.commit()?;
    let saved = snapshot(&connection)?;
    assert!(saved.jobs.is_empty());
    let saved = select_units(&connection, "id=?1", ["imported"])?;
    assert_eq!(saved[0].session_id.as_deref(), Some("session-fixture"));
    history["unit_id"] = "imported".into();
    history["launch_id"] = launch_id.into();
    history["delivery_unsettled"] = false.into();
    assert_eq!(recorded(&connection)?[0].record, history);
    let imported =
        read::launch(&connection, &saved[0].id, &saved[0].launch_id)?.ok_or(Error::NotFound)?;
    assert!(imported.root.is_none() && imported.client.is_none());
    Ok(())
}

#[test]
fn immutable_target_is_checked_inside_acceptance() -> Result<()> {
    let mut connection = database()?;
    let unit = live(&mut connection, "targeted")?;
    let mut request = begin_request("targeted")?;
    request.command = "stop".into();
    request.payload = serde_json::json!({"arguments":{"target":"u-obsolete"}});
    assert!(matches!(
        apply(
            &mut connection,
            Request::Begin(Box::new(request.clone())),
            1002
        ),
        Err(Error::RevisionChanged)
    ));
    assert_eq!(snapshot(&connection)?.units[0].phase, "live");
    request.payload = serde_json::json!({"arguments":{"target":unit.id}});
    assert!(matches!(
        apply(&mut connection, Request::Begin(Box::new(request)), 1002),
        Ok(Reply::Accepted { .. })
    ));
    Ok(())
}

#[test]
fn pending_runner_session_binds_once_and_fences_spawn_claims() -> Result<()> {
    use super::super::steps::{self, Step};
    let mut connection = database()?;
    let mut request = begin_request("pending")?;
    request.spec.as_mut().ok_or(Error::Closed)?.runner = Some(Runner {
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
        policy_revision: 0,
        revision: 0,
        unit_id: unit.id.clone(),
        launch_id: unit.launch_id.clone(),
        key: "agent".into(),
        session_id: String::new(),
        runtime: "fixture".into(),
        provider: None,
        phase: "intent".into(),
        result: None,
        runner: None,
        execution: None,
    };
    let pending = steps::apply(
        &mut connection,
        steps::Request::Begin {
            authorization: authorization.clone(),
            step: Box::new(intent.clone()),
            again: false,
        },
        1001,
    )?
    .ok_or(Error::Closed)?;
    assert!(pending.session_id.is_empty());
    let retry = steps::apply(
        &mut connection,
        steps::Request::Begin {
            authorization: authorization.clone(),
            step: Box::new(intent),
            again: true,
        },
        1002,
    )?
    .ok_or(Error::Closed)?;
    assert_eq!(retry.revision, pending.revision);
    let running = steps::apply(
        &mut connection,
        steps::Request::Transition {
            authorization: authorization.clone(),
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            key: "agent".into(),
            revision: pending.revision,
            phase: "running".into(),
            result: None,
        },
        1003,
    )?
    .ok_or(Error::Closed)?;
    let bind = |revision, session: &str| steps::Request::Bind {
        authorization: authorization.clone(),
        unit: unit.id.clone(),
        launch: unit.launch_id.clone(),
        key: "agent".into(),
        revision,
        session: session.into(),
    };
    let bound = steps::apply(
        &mut connection,
        bind(running.revision, "native-session"),
        1004,
    )?
    .ok_or(Error::Closed)?;
    assert_eq!(bound.session_id, "native-session");
    assert!(matches!(
        steps::apply(&mut connection, bind(bound.revision, "substitute"), 1005),
        Err(Error::Refused)
    ));
    let execution = super::super::step_exec::Execution {
        id: "a".repeat(32),
        directory: "/fixture/step".into(),
        window: format!("step-{}", "a".repeat(32)),
        ..Default::default()
    };
    let claim = |revision, dispatching| steps::Request::Execution {
        runner: None,
        evidence_only: false,
        unit: unit.id.clone(),
        launch: unit.launch_id.clone(),
        key: "agent".into(),
        revision,
        execution: Box::new(super::super::step_exec::Execution {
            dispatching,
            ..execution.clone()
        }),
    };
    let claimed =
        steps::apply(&mut connection, claim(bound.revision, false), 1006)?.ok_or(Error::Closed)?;
    assert!(matches!(
        steps::apply(&mut connection, claim(bound.revision, false), 1007),
        Err(Error::RevisionChanged)
    ));
    let held = steps::apply(
        &mut connection,
        steps::Request::MoveHold {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            move_id: "move-fixture".into(),
        },
        1007,
    )?
    .ok_or(Error::Closed)?;
    assert_eq!(held.session_id, "native-session");
    conversation_cost::seed_released_holds(&connection)?;
    connection.progress_handler(2000, Some(|| true))?;
    assert!(matches!(
        steps::apply(&mut connection, claim(claimed.revision, true), 1008),
        Err(Error::InvalidRequest("unit_moving"))
    ));
    connection.progress_handler(0, None::<fn() -> bool>)?;
    let receipt = steps::apply(
        &mut connection,
        steps::Request::MoveReceipt {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            move_id: "move-fixture".into(),
        },
        1008,
    )?
    .ok_or(Error::Closed)?;
    assert_eq!(receipt.session_id, held.session_id);
    assert!(matches!(
        steps::apply(
            &mut connection,
            steps::Request::MoveRelease {
                unit: unit.id.clone(),
                move_id: "other".into()
            },
            1008
        ),
        Err(Error::NotFound)
    ));
    let released = steps::apply(
        &mut connection,
        steps::Request::MoveRelease {
            unit: unit.id.clone(),
            move_id: "move-fixture".into(),
        },
        1009,
    )?
    .ok_or(Error::Closed)?;
    assert_eq!(released.session_id, held.session_id);
    let dispatch = claim(claimed.revision, true);
    let current = steps::Request::Current { unit: unit.id };
    let recovered = steps::apply(&mut connection, current, 1010)?.ok_or(Error::Closed)?;
    assert_eq!(recovered.revision, claimed.revision);
    assert_eq!(recovered.execution.ok_or(Error::Closed)?.id, execution.id);
    connection.progress_handler(2000, Some(|| true))?;
    let admitted = steps::apply(&mut connection, dispatch, 1011)?.ok_or(Error::Closed)?;
    assert!(admitted.execution.ok_or(Error::Closed)?.dispatching);
    Ok(())
}

#[test]
fn verification_snapshot_includes_only_current_live_step_roots() -> Result<()> {
    let mut connection = database()?;
    let unit = live(&mut connection, "fixture")?;
    let root = LaunchRoot {
        launch_id: unit.launch_id.clone(),
        unit_id: unit.id.clone(),
        pid: 43,
        native_start: "ticks:101".into(),
        boot_id: "fixture-boot".into(),
        uid: 1000,
        gid: 1000,
        capabilities: None,
        oneshot: false,
        read_only: false,
        created_at: 1000,
    };
    let mut member = root.clone();
    member.pid = 44;
    let mut step = steps::Step {
        revision: 1,
        policy_revision: 0,
        unit_id: unit.id.clone(),
        launch_id: unit.launch_id.clone(),
        key: "fixture".into(),
        session_id: "session-fixture".into(),
        runtime: "fixture".into(),
        provider: None,
        phase: "running".into(),
        result: None,
        runner: None,
        execution: Some(super::super::step_exec::Execution {
            id: "fixture".into(),
            directory: "/fixture/step".into(),
            window: "step-fixture".into(),
            pane: Some("%2".into()),
            client: None,
            root: Some(root.clone()),
            members: vec![super::super::step_exec::Member {
                root: member.clone(),
                parent: 43,
                group: 43,
                session: 42,
            }],
            dispatching: true,
            ..Default::default()
        }),
    };
    connection.execute(
        "INSERT INTO runner_steps VALUES(?1,?2,1,?3,1,?4,1001)",
        params![
            unit.id,
            step.key,
            unit.launch_id,
            serde_json::to_string(&step)?
        ],
    )?;
    let roots = verification_roots(&connection)?;
    let saved = roots
        .iter()
        .find(|saved| saved.process.pid == 43)
        .ok_or(Error::NotFound)?;
    assert_eq!(saved.process, root.managed()?.process);
    assert_eq!(saved.known_descendants, vec![member.managed()?.process]);
    step.revision = 2;
    step.execution.as_mut().ok_or(Error::Closed)?.stopped = true;
    connection.execute(
        "INSERT INTO runner_steps VALUES(?1,?2,2,?3,1,?4,1002)",
        params![
            unit.id,
            step.key,
            unit.launch_id,
            serde_json::to_string(&step)?
        ],
    )?;
    assert!(
        verification_roots(&connection)?
            .iter()
            .all(|saved| saved.process.pid != 43)
    );
    connection.execute("DELETE FROM runner_steps WHERE revision=2", [])?;
    connection.execute("UPDATE runner_steps SET unfinished=0", [])?;
    assert!(
        verification_roots(&connection)?
            .iter()
            .all(|saved| saved.process.pid != 43)
    );
    connection.execute("UPDATE runner_steps SET unfinished=1", [])?;
    connection.execute("UPDATE units SET closed=1003", [])?;
    let closed = verification_roots(&connection)?;
    assert!(closed.iter().all(|saved| saved.process.pid != 43));
    assert!(closed.iter().all(|saved| saved.launch_id.is_empty()));
    connection.execute(
        "UPDATE units SET closed=NULL,launch_id='foreign-launch'",
        [],
    )?;
    let replaced = verification_roots(&connection)?;
    assert!(replaced.iter().all(|saved| saved.process.pid != 43));
    assert!(replaced.iter().all(|saved| saved.launch_id.is_empty()));
    Ok(())
}

#[test]
fn lifecycle_retry_accepts_existing_unknown_without_releasing_capacity() -> Result<()> {
    for command in ["stop", "close", "restart"] {
        let mut connection = database()?;
        let unit = live(&mut connection, "unknown-retry")?;
        apply(
            &mut connection,
            Request::Transition {
                unit: unit.id.clone(),
                operation: unit.operation_id.clone(),
                phase: "launch_unknown".into(),
                diagnostic: Some(
                    "Stop evidence is incomplete; the reservation remains held. storage IO failure"
                        .into(),
                ),
            },
            1002,
        )?;
        let mut retry = begin_request("unknown-retry")?;
        retry.command = command.into();
        retry.spec = None;
        let Reply::Accepted { unit: retried, .. } =
            apply(&mut connection, Request::Begin(Box::new(retry)), 1003)?
        else {
            return Err(Error::Closed);
        };
        assert_eq!(retried.launch_id, unit.launch_id);
        assert_ne!(retried.operation_id, unit.operation_id);
        let reservations: u32 =
            connection.query_row("SELECT count(*) FROM unit_reservations", [], |row| {
                row.get(0)
            })?;
        assert_eq!(reservations, 1);
        assert!(recorded(&connection)?.is_empty());
        assert!(
            apply(
                &mut connection,
                Request::Transition {
                    unit: unit.id.clone(),
                    operation: unit.operation_id.clone(),
                    phase: "closed".into(),
                    diagnostic: None,
                },
                1004,
            )
            .is_err(),
            "stale lifecycle operation must remain fenced"
        );
        apply(
            &mut connection,
            Request::Transition {
                unit: unit.id,
                operation: retried.operation_id.clone(),
                phase: if command == "close" {
                    "closed"
                } else {
                    "stopped"
                }
                .into(),
                diagnostic: None,
            },
            1005,
        )?;
        let reservations: u32 =
            connection.query_row("SELECT count(*) FROM unit_reservations", [], |row| {
                row.get(0)
            })?;
        assert_eq!(reservations, u32::from(command == "restart"));
    }
    Ok(())
}

#[test]
fn abort_before_launch_client_is_durable_and_cannot_hide_a_spawn_attempt() -> Result<()> {
    let mut connection = database()?;
    let Reply::Accepted { unit, .. } = apply(
        &mut connection,
        Request::Begin(Box::new(begin_request("abort-intent")?)),
        1000,
    )?
    else {
        return Err(Error::Closed);
    };
    let proof = Request::NotAttempted {
        unit: unit.id.clone(),
        launch: unit.launch_id.clone(),
        revision: unit.revision,
        client: None,
    };
    apply(&mut connection, proof.clone(), 1001)?;
    let saved = snapshot(&connection)?;
    assert_eq!(saved.units[0].phase, "stopped");
    assert_eq!(saved.launches[0].phase, "not_attempted");
    assert!(matches!(
        apply(&mut connection, proof, 1002),
        Err(Error::RevisionChanged)
    ));
    Ok(())
}

#[test]
fn not_attempted_proof_does_not_fail_an_explicit_stop_or_close() -> Result<()> {
    for command in ["stop", "close"] {
        let mut connection = database()?;
        let Reply::Accepted { unit, .. } = apply(
            &mut connection,
            Request::Begin(Box::new(begin_request("unattempted-lifecycle")?)),
            1000,
        )?
        else {
            return Err(Error::Closed);
        };
        apply(
            &mut connection,
            Request::Transition {
                unit: unit.id.clone(),
                operation: unit.operation_id.clone(),
                phase: "launch_unknown".into(),
                diagnostic: None,
            },
            1001,
        )?;
        let mut begin = begin_request("unattempted-lifecycle")?;
        begin.command = command.into();
        begin.spec = None;
        let Reply::Accepted { unit: admitted, .. } =
            apply(&mut connection, Request::Begin(Box::new(begin)), 1002)?
        else {
            return Err(Error::Closed);
        };
        let proof = Request::NotAttempted {
            unit: unit.id.clone(),
            launch: unit.launch_id,
            revision: admitted.revision,
            client: None,
        };
        apply(&mut connection, proof.clone(), 1003)?;
        let (phase, outcome): (String, String) = connection.query_row(
            "SELECT phase,outcome FROM operations WHERE id=?1",
            [&admitted.operation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!((phase.as_str(), outcome.as_str()), ("accepted", "unknown"));
        let saved = snapshot(&connection)?;
        assert_eq!(
            saved
                .jobs
                .iter()
                .find(|job| job.operation == admitted.operation_id)
                .ok_or(Error::NotFound)?
                .phase,
            "accepted"
        );
        assert_eq!(saved.units[0].phase, "stopped");
        assert!(matches!(
            apply(&mut connection, proof, 1004),
            Err(Error::RevisionChanged)
        ));
        apply(
            &mut connection,
            Request::Transition {
                unit: unit.id.clone(),
                operation: admitted.operation_id.clone(),
                phase: if command == "close" {
                    "closed"
                } else {
                    "stopped"
                }
                .into(),
                diagnostic: None,
            },
            1005,
        )?;
        apply(
            &mut connection,
            Request::Complete {
                unit: unit.id,
                operation: admitted.operation_id.clone(),
                command: command.into(),
                result: serde_json::json!({"confirmed":true}),
            },
            1006,
        )?;
        let (phase, outcome): (String, String) = connection.query_row(
            "SELECT phase,outcome FROM operations WHERE id=?1",
            [&admitted.operation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(
            (phase.as_str(), outcome.as_str()),
            ("succeeded", "confirmed")
        );
    }
    Ok(())
}

#[test]
fn retired_terminal_reference_is_fenced_and_repeatable_without_losing_history() -> Result<()> {
    let mut connection = database()?;
    let unit = live(&mut connection, "retired")?;
    let request = Request::RetirePane {
        unit: unit.id.clone(),
        launch: unit.launch_id.clone(),
        pane: unit.pane.clone().ok_or(Error::MigrationRequired)?,
    };
    assert!(matches!(
        apply(&mut connection, request.clone(), 1002),
        Err(Error::RevisionChanged)
    ));
    apply(
        &mut connection,
        Request::Transition {
            unit: unit.id.clone(),
            operation: unit.operation_id.clone(),
            phase: "closed".into(),
            diagnostic: None,
        },
        1003,
    )?;
    let before = recorded(&connection)?;
    assert!(matches!(
        apply(
            &mut connection,
            Request::RetirePane {
                unit: unit.id.clone(),
                launch: "stale-launch".into(),
                pane: unit.pane.clone().ok_or(Error::MigrationRequired)?,
            },
            1004
        ),
        Err(Error::RevisionChanged)
    ));
    apply(&mut connection, request.clone(), 1004)?;
    let retired = select_units(&connection, "id=?1", [&unit.id])?;
    assert!(retired[0].pane.is_none());
    assert_eq!(retired[0].session_id, unit.session_id);
    assert_eq!(recorded(&connection)?[0].record, before[0].record);
    apply(&mut connection, request, 1005)?;
    assert_eq!(
        select_units(&connection, "id=?1", [&unit.id])?[0].revision,
        retired[0].revision
    );
    Ok(())
}

#[test]
fn conversation_epoch_header_binding_does_not_invent_native_history() -> Result<()> {
    let mut connection = database()?;
    let unit = live(&mut connection, "header")?;
    connection.execute("DELETE FROM unit_session_bindings", [])?;
    let root = snapshot(&connection)?.launches[0]
        .root
        .clone()
        .ok_or(Error::NotFound)?;
    apply(
        &mut connection,
        Request::BindSession {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            revision: unit.revision,
            expected: unit.session_id.clone(),
            session: "session-fixture".into(),
            runtime: unit.spec.runtime.clone(),
            pane: "%1".into(),
            root,
            evidence: SessionEvidence::StartingTranscript {
                path: "/fixture/header.jsonl".into(),
                device: 1,
                inode: 2,
            },
        },
        1002,
    )?;
    let state = super::super::conversation::read(&connection, &unit.id, &unit.launch_id)?;
    assert!(state.transcript_bound);
    assert!(!state.input_seen);
    assert!(state.first_input());
    assert_eq!(snapshot(&connection)?.units[0].conversation_revision, 0);
    connection.execute_batch(SCHEMA)?;
    assert!(
        super::super::conversation::read(&connection, &unit.id, &unit.launch_id)?.first_input()
    );
    Ok(())
}

#[test]
fn conversation_epoch_clear_does_not_import_prior_input_or_source() -> Result<()> {
    let mut connection = database()?;
    let unit = live(&mut connection, "cleared")?;
    super::super::conversation::record_input(&connection, &unit.launch_id)?;
    connection.execute("INSERT INTO runtime_observations VALUES(?1,?2,?3,'fixture',?4,0,'{\"complete\":true,\"submitted_at\":1001}')", params![unit.id, unit.launch_id, unit.session_id, db(unit.revision)?])?;
    connection.execute("INSERT INTO runtime_transcript_events VALUES(?1,?2,'original-user','{\"kind\":\"user\",\"text\":\"preserve original history\"}',0)", params![unit.id, unit.launch_id])?;
    let root = snapshot(&connection)?.launches[0]
        .root
        .clone()
        .ok_or(Error::NotFound)?;
    apply(
        &mut connection,
        Request::BindSession {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            revision: unit.revision,
            expected: unit.session_id.clone(),
            session: "cleared-session".into(),
            runtime: unit.spec.runtime.clone(),
            pane: "%1".into(),
            root,
            evidence: SessionEvidence::ClearingHook,
        },
        1002,
    )?;
    let state = super::super::conversation::read(&connection, &unit.id, &unit.launch_id)?;
    assert!(state.first_input());
    assert!(!state.input_seen);
    assert!(!state.transcript_bound);
    assert_eq!(snapshot(&connection)?.units[0].conversation_revision, 1);
    connection.execute_batch(SCHEMA)?;
    assert!(
        super::super::conversation::read(&connection, &unit.id, &unit.launch_id)?.first_input()
    );
    super::super::conversation::record_input(&connection, &unit.launch_id)?;
    assert!(
        !super::super::conversation::read(&connection, &unit.id, &unit.launch_id)?.first_input()
    );
    Ok(())
}

#[test]
fn fresh_conversation_boundary_survives_input_and_excludes_resumes() -> Result<()> {
    let mut connection = database()?;
    let request = begin_request("fixture")?;
    let Reply::Accepted { unit, launch, .. } =
        apply(&mut connection, Request::Begin(Box::new(request)), 1000)?
    else {
        return Err(Error::Closed);
    };
    let state = |connection: &Connection| {
        super::super::conversation::read(connection, &unit.id, &launch.id)
    };
    assert!(state(&connection)?.first_input());
    for spec in [
        serde_json::json!({"launch":{"mode":"tui","resume_id":"expected"}}),
        serde_json::json!({"launch":{"mode":"tui","prompt":"initial input"}}),
        serde_json::json!({"launch":{"mode":"exec"}}),
        serde_json::json!({"runner":{"program":"fixture"},"launch":{"mode":"tui"}}),
    ] {
        connection.execute("UPDATE unit_jobs SET spec=?1", [spec.to_string()])?;
        assert!(!state(&connection)?.first_input());
    }
    connection.execute(
        "UPDATE unit_jobs SET spec=?1",
        [serde_json::json!({"launch":{"mode":"tui"}}).to_string()],
    )?;
    connection.execute("DELETE FROM unit_fresh_launches", [])?;
    for command in ["restart", "adopt"] {
        connection.execute("UPDATE unit_jobs SET command=?1", [command])?;
        assert!(!state(&connection)?.first_input());
    }
    connection.execute("UPDATE unit_jobs SET command='start'", [])?;
    assert!(state(&connection)?.first_input());
    super::super::conversation::record_input(&connection, &launch.id)?;
    assert!(state(&connection)?.input_seen);
    assert!(!state(&connection)?.first_input());
    connection.execute_batch(SCHEMA)?;
    assert!(!state(&connection)?.first_input());
    Ok(())
}

#[test]
fn unused_launch_restart_preserves_assigned_identity_without_resume() -> Result<()> {
    for assigned in [false, true] {
        let mut connection = database()?;
        let unit = live(&mut connection, "unused")?;
        connection.execute("DELETE FROM unit_session_bindings", [])?;
        if !assigned {
            connection.execute("UPDATE units SET session_id=NULL", [])?;
        }
        let mut restart = begin_request("unused")?;
        restart.command = "restart".into();
        restart.spec = None;
        let result = apply(&mut connection, Request::Begin(Box::new(restart)), 1002)?;
        assert!(matches!(result, Reply::Accepted { .. }));
        let saved = snapshot(&connection)?;
        let job = saved
            .jobs
            .iter()
            .find(|job| job.command == "restart")
            .ok_or(Error::NotFound)?;
        assert!(job.spec.launch.resume_id.is_none());
        assert_eq!(
            job.spec.launch.session_id,
            if assigned { unit.session_id } else { None }
        );
    }
    Ok(())
}

#[test]
fn old_launch_proof_and_observed_history_fail_closed_when_absent() -> Result<()> {
    let mut connection = database()?;
    let unit = live(&mut connection, "legacy")?;
    connection.execute("DELETE FROM unit_conversation_facts", [])?;
    connection.execute("DELETE FROM unit_session_bindings", [])?;
    connection.execute("DELETE FROM unit_fresh_launches", [])?;
    let state = |connection: &Connection| {
        super::super::conversation::read(connection, &unit.id, &unit.launch_id)
    };
    assert!(state(&connection)?.first_input());
    connection.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES('observed','runtime.observed',?1,2,'public',?2,1001)", params![unit.id, serde_json::json!({"launch":unit.launch_id,"complete":true,"events":0}).to_string()])?;
    assert!(state(&connection)?.history_seen);
    assert!(!state(&connection)?.transcript_bound);
    assert!(!state(&connection)?.first_input());
    connection.execute("DELETE FROM events", [])?;
    assert!(!state(&connection)?.fresh_launch);
    assert!(!state(&connection)?.first_input());
    Ok(())
}

#[test]
fn close_preserves_pending_and_unknown_input_during_lifecycle_intent() -> Result<()> {
    for status in ["pending", "delivery_unknown"] {
        let mut connection = database()?;
        let unit = live(&mut connection, "preserved")?;
        let payload = serde_json::json!({"messages":[{"id":"message","text":"retained work","status":status}]}).to_string();
        connection.execute(
            "INSERT INTO delivery_queues VALUES(?1,1,?2)",
            params![unit.id, payload],
        )?;
        let mut close = begin_request("preserved")?;
        close.command = "close".into();
        close.spec = None;
        assert!(matches!(
            apply(&mut connection, Request::Begin(Box::new(close)), 1002)?,
            Reply::Accepted { .. }
        ));
        let after = snapshot(&connection)?;
        assert_eq!(after.units[0].revision, unit.revision + 1);
        assert_eq!(after.units[0].phase, "stop_intent");
        let saved: String =
            connection.query_row("SELECT payload FROM delivery_queues", [], |row| row.get(0))?;
        assert_eq!(saved, payload);
    }
    Ok(())
}

#[test]
fn close_archives_unsettled_queue_without_retargeting_or_confirming_it() -> Result<()> {
    for status in ["pending", "delivery_unknown"] {
        let mut connection = database()?;
        let unit = live(&mut connection, "archived-input")?;
        let payload = serde_json::json!({"unit":unit.id,"revision":1,"messages":[{"id":"message","text":"retained work","attachments":[],"status":status,"created":1000,"operation":unit.operation_id,"draft":false,"conversation_revision":0}]}).to_string();
        connection.execute(
            "INSERT INTO delivery_queues VALUES(?1,1,?2)",
            params![unit.id, payload],
        )?;
        let mut close = begin_request("archived-input")?;
        close.command = "close".into();
        close.spec = None;
        let Reply::Accepted { unit: closing, .. } =
            apply(&mut connection, Request::Begin(Box::new(close)), 1002)?
        else {
            return Err(Error::NotFound);
        };
        apply(
            &mut connection,
            Request::Transition {
                unit: closing.id.clone(),
                operation: closing.operation_id.clone(),
                phase: "closed".into(),
                diagnostic: None,
            },
            1003,
        )?;
        let snapshot = snapshot(&connection)?;
        assert_eq!(snapshot.units[0].session_id, unit.session_id);
        assert_eq!(snapshot.units[0].launch_id, unit.launch_id);
        assert_eq!(snapshot.units[0].phase, "closed");
        assert!(
            snapshot
                .jobs
                .iter()
                .any(|job| job.operation == closing.operation_id)
        );
        let record = &recorded(&connection)?[0].record;
        assert_eq!(record["unit_id"], unit.id);
        assert_eq!(record["delivery_unsettled"], status == "pending");
        let saved: String =
            connection.query_row("SELECT payload FROM delivery_queues", [], |row| row.get(0))?;
        assert_eq!(saved, payload);
        assert_eq!(
            crate::delivery::store::queue(&connection, &unit.id)?.messages[0].status,
            status
        );
    }
    Ok(())
}

#[test]
fn superseded_jobs_are_retired_and_runnable_jobs_are_kept() -> Result<()> {
    let mut connection = database()?;
    let mut operations = Vec::new();
    for name in ["orphan", "runnable", "inert"] {
        let mut request = begin_request(name)?;
        request.slots = 3;
        let Reply::Accepted { unit, .. } =
            apply(&mut connection, Request::Begin(Box::new(request)), 1000)?
        else {
            return Err(Error::Closed);
        };
        if name != "inert" {
            apply(
                &mut connection,
                Request::JobPhase {
                    operation: unit.operation_id.clone(),
                    from: "accepted".into(),
                    phase: "ready".into(),
                },
                1001,
            )?;
        }
        operations.push((unit.id, unit.operation_id));
    }
    connection.execute(
        "UPDATE units SET operation_id='op-later' WHERE id=?1",
        [&operations[0].0],
    )?;
    apply(&mut connection, Request::RetireJobs, 1002)?;
    let phase = |connection: &Connection, operation: &str| -> Result<(String, String, String)> {
        Ok(connection.query_row(
            "SELECT j.phase,o.phase,o.outcome FROM unit_jobs j JOIN operations o ON o.id=j.operation WHERE j.operation=?1",
            [operation],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?)
    };
    assert_eq!(
        phase(&connection, &operations[0].1)?,
        ("cancelled".into(), "failed".into(), "not_attempted".into())
    );
    assert_eq!(phase(&connection, &operations[1].1)?.0, "ready");
    assert_eq!(phase(&connection, &operations[2].1)?.0, "accepted");
    let events = |connection: &Connection| -> Result<u64> {
        Ok(connection.query_row("SELECT count(*) FROM events", [], |row| unsigned(row, 0))?)
    };
    let before = events(&connection)?;
    apply(&mut connection, Request::RetireJobs, 1003)?;
    assert_eq!(events(&connection)?, before);
    assert_eq!(phase(&connection, &operations[1].1)?.0, "ready");
    let pending: u64 = connection.query_row(
        "SELECT count(*) FROM operations WHERE id=?1 AND (phase NOT IN ('succeeded','failed','cancelled') OR outcome='unknown')",
        [&operations[0].1],
        |row| unsigned(row, 0),
    )?;
    assert_eq!(pending, 0);
    Ok(())
}
