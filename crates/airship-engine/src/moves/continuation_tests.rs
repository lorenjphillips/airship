use super::*;
use crate::observations::Fence;

fn prepared() -> Result<(Connection, Step, Fence)> {
    let mut db = database()?;
    setup(&mut db)?;
    snapshot(&mut db)?;
    prepare(&mut db)?;
    start(&mut db)?;
    advance(
        &mut db,
        Role::Destination,
        Phase::Verify,
        State::Verified,
        Evidence::Verified {
            launch: "launch-destination".into(),
            session_id: Some("session-test".into()),
            receipt: "verified-native".into(),
        },
    )?;
    db.execute(
        "UPDATE units SET launch_id='launch-destination',phase='live'",
        [],
    )?;
    let step = step(
        &db,
        Role::Destination,
        Phase::Go,
        State::Live,
        Evidence::GoPrepared {
            launch: "launch-destination".into(),
            session: "session-test".into(),
            source: crate::delivery::Source {
                path: "/fixture/transcript".into(),
                device: 1,
                inode: 2,
                offset: 30,
            },
            text: "Continue\n\tthis task".into(),
        },
    )?;
    intent(&mut db, &step)?;
    let fence = Fence {
        unit: "u-sample".into(),
        launch: "launch-destination".into(),
        session: Some("session-test".into()),
        unit_revision: 2,
        revision: 0,
    };
    Ok((db, step, fence))
}

#[test]
fn continuation_input_requires_exact_move_authority_on_every_check() -> TestResult {
    for changed in [
        "none",
        "epoch",
        "operation",
        "generation",
        "host",
        "revision",
        "text",
        "source",
        "launch",
        "session",
        "unit",
        "lease",
        "unknown",
        "takeover",
        "record_revision",
    ] {
        let (mut db, mut step, mut fence) = prepared()?;
        assert!(store::input_authorized(&db, &step, &fence)?);
        match changed {
            "epoch" => step.driver.epoch += 1,
            "operation" => step.driver.operation.push('x'),
            "generation" => step.driver.service_generation.push('x'),
            "host" => step.driver.host.push('x'),
            "revision" => step.expected_revision += 1,
            "text" => {
                if let Evidence::GoPrepared { text, .. } = &mut step.evidence {
                    text.push('x');
                }
            }
            "source" => {
                if let Evidence::GoPrepared { source, .. } = &mut step.evidence {
                    source.offset += 1;
                }
            }
            "launch" => fence.launch.push('x'),
            "session" => fence.session = Some("different-session".into()),
            "unit" => fence.unit.push('x'),
            "lease" => {
                db.execute("DELETE FROM move_unit_leases", [])?;
            }
            "unknown" => {
                resolve(&mut db, &step, Outcome::Unknown, Evidence::None)?;
            }
            "takeover" | "record_revision" => {
                let mut record = record(&db, Role::Destination)?;
                if changed == "takeover" {
                    record.driver.epoch += 1;
                } else {
                    record.revision += 1;
                }
                db.execute(
                    "UPDATE move_records SET payload=?1 WHERE role='destination'",
                    [serde_json::to_string(&record)?],
                )?;
            }
            _ => {}
        }
        assert_eq!(
            store::input_authorized(&db, &step, &fence)?,
            changed == "none",
            "{changed}"
        );
    }
    Ok(())
}

#[test]
fn recovered_unknown_continuation_finishes_verified_conversation_without_a_receipt() -> TestResult {
    for changed in [
        "none",
        "receipt",
        "session",
        "launch",
        "unit_launch",
        "unit_session",
        "reason",
    ] {
        let (mut db, step, _) = prepared()?;
        resolve(&mut db, &step, Outcome::Unknown, Evidence::None)?;
        let mut evidence = Evidence::Continuation {
            launch: "launch-destination".into(),
            session: "session-test".into(),
            attempt: None,
            receipt: None,
            reason: Some(
                "Continuation receipt unknown; inspect the usable destination before continuing"
                    .into(),
            ),
        };
        if let Evidence::Continuation {
            launch,
            session,
            receipt,
            reason,
            ..
        } = &mut evidence
        {
            match changed {
                "receipt" => *receipt = Some("invented-receipt".into()),
                "session" => session.push('x'),
                "launch" => launch.push('x'),
                "reason" => *reason = None,
                "unit_launch" => {
                    db.execute("UPDATE units SET launch_id='different-launch'", [])?;
                }
                "unit_session" => {
                    db.execute("UPDATE units SET session_id='different-session'", [])?;
                }
                _ => {}
            }
        }
        let result = resolve(&mut db, &step, Outcome::Completed, evidence.clone());
        if changed != "none" {
            assert!(result.is_err(), "{changed}");
            continue;
        }
        let settled = result?;
        assert_eq!(settled.record.state, State::Live);
        assert_eq!(settled.record.report["continuation"]["status"], "unknown");
        assert!(settled.record.report["continuation"]["receipt"].is_null());
        assert_eq!(
            resolve(&mut db, &step, Outcome::Completed, evidence)?,
            settled
        );
        let proof = DestinationProof {
            binding: settled.record.binding.clone(),
            manifest_sha256: settled
                .record
                .manifest_sha256
                .clone()
                .ok_or(Error::Refused)?,
            destination_revision: settled.record.revision,
            state: State::Live,
            process_stopped: false,
        };
        advance(
            &mut db,
            Role::Source,
            Phase::Release,
            State::Released,
            Evidence::Destination(proof),
        )?;
        advance(
            &mut db,
            Role::Destination,
            Phase::Finalize,
            State::Committed,
            Evidence::None,
        )?;
        assert!(crate::units::move_hooks::lease(&db, "u-sample")?.is_none());
        assert_eq!(
            db.query_row("SELECT count(*) FROM delivery_attempts", [], |row| row
                .get::<_, i64>(0))?,
            0
        );
    }
    Ok(())
}

#[test]
fn move_response_budgets_cover_the_service_wait_and_render_boundaries() -> TestResult {
    use airship_protocol::CommandId;
    use std::time::Duration;
    let arguments = serde_json::Map::new();
    let response_timeout = |command, arguments: &serde_json::Map<String, Value>| {
        super::response_timeout(&airship_protocol::ipc::Invocation {
            command,
            arguments: arguments.clone(),
            options: Default::default(),
        })
    };
    for command in [
        CommandId::Move,
        CommandId::MoveResume,
        CommandId::InternalMoveCommit,
        CommandId::MoveWait,
    ] {
        assert!(
            response_timeout(command, &arguments)?
                .is_some_and(|timeout| timeout > Duration::from_secs(120))
        );
    }
    let arguments = serde_json::from_value(json!({"timeout":"5m"}))?;
    assert_eq!(
        response_timeout(CommandId::MoveWait, &arguments)?,
        Some(Duration::from_secs(360))
    );
    assert_eq!(response_timeout(CommandId::Send, &arguments)?, None);
    Ok(())
}

#[test]
fn a_waiting_move_forgets_a_connection_failure_it_got_over() -> TestResult {
    let mut db = database()?;
    setup(&mut db)?;
    for (now, failed) in [(1000, true), (1001, false)] {
        let Record {
            binding,
            driver,
            revision,
            ..
        } = record(&db, Role::Source)?;
        let request = if failed {
            Request::TransportFailure {
                id: binding.id,
                driver,
                message: "connection lost".into(),
                window: 600,
            }
        } else {
            Request::Wait {
                id: binding.id,
                expected_revision: revision,
                driver,
                reason: Some("waiting for turn end".into()),
            }
        };
        store::apply(&mut db, request, now)?;
        let report = record(&db, Role::Source)?.report;
        assert_eq!(report["transport"].is_object(), failed);
    }
    Ok(())
}

#[test]
fn a_stop_refused_at_the_last_moment_says_why_and_keeps_when_the_session_was_asked() -> TestResult {
    let mut db = database()?;
    setup(&mut db)?;
    let (asked, idle) = (Phase::Quiesce, State::Quiescing);
    advance(&mut db, Role::Source, asked, idle, Evidence::None)?;
    let (phase, to) = (Phase::Freeze, State::Frozen);
    let step = step(&db, Role::Source, phase, to, Evidence::None)?;
    intent(&mut db, &step)?;
    let refused = Request::Resolve {
        key: step.key.clone(),
        driver: step.driver,
        outcome: Outcome::Failed,
        failure: Some("too much history is missing".into()),
        evidence: Box::new(Evidence::None),
    };
    store::apply(&mut db, refused, 1400)?;
    let source = record(&db, Role::Source)?;
    assert_eq!(source.state, State::Quiescing);
    assert_eq!(source.error.as_deref(), Some("too much history is missing"));
    let id = step.key.move_id;
    let Reply::View(view) = store::apply(&mut db, Request::Inspect { id }, 1400)? else {
        return Err("missing view".into());
    };
    assert_eq!(view.quiesced(), Some(1002));
    Ok(())
}
