fn move_input_fixture(db: &mut Connection) -> Result<(crate::moves::Step, Intent)> {
    use crate::moves;
    db.execute_batch(moves::store::SCHEMA)?;
    own_input(db)?;
    let binding = moves::Binding {
        id: "mv-20300101T000000-fixture-abcd".into(),
        unit: "unit".into(),
        source: "fixture".into(),
        destination: "fixture".into(),
        source_generation: "generation".into(),
        destination_generation: "generation".into(),
        source_launch: "launch".into(),
    };
    let created = moves::store::apply(
        db,
        moves::Request::Create(Box::new(moves::Create {
            binding: binding.clone(),
            role: moves::Role::Source,
            driver: moves::Driver {
                host: "fixture".into(),
                service_generation: "service".into(),
                operation: "move-operation".into(),
                epoch: 1,
                beat: 1000,
            },
            spec: json!({"session_id":"session","strategy":"handoff"}),
            report: json!({}),
            expected_unit_revision: Some(1),
            destination_name: "fixture".into(),
            weight: None,
            slots: 10,
            heavy_slots: 2,
        })),
        1000,
    )?;
    let moves::Reply::Record(record) = created else {
        return Err(Error::NotFound);
    };
    let mut intent = intent_request(None, "terminal");
    intent.fence.unit_revision = 2;
    intent.native_text = Some("Continue\n\tthis task".into());
    intent.receipt_rule = ReceiptRule::NativeWhitespaceV1;
    let step = moves::Step {
        key: moves::StepKey {
            move_id: binding.id,
            role: moves::Role::Source,
            phase: moves::Phase::Quiesce,
            phase_epoch: 1,
        },
        driver: record.driver,
        expected_revision: record.revision,
        to: moves::State::Quiescing,
        launch_id: None,
        evidence: moves::Evidence::GoPrepared {
            launch: "launch".into(),
            session: "session".into(),
            source: intent.source.clone().ok_or(Error::NotFound)?,
            text: intent.native_text.clone().ok_or(Error::NotFound)?,
        },
    };
    moves::store::apply(db, moves::Request::Intent(Box::new(step.clone())), 1000)?;
    Ok((step, intent))
}

#[test]
fn move_input_restart_and_repeated_intents_never_repeat_a_native_effect() -> Result<()> {
    for stage in ["reserved", "pasted", "submitted", "confirmed"] {
        let mut db = database()?;
        let (step, intent) = move_input_fixture(&mut db)?;
        assert!(matches!(
            apply(&mut db, Request::Intent(Box::new(intent.clone())), 1000)?,
            Reply::Attempt(None)
        ));
        let Reply::Attempt(Some(first)) = apply(
            &mut db,
            Request::MoveIntent {
                step: Box::new(step.clone()),
                intent: Box::new(intent.clone()),
            },
            1000,
        )?
        else {
            return Err(Error::NotFound);
        };
        if stage != "reserved" {
            paste(&mut db, &first)?;
        }
        if matches!(stage, "submitted" | "confirmed") {
            submit(&mut db, &first)?;
        }
        if stage == "confirmed" {
            let mut native = evidence(&first);
            native.text =
                "<pasted_content id=\"1\">\nContinue\n    this task\n</pasted_content id=\"1\">"
                    .into();
            native.native_body = Some("Continue\n    this task".into());
            assert!(confirmed(&mut db, native)?);
            db.execute("DELETE FROM delivery_receipts", [])?;
            assert!(matches!(
                apply(&mut db, Request::Receipt(first.id.clone()), 1001)?,
                Reply::Receipt(Some(_))
            ));
        }
        reservation::recover(&mut db, 1001)?;
        for _ in 0..2 {
            let Reply::Attempt(Some(recovered)) = apply(
                &mut db,
                Request::MoveIntent {
                    step: Box::new(step.clone()),
                    intent: Box::new(intent.clone()),
                },
                1002,
            )?
            else {
                return Err(Error::NotFound);
            };
            assert_eq!(recovered.id, first.id);
            assert_eq!(
                recovered.input_stage,
                Some(if stage == "reserved" {
                    InputStage::NotAttempted
                } else {
                    InputStage::PasteRequested
                })
            );
            assert!(matches!(
                apply(&mut db, Request::PasteIntent(first.id.clone()), 1002)?,
                Reply::Updated(false)
            ));
            if stage != "pasted" {
                assert!(matches!(
                    apply(&mut db, Request::SubmitIntent(first.id.clone()), 1002)?,
                    Reply::Updated(false)
                ));
            }
        }
        assert_eq!(
            db.query_row("SELECT count(*) FROM delivery_attempts", [], |row| row
                .get::<_, i64>(0))?,
            1
        );
        let mut forged = step.clone();
        forged.driver.epoch += 1;
        assert!(
            apply(
                &mut db,
                Request::MoveIntent {
                    step: Box::new(forged),
                    intent: Box::new(intent)
                },
                1002
            )
            .is_err()
        );
    }
    Ok(())
}

#[test]
fn closed_move_continuation_retains_uncertainty_without_blocking_future_placement() -> Result<()> {
    let mut db = database()?;
    let (step, intent) = move_input_fixture(&mut db)?;
    let Reply::Attempt(Some(attempt)) = apply(
        &mut db,
        Request::MoveIntent {
            step: Box::new(step),
            intent: Box::new(intent),
        },
        1000,
    )?
    else {
        return Err(Error::NotFound);
    };
    submit(&mut db, &attempt)?;
    assert!(crate::units::move_hooks::unsettled_delivery(&db, "unit")?);
    apply(
        &mut db,
        Request::ReceiptIssue {
            attempt: attempt.id.clone(),
            reason: "Continuation receipt unknown; no replay".into(),
            terminal: true,
        },
        1001,
    )?;
    assert!(!crate::units::move_hooks::unsettled_delivery(&db, "unit")?);
    assert!(crate::units::move_hooks::require_input_available(&db, "unit").is_err());
    assert!(matches!(
        apply(&mut db, Request::Receipt(attempt.id.clone()), 1001)?,
        Reply::Receipt(None)
    ));
    assert!(matches!(
        apply(&mut db, Request::PasteIntent(attempt.id.clone()), 1001)?,
        Reply::Updated(false)
    ));
    assert!(matches!(
        apply(&mut db, Request::SubmitIntent(attempt.id.clone()), 1001)?,
        Reply::Updated(false)
    ));
    db.execute(
        "UPDATE delivery_attempts SET payload=json_set(payload,'$.move_step',NULL) WHERE id=?1",
        [&attempt.id],
    )?;
    assert!(crate::units::move_hooks::unsettled_delivery(&db, "unit")?);
    db.execute(
        "UPDATE delivery_attempts SET payload=json_remove(payload,'$.move_step') WHERE id=?1",
        [&attempt.id],
    )?;
    assert!(crate::units::move_hooks::unsettled_delivery(&db, "unit")?);
    Ok(())
}
