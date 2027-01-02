use super::*;
use crate::{
    moves,
    units::{conversation, move_hooks},
};
use serde_json::json;

fn established() -> Result<(Connection, Unit)> {
    bound(true)
}

fn move_database() -> Result<Connection> {
    let db = database()?;
    db.execute_batch("PRAGMA foreign_keys=ON")?;
    db.execute_batch(moves::store::SCHEMA)?;
    db.execute_batch(crate::sessions::SCHEMA)?;
    db.execute_batch(move_hooks::imports::SCHEMA)?;
    Ok(db)
}

fn reserved(destination: &moves::Record) -> Result<Connection> {
    let db = move_database()?;
    db.execute(
        "INSERT INTO move_reservations VALUES(?1,?2,9000)",
        params![destination.binding.id, destination.name],
    )?;
    Ok(db)
}

fn bound(history: bool) -> Result<(Connection, Unit)> {
    let mut db = move_database()?;
    let mut unit = live(&mut db, "moving-conversation")?;
    let root = snapshot(&db)?
        .launches
        .remove(0)
        .root
        .ok_or(Error::NotFound)?;
    for evidence in [
        SessionEvidence::ClearingHook,
        SessionEvidence::StartingTranscript {
            path: "/fixture/current.jsonl".into(),
            device: 1,
            inode: 2,
        },
    ] {
        apply(
            &mut db,
            Request::BindSession {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                revision: unit.revision,
                expected: unit.session_id.clone(),
                session: "current-session".into(),
                runtime: unit.spec.runtime.clone(),
                pane: "%1".into(),
                root: root.clone(),
                evidence,
            },
            1002,
        )?;
        unit = snapshot(&db)?.units.remove(0);
    }
    if history {
        conversation::record_input(&db, &unit.launch_id)?;
        conversation::record_history(&db, &unit.launch_id)?;
    }
    assert_eq!(unit.conversation_revision, 1);
    Ok((db, unit))
}

fn move_request(unit: &Unit) -> moves::Create {
    moves::Create {
        binding: moves::Binding {
            id: "move-fixture".into(),
            unit: unit.id.clone(),
            source: "local".into(),
            destination: "remote".into(),
            source_generation: "generation".into(),
            destination_generation: "remote-generation".into(),
            source_launch: unit.launch_id.clone(),
        },
        role: moves::Role::Source,
        driver: moves::Driver {
            host: "local".into(),
            operation: "op-move".into(),
            service_generation: "service".into(),
            epoch: 1,
            beat: 0,
        },
        spec: json!({"unit":unit,"session_id":unit.session_id,"destination_session_id":unit.session_id,"strategy":"resume","conversation":{"revision":0,"session_id":null,"input_seen":false,"history_seen":false,"transcript_bound":false}}),
        report: json!({"verdict":"ok"}),
        expected_unit_revision: Some(unit.revision),
        destination_name: "moved-conversation".into(),
        slots: 10,
    }
}

fn create_source(db: &mut Connection, unit: &Unit) -> Result<moves::Record> {
    let request = moves::Request::Create(Box::new(move_request(unit)));
    let moves::Reply::Record(record) = moves::store::apply(db, request.clone(), 1003)? else {
        return Err(Error::NotFound);
    };
    let moves::Reply::Record(replayed) = moves::store::apply(db, request, 1004)? else {
        return Err(Error::NotFound);
    };
    assert_eq!(record.spec, replayed.spec);
    Ok(*record)
}

#[test]
fn move_captures_writer_owned_conversation_facts() -> Result<()> {
    let (mut db, unit) = established()?;
    let record = create_source(&mut db, &unit)?;
    assert_eq!(
        record.spec["conversation"],
        json!({"revision":1,"session_id":"current-session","input_seen":true,"history_seen":true,"transcript_bound":true})
    );
    Ok(())
}

#[test]
fn move_import_preserves_revision_and_consumption_without_local_binding() -> Result<()> {
    let (mut source_db, unit) = established()?;
    crate::titles::rename(&source_db, &unit.id, Some("Named late".into()), 1002)?;
    let mut source = create_source(&mut source_db, &unit)?;
    source.spec["conversation"] = json!({"revision":1,"session_id":"current-session","input_seen":true,"history_seen":true,"transcript_bound":true});
    let mut destination = source.clone();
    destination.role = moves::Role::Destination;
    destination.state = moves::State::Prepared;
    destination.name = "moved-conversation".into();
    let mut db = reserved(&destination)?;
    let tx = db.transaction()?;
    move_hooks::import_move(&tx, &source, &destination, 1005)?;
    tx.commit()?;
    let imported = snapshot(&db)?.units.remove(0);
    assert_eq!(imported.conversation_revision, 1);
    let key = crate::titles::key(&db, &imported.id)?;
    let title = crate::titles::read(&db, &imported.id, &key)?;
    assert_eq!(title["title"], "Named late", "the lease carries the title");
    let state = conversation::read(&db, &imported.id, &imported.launch_id)?;
    assert!(state.input_seen && state.history_seen);
    assert!(!state.transcript_bound && !state.first_input());
    Ok(())
}

#[test]
fn returning_runner_cannot_retry_a_failed_server_turn_as_exec() -> Result<()> {
    use crate::{runtimes::RunnerLaunch, units::steps};
    let (mut source_db, unit) = established()?;
    let source = create_source(&mut source_db, &unit)?;
    let mut destination = source.clone();
    destination.role = moves::Role::Destination;
    let mut db = reserved(&destination)?;
    let tx = db.transaction()?;
    move_hooks::import_move(&tx, &source, &destination, 1005)?;
    let mut step: steps::Step = serde_json::from_value(json!({
        "unit_id":unit.id, "launch_id":unit.launch_id, "key":"agent", "runtime":"codex",
        "session_id":"11111111-2222-4333-8444-555555555555", "revision":1,
        "phase":"finished", "result":{"exit":0}, "runner":{"mode":"exec"}
    }))?;
    let mut carry = moves::Carry {
        steps: vec![step.clone()],
        decisions: vec![],
        remote_reported: vec![],
    };
    move_hooks::import_carry(&tx, &source, &carry, 1005)?;
    step.revision += 1;
    step.result = Some(json!({"exit":1}));
    step.runner = Some(RunnerLaunch::AppServer {
        origin: step.launch_id.clone(),
        recovery_turn: Some("failed".into()),
    });
    step.prepare_move();
    carry.steps = vec![step];
    move_hooks::import_carry(&tx, &source, &carry, 1006)?;
    tx.commit()?;
    let saved = steps::apply(
        &mut db,
        steps::Request::Read {
            unit: unit.id,
            key: "agent".into(),
        },
        1007,
    )?
    .ok_or(Error::NotFound)?;
    assert!(!RunnerLaunch::can_retry(&saved));
    Ok(())
}

#[test]
fn exact_move_launch_preserves_conversation_facts() -> Result<()> {
    let (mut db, unit) = established()?;
    let record = create_source(&mut db, &unit)?;
    db.execute("UPDATE units SET phase='stopped' WHERE id=?1", [&unit.id])?;
    let mut spec = unit.spec.clone();
    spec.launch.session_id = unit.session_id.clone();
    spec.launch.resume_id = unit.session_id.clone();
    let launch = crate::units::new_launch_id()?;
    let tx = db.transaction()?;
    let (moved, replacement) = move_hooks::move_launch(
        &tx,
        &record,
        "moved-conversation",
        &launch,
        &spec,
        false,
        1006,
    )?;
    tx.commit()?;
    let saved = snapshot(&db)?;
    let previous = saved
        .launches
        .iter()
        .find(|row| Some(&row.id) == replacement.previous.as_ref())
        .ok_or(Error::NotFound)?;
    assert_eq!(
        previous.root.as_ref().ok_or(Error::NotFound)?.launch_id,
        unit.launch_id
    );
    assert_eq!(moved.conversation_revision, 1);
    let state = conversation::read(&db, &moved.id, &launch)?;
    assert!(state.input_seen && state.history_seen);
    assert!(!state.transcript_bound && !state.first_input());
    Ok(())
}

fn intent(
    db: &mut Connection,
    record: &moves::Record,
    phase: moves::Phase,
    to: moves::State,
    evidence: moves::Evidence,
) -> Result<(moves::Step, u64)> {
    let now = if to == moves::State::Expired {
        record.expires.ok_or(Error::NotFound)?
    } else if to == moves::State::Aborted {
        1015
    } else {
        1006
    };
    let step = moves::Step {
        key: moves::StepKey {
            move_id: record.binding.id.clone(),
            role: record.role,
            phase,
            phase_epoch: 1,
        },
        driver: record.driver.clone(),
        expected_revision: record.revision,
        to,
        launch_id: (to == moves::State::Starting)
            .then(crate::units::new_launch_id)
            .transpose()?,
        evidence,
    };
    moves::store::apply(db, moves::Request::Intent(Box::new(step.clone())), now)?;
    Ok((step, now))
}

fn advance(
    db: &mut Connection,
    record: &moves::Record,
    phase: moves::Phase,
    to: moves::State,
    evidence: moves::Evidence,
) -> Result<moves::Record> {
    let (step, now) = intent(db, record, phase, to, evidence.clone())?;
    moves::store::apply(
        db,
        moves::Request::Resolve {
            key: step.key,
            driver: step.driver,
            outcome: moves::Outcome::Completed,
            failure: None,
            evidence: Box::new(evidence),
        },
        now + 1,
    )?;
    let moves::Reply::Record(record) = moves::store::apply(
        db,
        moves::Request::Read {
            id: record.binding.id.clone(),
            role: record.role,
        },
        now + 2,
    )?
    else {
        return Err(Error::NotFound);
    };
    Ok(*record)
}

#[test]
fn freeze_refreshes_monotone_facts_and_refuses_changed_conversations() -> Result<()> {
    for changed in [false, true] {
        let (mut db, unit) = bound(false)?;
        let record = create_source(&mut db, &unit)?;
        assert_eq!(record.spec["conversation"]["input_seen"], false);
        let record = advance(
            &mut db,
            &record,
            moves::Phase::Quiesce,
            moves::State::Quiescing,
            moves::Evidence::None,
        )?;
        conversation::record_input(&db, &unit.launch_id)?;
        conversation::record_history(&db, &unit.launch_id)?;
        if changed {
            db.execute(
                "UPDATE unit_conversation_generations SET revision=revision+1 WHERE unit=?1",
                [&unit.id],
            )?;
        }
        let frozen = advance(
            &mut db,
            &record,
            moves::Phase::Freeze,
            moves::State::Frozen,
            moves::Evidence::Frozen(moves::FreezeProof {
                launch: unit.launch_id,
                process_identity: "process-fixture".into(),
                source_stopped_at: 1006,
                session_quiescent_at: 1007,
                stopped_processes: vec![],
            }),
        );
        if changed {
            assert!(matches!(frozen, Err(Error::RevisionChanged)));
        } else {
            let frozen = frozen?;
            assert_eq!(frozen.spec["conversation"]["revision"], 1);
            assert_eq!(frozen.spec["conversation"]["input_seen"], true);
            assert_eq!(frozen.spec["conversation"]["history_seen"], true);
        }
    }
    Ok(())
}

#[test]
fn fresh_move_advances_revision_and_rollback_restores_original_facts() -> Result<()> {
    for strategy in ["fresh", "handoff"] {
        for expected in [None, Some("expected-destination")] {
            let (mut db, unit) = established()?;
            let mut record = create_source(&mut db, &unit)?;
            record.spec["strategy"] = json!(strategy);
            record.spec["destination_session_id"] = json!(expected);
            db.execute("UPDATE units SET phase='stopped' WHERE id=?1", [&unit.id])?;
            let mut spec = unit.spec.clone();
            spec.launch.session_id = expected.map(str::to_owned);
            spec.launch.resume_id = None;
            let launch = crate::units::new_launch_id()?;
            let tx = db.transaction()?;
            let (moved, _) = move_hooks::move_launch(
                &tx,
                &record,
                "moved-conversation",
                &launch,
                &spec,
                false,
                1006,
            )?;
            tx.commit()?;
            assert_eq!(moved.conversation_revision, 2);
            assert_eq!(moved.session_id.as_deref(), expected);
            let state = conversation::read(&db, &moved.id, &launch)?;
            assert!(state.unused_launch());
            assert!(!state.input_seen && !state.history_seen && !state.transcript_bound);
            let tx = db.transaction()?;
            let (same, _) = move_hooks::move_launch(
                &tx,
                &record,
                "moved-conversation",
                &launch,
                &spec,
                false,
                1007,
            )?;
            tx.commit()?;
            assert_eq!(same.conversation_revision, 2);
            db.execute("UPDATE units SET phase='stopped' WHERE id=?1", [&unit.id])?;
            spec.launch.session_id = unit.session_id.clone();
            spec.launch.resume_id = unit.session_id.clone();
            let rollback = crate::units::new_launch_id()?;
            let tx = db.transaction()?;
            let (restored, _) =
                move_hooks::move_launch(&tx, &record, &unit.name, &rollback, &spec, true, 1008)?;
            tx.commit()?;
            assert_eq!(restored.conversation_revision, 1);
            assert_eq!(restored.session_id, unit.session_id);
            let state = conversation::read(&db, &unit.id, &rollback)?;
            assert!(state.input_seen && state.history_seen);
            assert!(!state.first_input() && !state.transcript_bound);
            let original:(bool,bool)=db.query_row("SELECT input_seen,history_seen FROM unit_conversation_facts WHERE launch=?1 AND revision=1",[&unit.launch_id],|row|Ok((row.get(0)?,row.get(1)?)))?;
            assert_eq!(original, (true, true));
        }
    }
    Ok(())
}

fn former_host(source: &moves::Record, destination: &moves::Record) -> Result<Connection> {
    let mut db = reserved(destination)?;
    let tx = db.transaction()?;
    move_hooks::import_move(&tx, source, destination, 1005)?;
    let mut committed = destination.clone();
    committed.state = moves::State::Committed;
    moves::store::transition::finish(&tx, &committed, 1005)?;
    tx.commit()?;
    db.execute(
        "UPDATE units SET phase='closed',closed=1006 WHERE id=?1",
        [&source.binding.unit],
    )?;
    db.execute(
        "INSERT INTO move_reservations VALUES('move-return',?1,9000)",
        [&destination.name],
    )?;
    Ok(db)
}

#[test]
fn returning_move_refuses_older_or_missing_conversation_snapshot() -> Result<()> {
    for missing in [false, true] {
        let (mut source_db, unit) = established()?;
        let mut source = create_source(&mut source_db, &unit)?;
        let mut destination = source.clone();
        destination.role = moves::Role::Destination;
        destination.name = "moved-conversation".into();
        let mut db = former_host(&source, &destination)?;
        db.execute(
            "UPDATE unit_conversation_generations SET revision=4 WHERE unit=?1",
            [&unit.id],
        )?;
        source.binding.id = "move-return".into();
        destination.binding = source.binding.clone();
        if missing {
            source
                .spec
                .as_object_mut()
                .ok_or(Error::Refused)?
                .remove("conversation");
        }
        let tx = db.transaction()?;
        let result = move_hooks::import_move(&tx, &source, &destination, 1007);
        assert!(if missing {
            matches!(
                result,
                Err(Error::InvalidRequest("move_conversation_unavailable"))
            )
        } else {
            matches!(result, Err(Error::RevisionChanged))
        });
        tx.rollback()?;
        assert_eq!(conversation::revision(&db, &unit.id)?, 4);
        assert!(select_units(&db, "id=?1", [&unit.id])?[0].closed.is_some());
        let retained:(bool,bool)=db.query_row("SELECT input_seen,history_seen FROM unit_conversation_facts WHERE launch=?1 AND revision=1",[&unit.launch_id],|row|Ok((row.get(0)?,row.get(1)?)))?;
        assert_eq!(retained, (true, true));
    }
    Ok(())
}

#[test]
fn returning_same_revision_preserves_retained_input_and_history() -> Result<()> {
    let (mut source_db, unit) = established()?;
    let mut source = create_source(&mut source_db, &unit)?;
    let mut destination = source.clone();
    destination.role = moves::Role::Destination;
    destination.name = "moved-conversation".into();
    let mut db = former_host(&source, &destination)?;
    source.binding.id = "move-return".into();
    destination.binding = source.binding.clone();
    source.spec["conversation"]["input_seen"] = json!(false);
    source.spec["conversation"]["history_seen"] = json!(false);
    let tx = db.transaction()?;
    move_hooks::import_move(&tx, &source, &destination, 1007)?;
    tx.commit()?;
    let state = conversation::read(&db, &unit.id, &unit.launch_id)?;
    assert!(state.input_seen && state.history_seen);
    assert!(!state.first_input() && !state.transcript_bound);
    Ok(())
}

#[test]
fn aborted_return_keeps_the_previous_launch_and_its_conversation() -> Result<()> {
    let (mut source_db, unit) = established()?;
    let mut source = create_source(&mut source_db, &unit)?;
    let mut destination = source.clone();
    destination.role = moves::Role::Destination;
    source.spec["conversation"]["input_seen"] = json!(false);
    let mut db = former_host(&source, &destination)?;
    let sessions = retained(&db, &unit.id)?;
    db.execute("UPDATE units SET pane='%1' WHERE id=?1", [&unit.id])?;
    source.binding.id = "move-return".into();
    destination.binding = source.binding.clone();
    source.spec["conversation"]["input_seen"] = json!(true);
    let tx = db.transaction()?;
    move_hooks::import_move(&tx, &source, &destination, 1007)?;
    assert!(conversation::read(&tx, &unit.id, &unit.launch_id)?.input_seen);
    let imported = snapshot(&tx)?.units;
    let mut aborted = source.clone();
    aborted.state = moves::State::Aborted;
    moves::store::transition::finish(&tx, &aborted, 1008)?;
    assert_eq!(json!(snapshot(&tx)?.units), json!(imported));
    assert!(conversation::read(&tx, &unit.id, &unit.launch_id)?.input_seen);
    let launch = crate::units::new_launch_id()?;
    let mut spec = unit.spec.clone();
    spec.launch.session_id = unit.session_id.clone();
    spec.launch.resume_id = unit.session_id.clone();
    let (intent, _) =
        move_hooks::move_launch(&tx, &source, &unit.name, &launch, &spec, false, 1009)?;
    tx.commit()?;
    let rejected = Request::NotAttempted {
        unit: unit.id.clone(),
        launch: launch.clone(),
        revision: intent.revision,
        client: None,
    };
    apply(&mut db, rejected, 1010)?;
    close(&mut db, &intent, None, 1011)?;
    let tx = db.transaction()?;
    destination.destination_launch = Some(launch);
    destination.state = moves::State::Aborted;
    moves::store::transition::finish(&tx, &destination, 1012)?;
    tx.commit()?;
    assert!(read::launch(&db, &unit.id, &unit.launch_id)?.is_some());
    let former = select_units(&db, "id=?1", [&unit.id])?
        .pop()
        .ok_or(Error::NotFound)?;
    assert_eq!(former.pane.as_deref(), Some("%1"));
    assert_eq!(retained(&db, &unit.id)?, sessions);
    let original = conversation::read(&db, &unit.id, &unit.launch_id)?;
    assert!(!original.input_seen && original.history_seen);
    Ok(())
}

#[test]
fn legacy_source_capture_requires_matching_retained_conversation_revision() -> Result<()> {
    for changed in [false, true] {
        let (mut db, unit) = established()?;
        let mut record = create_source(&mut db, &unit)?;
        record
            .spec
            .as_object_mut()
            .ok_or(Error::Refused)?
            .remove("conversation");
        if changed {
            record.spec["unit"]["conversation_revision"] = json!(0);
        }
        db.execute(
            "UPDATE move_records SET payload=?1 WHERE id=?2 AND role='source'",
            params![serde_json::to_string(&record)?, record.binding.id],
        )?;
        let record = advance(
            &mut db,
            &record,
            moves::Phase::Quiesce,
            moves::State::Quiescing,
            moves::Evidence::None,
        )?;
        let result = advance(
            &mut db,
            &record,
            moves::Phase::Freeze,
            moves::State::Frozen,
            moves::Evidence::Frozen(moves::FreezeProof {
                launch: unit.launch_id,
                process_identity: "process-fixture".into(),
                source_stopped_at: 1006,
                session_quiescent_at: 1007,
                stopped_processes: vec![],
            }),
        );
        if changed {
            assert!(matches!(result, Err(Error::RevisionChanged)));
        } else {
            let captured = result?;
            assert_eq!(captured.spec["conversation"]["revision"], 1);
            assert_eq!(captured.spec["conversation"]["input_seen"], true);
            assert_eq!(captured.spec["conversation"]["history_seen"], true);
        }
    }
    Ok(())
}

#[test]
fn guarded_restart_requires_the_current_launch_and_conversation() -> Result<()> {
    let (mut db, unit) = established()?;
    let mut request = begin_request(&unit.name)?;
    request.command = "restart".into();
    request.dry_run = true;
    for (launch, revision) in [
        ("stale", "1"),
        (&unit.launch_id, "0"),
        (&unit.launch_id, "1"),
    ] {
        request.payload = json!({"arguments":{"target":unit.id,"launch_id":launch,"conversation_revision":revision}});
        let result = begin(&mut db, request.clone(), 1003);
        if launch == unit.launch_id && revision == "1" {
            assert!(matches!(result, Ok(Reply::Validated)));
        } else {
            assert!(matches!(result, Err(Error::RevisionChanged)));
        }
    }
    Ok(())
}

#[test]
fn guarded_changes_preserve_pending_settings() -> Result<()> {
    use crate::observations::{Fence, policy};

    let (mut db, unit) = established()?;
    let mut restart = begin_request(&unit.name)?;
    restart.command = "restart".into();
    restart.dry_run = true;
    let change = |args| -> Result<policy::Request> {
        Ok(policy::Request::Queue(Box::new(policy::Change {
            fence: Fence {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                session: unit.session_id.clone(),
                unit_revision: unit.revision,
                revision: 0,
            },
            authorization: restart.authorization.clone(),
            generation: restart.generation.clone(),
            key: RequestKey::generate(1003)?,
            spec: unit.spec.clone(),
            limits: json!({}),
            apply: "next-restart".into(),
            payload: json!({"arguments":args}),
            dry_run: false,
        })))
    };
    assert!(matches!(
        policy::apply(&mut db, change(json!({"conversation_revision":"0"}))?, 1003),
        Err(Error::RevisionChanged)
    ));
    assert!(matches!(
        policy::apply(&mut db, change(json!({"launch_id":"earlier"}))?, 1003),
        Err(Error::RevisionChanged)
    ));
    assert!(matches!(
        policy::apply(&mut db, change(json!({"conversation_revision":"1"}))?, 1003)?,
        policy::Reply::Queued { .. }
    ));
    for args in [
        json!({"launch_id":unit.launch_id}),
        json!({"conversation_revision":"1"}),
    ] {
        assert!(matches!(
            policy::apply(&mut db, change(args.clone())?, 1003),
            Err(Error::StoreBusy)
        ));
        let mut request = restart.clone();
        request.payload = json!({"arguments":args});
        assert!(matches!(
            begin(&mut db, request, 1003),
            Err(Error::InvalidRequest("pending_settings"))
        ));
    }
    assert!(matches!(begin(&mut db, restart, 1003)?, Reply::Validated));
    Ok(())
}

#[test]
fn lifecycle_review_matches_phase_and_native_session_at_admission() -> Result<()> {
    let (mut db, unit) = established()?;
    let mut request = begin_request(&unit.name)?;
    request.dry_run = true;
    for phase in ["live", "stopped"] {
        db.execute("UPDATE units SET phase=?1", [phase])?;
        for command in ["stop", "restart", "close"] {
            request.command = command.into();
            for (seen, session) in [
                ("live", "current-session"),
                ("stopped", "current-session"),
                (phase, "other"),
            ] {
                request.payload = json!({"arguments":{"target":unit.id,"launch_id":unit.launch_id,"conversation_revision":"1","expected_phase":seen,"expected_session":session}});
                let result = begin(&mut db, request.clone(), 1003);
                if seen == phase && session == "current-session" {
                    assert!(matches!(result?, Reply::Validated));
                } else {
                    assert!(matches!(result, Err(Error::RevisionChanged)));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn stored_weight_neither_limits_nor_blocks_launches() -> Result<()> {
    let mut connection = database()?;
    connection.execute_batch(
        "DROP TABLE unit_reservations;
         DROP TABLE move_reservations;
         CREATE TABLE unit_reservations(unit_id TEXT PRIMARY KEY REFERENCES units(id),weight TEXT,created_at INTEGER NOT NULL);
         CREATE TABLE move_reservations(move_id TEXT PRIMARY KEY,name TEXT NOT NULL UNIQUE,weight TEXT,expires_at INTEGER NOT NULL);",
    )?;
    let mut start = |name: &str| -> Result<Reply> {
        let mut request = begin_request(name)?;
        request.slots = 3;
        let reply = apply(&mut connection, Request::Begin(Box::new(request)), 1000);
        connection.execute_batch(
            "UPDATE units SET spec=json_set(spec,'$.weight','heavy');
             UPDATE unit_reservations SET weight='heavy';
             INSERT OR IGNORE INTO move_reservations VALUES('move','landing','heavy',2000);",
        )?;
        reply
    };
    start("first")?;
    start("second")?;
    assert!(matches!(
        start("third"),
        Err(Error::InvalidRequest("no_capacity"))
    ));
    for unit in snapshot(&connection)?.units {
        assert!(serde_json::to_value(unit.spec)?.get("weight").is_none());
    }
    Ok(())
}

fn close(db: &mut Connection, unit: &Unit, diagnostic: Option<String>, now: u64) -> Result<()> {
    let close = Request::Transition {
        unit: unit.id.clone(),
        operation: unit.operation_id.clone(),
        phase: "closed".into(),
        diagnostic,
    };
    apply(db, close, now)?;
    Ok(())
}

#[test]
fn expiry_restores_receipts_and_capacity_before_and_after_rejected_start() -> Result<()> {
    expired_return(false)?;
    expired_return(true)
}

fn expired_return(rejected: bool) -> Result<()> {
    use moves::{Evidence, Phase::Finalize, State};
    let (mut db, mut unit) = established()?;
    let id = &unit.id;
    let old = session_ops::State {
        remote_reported: (0..4096).map(|i| format!("u-{i:032x}:{i:032x}")).collect(),
        ..Default::default()
    };
    let tx = db.transaction()?;
    session_ops::save(&tx, id, &old)?;
    crate::titles::rename(&tx, id, Some("Original".into()), 1003)?;
    tx.commit()?;
    close(&mut db, &unit, Some("moved to remote".into()), 1003)?;
    db.execute(
        "UPDATE retained_sessions SET ended=observed WHERE unit=?1",
        [id],
    )?;
    let sessions = retained(&db, id)?;
    assert!(!sessions.is_empty());
    let before = select_units(&db, "id=?1", [id])?
        .pop()
        .ok_or(Error::NotFound)?;
    assert_eq!(move_hooks::moved_to(&before), Some("remote"));
    let capacity = move_hooks::capacity(&db, 1003)?;
    assert_eq!(capacity, 0);
    unit.launch_id = crate::units::new_launch_id()?;
    unit.session_id = Some("incoming".into());
    let (mut db, dst) = prepare_import(db, &unit, rejected.then_some("resume"))?;
    let expired = advance(&mut db, &dst, Finalize, State::Expired, Evidence::None)?;
    assert_eq!(move_hooks::capacity(&db, expired.updated)?, capacity);
    assert_eq!(retained(&db, id)?, sessions);
    no_pending_imports(&db)?;
    assert_eq!(json!(select_units(&db, "id=?1", [id])?), json!([before]));
    assert_eq!(
        session_ops::state(&db, id)?.remote_reported,
        old.remote_reported
    );
    assert_eq!(crate::titles::export(&db, id)?["manual"], "Original");
    assert!(read::launch(&db, id, &unit.launch_id)?.is_none());
    let release = steps::Request::MoveRelease {
        unit: id.clone(),
        move_id: expired.binding.id,
    };
    assert!(matches!(
        steps::apply(&mut db, release, 9000),
        Err(Error::NotFound)
    ));
    Ok(())
}

fn failed_stop(db: &mut Connection, now: u64) -> Result<()> {
    let unit = open_units(db)?.pop().ok_or(Error::NotFound)?;
    let request = Request::Transition {
        unit: unit.id,
        operation: unit.operation_id,
        phase: "launch_unknown".into(),
        diagnostic: Some("Stop evidence is incomplete".into()),
    };
    apply(db, request, now)?;
    Ok(())
}

#[test]
fn first_import_after_failed_stop_allows_abort_or_expiry_and_reimport() -> Result<()> {
    use moves::{Evidence, Phase, State};
    let (mut home, unit) = established()?;
    let source = create_source(&mut home, &unit)?;
    let id = &unit.id;
    for (state, rejected) in [
        (State::Aborted, None),
        (State::Expired, None),
        (State::Expired, Some("handoff")),
    ] {
        let (mut db, dst) = prepare_import(move_database()?, &unit, rejected)?;
        failed_stop(&mut db, 1014)?;
        let done = advance(&mut db, &dst, Phase::Finalize, state, Evidence::None)?;
        assert_eq!(done.state, state);
        assert!(move_hooks::lease(&db, id)?.is_none());
        assert_eq!(move_hooks::capacity(&db, done.updated)?, 0);
        no_pending_imports(&db)?;
        let closed = select_units(&db, "id=?1", [id])?
            .pop()
            .ok_or(Error::NotFound)?;
        assert!(closed.closed.is_some());
        assert_eq!(
            move_hooks::moved_to(&closed),
            Some(dst.binding.source.as_str())
        );
        one_close(&db, id)?;
        assert!(session_ops::state(&db, id)?.remote_reported.is_empty());
        assert!(retained(&db, id)?.is_empty());
        let mut source = source.clone();
        source.binding = done.binding;
        next_session(&mut source)?;
        commit_again(&mut db, &source)?;
    }
    Ok(())
}

fn prepare_import(
    mut db: Connection,
    unit: &Unit,
    rejected: Option<&str>,
) -> Result<(Connection, moves::Record)> {
    use moves::{Evidence, Phase, Role, State};
    let id = &unit.id;
    let sessions = retained(&db, id)?;
    let capacity = move_hooks::capacity(&db, 1003)?;
    let mut create = move_request(unit);
    let mut spec = unit.spec.clone();
    if rejected == Some("handoff") {
        create.spec["strategy"] = json!("handoff");
        create.spec["destination_session_id"] = Value::Null;
        spec.launch.session_id = None;
        spec.launch.resume_id = None;
    } else {
        spec.launch.session_id = unit.session_id.clone();
        spec.launch.resume_id = unit.session_id.clone();
    }
    let binding = &mut create.binding;
    std::mem::swap(&mut binding.source, &mut binding.destination);
    std::mem::swap(
        &mut binding.source_generation,
        &mut binding.destination_generation,
    );
    create.driver.host = binding.source.clone();
    create.role = Role::Destination;
    create.spec["conversation"] = json!({"revision":1,"session_id":unit.session_id,"input_seen":true,"history_seen":true,"transcript_bound":true});
    create.spec["display_title"] = json!({"manual":"Incoming","attempts":2});
    let moves::Reply::Record(mut source) =
        moves::store::apply(&mut db, moves::Request::Create(Box::new(create)), 1004)?
    else {
        return Err(Error::NotFound);
    };
    let digest = "a".repeat(64);
    let manifest = Evidence::Manifest {
        sha256: digest.clone(),
        freeze: moves::FreezeProof {
            launch: unit.launch_id.clone(),
            process_identity: "fixture".into(),
            source_stopped_at: 1000,
            session_quiescent_at: 1001,
            stopped_processes: vec![],
        },
    };
    let staged = advance(&mut db, &source, Phase::Transfer, State::Staged, manifest)?;
    source.role = Role::Source;
    source.state = State::Snapshotted;
    source.manifest_sha256 = Some(digest.clone());
    moves::store::apply(&mut db, moves::Request::Peer(source.clone()), 1007)?;
    let import = moves::Request::ImportCarry {
        id: staged.binding.id.clone(),
        driver: staged.driver.clone(),
        carry: moves::Carry {
            steps: vec![],
            decisions: vec![],
            remote_reported: vec![format!("u-new:{:032x}", 4096)],
        },
    };
    moves::store::apply(&mut db, import.clone(), 1008)?;
    moves::store::apply(&mut db, import, 1009)?;
    assert_eq!(retained(&db, id)?.len(), sessions.len() + 1);
    let move_id = staged.binding.id.clone();
    hold_runner(&mut db, &staged, 1010)?;
    assert!(session_ops::state(&db, id)?.has_receipt("u-new", &format!("{:032x}", 4096)));
    let dst = if rejected.is_some() {
        use moves::{
            Request::{Peer, Resolve, UnitLaunch},
            store::apply,
        };
        use std::os::unix::fs::MetadataExt;
        let prepared = Evidence::Prepared {
            workspace_digest: digest.clone(),
            created: vec![],
        };
        let dst = advance(&mut db, &staged, Phase::Prepare, State::Prepared, prepared)?;
        source.state = State::Committing;
        source.revision += 1;
        let fence = moves::FenceProof {
            binding: source.binding.clone(),
            manifest_sha256: digest,
            source_revision: source.revision,
            driver_epoch: source.driver.epoch,
        };
        source.fence = Some(fence.clone());
        apply(&mut db, Peer(source), 1011)?;
        let proof = Evidence::Fence(fence);
        let (step, _) = intent(&mut db, &dst, Phase::Start, State::Starting, proof)?;
        let launch = UnitLaunch {
            id: dst.binding.id.clone(),
            driver: dst.driver,
            rollback: false,
            launch: step.launch_id.ok_or(Error::NotFound)?,
            spec: Box::new(spec),
        };
        let moves::Reply::Launch { unit, .. } = apply(&mut db, launch, 1012)? else {
            return Err(Error::NotFound);
        };
        let home = std::env::temp_dir().join(&unit.launch_id);
        std::fs::create_dir(&home)?;
        let paths = crate::paths::Paths::resolve(&home, home.metadata()?.uid())?;
        std::fs::write(home.join("units"), "")?;
        let stub = crate::runtimes::stub::Stub {
            executable: home.join("stub"),
        };
        let launch = &unit.launch_id;
        let result = Prepared::build(&paths, &unit.name, id, launch, &unit.spec, &stub, true);
        std::fs::remove_dir_all(home)?;
        let Err(Error::InvalidRequest(reason)) = result else {
            return Err(Error::Refused);
        };
        assert_eq!(reason, "launch_directory");
        let failure = Resolve {
            key: step.key,
            driver: step.driver,
            outcome: moves::Outcome::Failed,
            failure: Some(reason.into()),
            evidence: Box::new(Evidence::None),
        };
        apply(&mut db, failure, 1013)?;
        let failed = moves::store::read(&db, &move_id, Role::Destination)?;
        assert_eq!(failed.state, State::Prepared);
        let expiry = failed.expires.ok_or(Error::NotFound)?;
        assert_eq!(move_hooks::capacity(&db, expiry)?, capacity + 1);
        failed
    } else {
        staged
    };
    Ok((db, dst))
}

fn retained(db: &Connection, unit: &str) -> Result<Vec<(String, String)>> {
    let mut rows = db.prepare(
        "SELECT launch,json_array(runtime,session,name,started,observed,ended)
         FROM retained_sessions WHERE unit=?1 ORDER BY launch,runtime,session",
    )?;
    Ok(rows
        .query_map([unit], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

fn no_pending_imports(db: &Connection) -> Result<()> {
    let pending: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM move_imports) OR EXISTS(SELECT 1 FROM move_decision_inserts)
         OR EXISTS(SELECT 1 FROM move_session_changes)",
        [],
        |row| row.get(0),
    )?;
    assert!(!pending);
    Ok(())
}

fn question(unit: &str, id: &str) -> Value {
    json!({
        "id":id,"host":"local","status":"moving","revision":2,"created_at":1001,
        "updated_at":1003,"delivery":"pane","delivered":false,"moving_from_status":"open",
        "moving_to":"remote","input":{"asker":{"kind":"unit","unit":unit},
        "question":"Which port?","recommendation":"8080","options":[],"context":"",
        "action":{"kind":"fixture","port":8080}}
    })
}

fn next_session(src: &mut moves::Record) -> Result<()> {
    src.binding.id = "move-return".into();
    src.binding.source_launch = crate::units::new_launch_id()?;
    src.spec["unit"]["launch_id"] = json!(src.binding.source_launch);
    src.spec["unit"]["session_id"] = json!("new-session");
    src.spec["conversation"]["session_id"] = json!("new-session");
    src.spec["session_id"] = json!("new-session");
    src.spec["destination_session_id"] = json!("new-session");
    Ok(())
}

fn receive(db: &mut Connection, home: &Connection, intent: &Unit) -> Result<()> {
    let mut root = snapshot(home)?
        .launches
        .remove(0)
        .root
        .ok_or(Error::NotFound)?;
    root.launch_id = intent.launch_id.clone();
    let receipt = Request::Receipt {
        launch: intent.launch_id.clone(),
        pane: "%2".into(),
        root,
    };
    apply(db, receipt, 1007)?;
    Ok(())
}

#[test]
fn aborted_return_requeues_title_from_the_retained_workspace() -> Result<()> {
    use crate::observations::{Fence, Projection};
    let (mut home, unit) = established()?;
    let mut source = create_source(&mut home, &unit)?;
    let mut dst = source.clone();
    dst.role = moves::Role::Destination;
    let mut db = former_host(&source, &dst)?;
    let observe = |db: &Connection, current: &Unit, path: &str, now| {
        let projection = Projection {
            fence: Fence {
                unit: current.id.clone(),
                launch: current.launch_id.clone(),
                session: current.session_id.clone(),
                unit_revision: current.revision,
                revision: 0,
            },
            runtime: current.spec.runtime.clone(),
            data: json!({"transcript":path,"offset":80}),
        };
        crate::sessions::observe(db, &projection, now)
    };
    let original = "/fixture/session.jsonl";
    observe(&db, &unit, original, 1006)?;
    source.binding.id = "move-return".into();
    dst.binding = source.binding.clone();
    let launch = crate::units::new_launch_id()?;
    let mut spec = unit.spec.clone();
    spec.cwd = "/other".into();
    spec.launch.cwd.clone_from(&spec.cwd);
    spec.launch.session_id = unit.session_id.clone();
    spec.launch.resume_id = unit.session_id.clone();
    let tx = db.transaction()?;
    move_hooks::import_move(&tx, &source, &dst, 1007)?;
    let (intent, _) =
        move_hooks::move_launch(&tx, &source, &dst.name, &launch, &spec, false, 1007)?;
    tx.commit()?;
    receive(&mut db, &home, &intent)?;
    let resumed = open_units(&db)?.remove(0);
    observe(&db, &resumed, "/other/session.jsonl", 1008)?;
    assert_eq!(
        db.execute(
            "UPDATE title_backfill SET offset=80,pending=0,next_at=9999
         WHERE unit=?1 AND session=?2 AND path='/other/session.jsonl'",
            params![unit.id, unit.session_id],
        )?,
        1
    );
    close(
        &mut db,
        &resumed,
        Some(move_hooks::DESTINATION_ABORTED.into()),
        1009,
    )?;
    dst.destination_launch = Some(launch);
    dst.state = moves::State::Aborted;
    let tx = db.transaction()?;
    moves::store::transition::finish(&tx, &dst, 1010)?;
    tx.commit()?;
    let path: String = db.query_row(
        "SELECT path FROM title_backfill WHERE unit=?1 AND session=?2 AND pending=1 AND offset=0 AND next_at<=1010",
        params![unit.id,unit.session_id], |row| row.get(0),
    )?;
    assert_eq!(path, original);
    Ok(())
}

#[test]
fn first_import_keeps_questions_and_references_only_on_commit() -> Result<()> {
    use moves::State;
    let (mut home, unit) = established()?;
    let source = create_source(&mut home, &unit)?;
    let carry = moves::Carry {
        decisions: vec![question(&unit.id, "new")],
        steps: vec![],
        remote_reported: vec![],
    };
    for (state, launch) in [
        (State::Committed, false),
        (State::Aborted, true),
        (State::Aborted, false),
        (State::Expired, false),
        (State::Expired, true),
    ] {
        let mut dst = source.clone();
        dst.role = moves::Role::Destination;
        dst.state = state;
        let mut db = reserved(&dst)?;
        for now in [1005, 1006] {
            let tx = db.transaction()?;
            move_hooks::import_move(&tx, &source, &dst, now)?;
            move_hooks::import_carry(&tx, &source, &carry, now)?;
            tx.commit()?;
        }
        let sessions = retained(&db, &unit.id)?;
        assert_eq!(sessions.len(), 1);
        if launch {
            let launch = crate::units::new_launch_id()?;
            let mut spec = unit.spec.clone();
            spec.launch.session_id = unit.session_id.clone();
            spec.launch.resume_id = unit.session_id.clone();
            let tx = db.transaction()?;
            let (intent, _) =
                move_hooks::move_launch(&tx, &source, &dst.name, &launch, &spec, false, 1007)?;
            tx.commit()?;
            dst.destination_launch = Some(launch);
            assert_eq!(move_hooks::capacity(&db, 9000)?, 1);
            if state == State::Aborted {
                receive(&mut db, &home, &intent)?;
                failed_stop(&mut db, 1008)?;
                assert!(matches!(
                    moves::store::transition::finish(&db.transaction()?, &dst, 1009),
                    Err(Error::RevisionChanged)
                ));
                assert_eq!(open_units(&db)?[0].phase, "launch_unknown");
                assert!(move_hooks::lease(&db, &unit.id)?.is_some());
                assert_eq!(move_hooks::capacity(&db, 9000)?, 1);
                close(
                    &mut db,
                    &intent,
                    Some(move_hooks::DESTINATION_ABORTED.into()),
                    1010,
                )?;
            } else {
                let rejected = Request::NotAttempted {
                    unit: intent.id,
                    launch: intent.launch_id,
                    revision: intent.revision,
                    client: None,
                };
                apply(&mut db, rejected, 1008)?;
                failed_stop(&mut db, 1009)?;
            }
        }
        let tx = db.transaction()?;
        moves::store::transition::finish(&tx, &dst, 9000)?;
        tx.commit()?;
        no_pending_imports(&db)?;
        let questions = storage::read_decisions(&db, std::time::Instant::now(), 4096)?;
        if state == State::Committed {
            let committed = open_units(&db)?.remove(0);
            assert_eq!(committed.session_id, unit.session_id);
            assert_eq!(committed.conversation_revision, unit.conversation_revision);
            assert!(move_hooks::moved_to(&committed).is_none());
            assert_eq!(retained(&db, &unit.id)?, sessions);
            assert_eq!(questions.len(), 1);
            assert!(questions[0].input.action.is_some());
        } else {
            assert!(questions.is_empty());
            assert!(retained(&db, &unit.id)?.is_empty());
            assert_eq!(open_units(&home)?.len(), 1);
            assert!(open_units(&db)?.is_empty());
            assert_eq!(move_hooks::capacity(&db, 9000)?, 0);
            let closed = select_units(&db, "id=?1", [&unit.id])?
                .pop()
                .ok_or(Error::NotFound)?;
            one_close(&db, &unit.id)?;
            if launch && state == State::Aborted {
                let pane = closed.pane.clone().ok_or(Error::NotFound)?;
                apply(
                    &mut db,
                    Request::RetirePane {
                        unit: unit.id.clone(),
                        launch: closed.launch_id.clone(),
                        pane,
                    },
                    9001,
                )?;
                assert!(retained(&db, &unit.id)?.is_empty());
            }
            let mut next = source.clone();
            next_session(&mut next)?;
            commit_again(&mut db, &next)?;
            assert!(closed.session_id.is_none());
            assert_eq!(
                move_hooks::moved_to(&closed),
                Some(source.binding.source.as_str())
            );
        }
    }
    Ok(())
}

fn one_close(db: &Connection, id: &str) -> Result<()> {
    let events: i64 = db.query_row(
        "SELECT count(*) FROM events WHERE kind='unit.changed' AND entity_id=?1 AND json_extract(payload,'$.phase')='closed'",
        [id], |row| row.get(0),
    )?;
    assert_eq!(events, 1);
    Ok(())
}

fn import_again(db: &mut Connection, source: &moves::Record) -> Result<moves::Record> {
    let mut dst = source.clone();
    dst.role = moves::Role::Destination;
    dst.name = "renamed".into();
    dst.state = moves::State::Committed;
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO move_reservations VALUES(?1,?2,18000)",
        params![dst.binding.id, dst.name],
    )?;
    move_hooks::import_move(&tx, source, &dst, 9010)?;
    tx.commit()?;
    Ok(dst)
}

fn commit_again(db: &mut Connection, source: &moves::Record) -> Result<()> {
    let dst = import_again(db, source)?;
    let tx = db.transaction()?;
    moves::store::transition::finish(&tx, &dst, 9011)?;
    tx.commit()?;
    let references = retained(db, &source.binding.unit)?;
    assert_eq!(references.len(), 1);
    assert_eq!(references[0].0, source.binding.source_launch);
    no_pending_imports(db)
}

fn hold_runner(db: &mut Connection, source: &moves::Record, now: u64) -> Result<()> {
    let hold = steps::Request::MoveHold {
        unit: source.binding.unit.clone(),
        launch: source.binding.source_launch.clone(),
        move_id: source.binding.id.clone(),
    };
    steps::apply(db, hold, now)?;
    Ok(())
}

#[test]
fn first_runner_import_can_repeat_after_abort_or_expiry() -> Result<()> {
    let (mut home, mut unit) = established()?;
    unit.spec.runner = Some(serde_json::from_value(json!({
        "argv":["fixture"],"directory":"/fixture","specification":{"kind":"command"}
    }))?);
    let source = create_source(&mut home, &unit)?;
    for state in [moves::State::Aborted, moves::State::Expired] {
        let mut dst = source.clone();
        dst.role = moves::Role::Destination;
        dst.state = state;
        let mut db = reserved(&dst)?;
        let tx = db.transaction()?;
        move_hooks::import_move(&tx, &source, &dst, 1005)?;
        tx.commit()?;
        hold_runner(&mut db, &source, 1006)?;
        let tx = db.transaction()?;
        moves::store::transition::finish(&tx, &dst, 9000)?;
        tx.commit()?;
        one_close(&db, &unit.id)?;
        let mut next = source.clone();
        next_session(&mut next)?;
        let dst = import_again(&mut db, &next)?;
        hold_runner(&mut db, &dst, 9011)?;
        let tx = db.transaction()?;
        moves::store::transition::finish(&tx, &dst, 9012)?;
        tx.commit()?;
    }
    Ok(())
}

#[test]
fn aborted_return_removes_only_new_actions_on_existing_questions() -> Result<()> {
    let (mut home, unit) = established()?;
    let mut src = create_source(&mut home, &unit)?;
    let mut dst = src.clone();
    dst.role = moves::Role::Destination;
    let mut db = former_host(&src, &dst)?;
    let sessions = retained(&db, &unit.id)?;
    next_session(&mut src)?;
    dst.binding = src.binding.clone();
    dst.state = moves::State::Aborted;
    for id in ["plain", "prior"] {
        db.execute(
            "INSERT INTO decisions(id,host,asker_key,asker_kind,asker,question,recommendation,options,context,status,revision,created_at,updated_at,delivery)
             VALUES(?1,'remote',?2,'unit',?3,'Which port?','9090','[]','','open',1,1000,1000,'pane')",
            params![id, format!("unit:{}",unit.id), question(&unit.id,id)["input"]["asker"].to_string()],
        )?;
    }
    db.execute(
        "INSERT INTO decision_actions VALUES('prior',?1)",
        [json!({"port":9090}).to_string()],
    )?;
    let read = |db: &Connection| storage::read_decisions(db, std::time::Instant::now(), 4096);
    let original = read(&db)?;
    let carry = moves::Carry {
        decisions: ["plain", "prior", "new"]
            .map(|id| question(&unit.id, id))
            .into(),
        steps: vec![],
        remote_reported: vec![],
    };
    let tx = db.transaction()?;
    move_hooks::import_move(&tx, &src, &dst, 1007)?;
    for now in [1007, 1008] {
        move_hooks::import_carry(&tx, &src, &carry, now)?;
    }
    tx.execute("INSERT INTO retained_sessions(unit,launch,runtime,session,name,host,cwd,env,started,observed)
        VALUES(?1,'unrelated','fixture','earlier',?2,'remote','/fixture','{}',990,991)", params![unit.id, unit.name])?;

    let imported = read(&tx)?;
    assert_eq!(imported.len(), 3);
    assert!(imported.iter().all(|q| q.input.action.is_some()));
    moves::store::transition::finish(&tx, &dst, 1009)?;
    tx.commit()?;
    assert_eq!(read(&db)?, original);
    let mut after = retained(&db, &unit.id)?;
    assert!(after.iter().any(|(launch, _)| launch == "unrelated"));
    after.retain(|(launch, _)| launch != "unrelated");
    assert_eq!(after, sessions);
    no_pending_imports(&db)
}
