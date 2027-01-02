use super::*;
use crate::operations::RequestKey;

#[path = "receipt_validation_tests.rs"]
mod receipt_validation_tests;

#[test]
fn clear_receipt_requires_its_original_owned_submit_boundary() -> Result<()> {
    for invalid in [
        "",
        "unsubmitted",
        "unsealed",
        "closed",
        "missing-owner",
        "wrong-root",
        "wrong-launch",
        "wrong-session",
        "wrong-revision",
        "wrong-pane",
        "wrong-runtime",
        "plain-text",
    ] {
        let mut db = database()?;
        let id = enqueue(&mut db, "/clear")?;
        let mut intent = intent_request(Some(id.clone()), "terminal");
        if invalid != "plain-text" {
            intent.control = Some(InputControl::Clear);
        }
        let Reply::Attempt(Some(attempt)) =
            apply(&mut db, Request::Intent(Box::new(intent)), 1000)?
        else {
            return Err(Error::NotFound);
        };
        paste(&mut db, &attempt)?;
        if invalid != "unsubmitted" {
            submit(&mut db, &attempt)?;
        }
        if !matches!(invalid, "unsubmitted" | "unsealed" | "plain-text") {
            assert!(matches!(
                apply(
                    &mut db,
                    Request::SealClear {
                        attempt: attempt.id.clone(),
                        session: "next-session".into()
                    },
                    1001
                )?,
                Reply::Updated(true)
            ));
        }
        if invalid == "closed" {
            apply(
                &mut db,
                Request::ReceiptIssue {
                    attempt: attempt.id.clone(),
                    reason: "Refused input".into(),
                    terminal: true,
                },
                1001,
            )?;
        }
        if invalid == "missing-owner" {
            db.execute("DELETE FROM delivery_receipt_owners", [])?;
        }
        let original_operation = queue(&db, "unit")?.messages[0].operation.clone();
        let mut root = attempt.process.clone();
        if invalid == "wrong-root" {
            root.native_start = "ticks:8".into();
        }
        let tx = db.transaction()?;
        let boundary = ClearBoundary {
            unit: "unit",
            launch: if invalid == "wrong-launch" {
                "other"
            } else {
                "launch"
            },
            previous: if invalid == "wrong-session" {
                "other"
            } else {
                "session"
            },
            session: "next-session",
            runtime: if invalid == "wrong-runtime" {
                "other"
            } else {
                "fixture"
            },
            pane: if invalid == "wrong-pane" { "%2" } else { "%1" },
            root: &root,
            revision: u64::from(invalid == "wrong-revision"),
        };
        assert_eq!(
            confirm_clear(&tx, &boundary, 1002)?,
            invalid.is_empty(),
            "{invalid}"
        );
        assert!(!confirm_clear(&tx, &boundary, 1003)?, "{invalid}");
        tx.commit()?;
        expire_receipt(&mut db, &attempt)?;
        let saved = queue(&db, "unit")?;
        let row = &saved.messages[0];
        assert_eq!(row.id, id);
        assert_eq!(row.operation, original_operation);
        assert_eq!(row.conversation_revision, Some(0));
        assert!(row.native_event_id.is_none());
        assert_eq!(
            row.status,
            if invalid.is_empty() {
                "delivered"
            } else {
                "delivery_unknown"
            }
        );
        assert_eq!(
            row.control_receipt,
            invalid.is_empty().then(|| ControlReceipt {
                kind: InputControl::Clear,
                session_id: "next-session".into(),
                conversation_revision: 1
            })
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM delivery_native_receipts", [], |row| {
                row.get::<_, i64>(0)
            })?,
            0
        );
    }
    Ok(())
}

#[test]
fn clear_cannot_be_confirmed_by_a_native_user_text_receipt() -> Result<()> {
    let mut db = database()?;
    let id = enqueue(&mut db, "/clear")?;
    let mut intent = intent_request(Some(id), "terminal");
    intent.control = Some(InputControl::Clear);
    let Reply::Attempt(Some(attempt)) = apply(&mut db, Request::Intent(Box::new(intent)), 1000)?
    else {
        return Err(Error::NotFound);
    };
    submit(&mut db, &attempt)?;
    assert!(!confirmed(&mut db, evidence(&attempt))?);
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
    Ok(())
}

#[test]
fn native_user_submit_immediately_closes_a_clear_window() -> Result<()> {
    let mut db = database()?;
    let id = enqueue(&mut db, "/clear")?;
    let mut intent = intent_request(Some(id), "terminal");
    intent.control = Some(InputControl::Clear);
    let Reply::Attempt(Some(attempt)) = apply(&mut db, Request::Intent(Box::new(intent)), 1000)?
    else {
        return Err(Error::NotFound);
    };
    submit(&mut db, &attempt)?;
    assert!(matches!(
        apply(
            &mut db,
            Request::SealClear {
                attempt: attempt.id.clone(),
                session: "next-session".into()
            },
            1001
        )?,
        Reply::Updated(true)
    ));

    apply(
        &mut db,
        Request::Supersede {
            fence: attempt.fence.clone(),
        },
        1001,
    )?;
    let tx = db.transaction()?;
    assert!(!confirm_clear(
        &tx,
        &ClearBoundary {
            unit: "unit",
            launch: "launch",
            previous: "session",
            session: "next-session",
            runtime: "fixture",
            pane: "%1",
            root: &attempt.process,
            revision: 0
        },
        1002
    )?);
    assert_eq!(queue(&tx, "unit")?.messages[0].status, "delivery_unknown");
    Ok(())
}

fn database() -> Result<Connection> {
    initialize_database(Connection::open_in_memory()?)
}
fn initialize_database(db: Connection) -> Result<Connection> {
    db.execute_batch(storage::SCHEMA)?;
    db.execute_batch(crate::units::store::SCHEMA)?;
    db.execute_batch(crate::units::move_hooks::SCHEMA)?;
    db.execute_batch(crate::observations::store::SCHEMA)?;
    db.execute_batch(SCHEMA)?;
    db.execute_batch("INSERT INTO meta VALUES(1,2,'fixture','generation',0,0,0,1000,0)")?;
    db.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES('generation','start','start',1000,'external:fixture','hash',x'7b7d','start','succeeded','confirmed',1,1000,1000,0)",[])?;
    db.execute("INSERT INTO units VALUES('unit','fixture','fixture','{}','launch','session','%1','live',NULL,1,1000,NULL,'start')",[])?;
    db.execute("INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at) VALUES('launch','start','unit','released',1000)",[])?;
    db.execute("INSERT INTO runtime_observations VALUES('unit','launch','session','fixture',1,0,'{\"complete\":true}')",[])?;
    Ok(db)
}
fn authorization() -> Authorization {
    Authorization {
        principal_key: "external:fixture".into(),
        asker_key: "label:fixture".into(),
        policy_revision: 0,
        inspect: InspectionScope::Operator,
    }
}
fn mutate(db: &mut Connection, action: Action, dry_run: bool) -> Result<Reply> {
    apply(
        db,
        Request::Mutate(Box::new(Mutation {
            authorization: authorization(),
            generation: "generation".into(),
            key: RequestKey::generate(1000)?,
            action,
            dry_run,
            answered_by: None,
        })),
        1000,
    )
}
fn enqueue(db: &mut Connection, text: &str) -> Result<String> {
    let Reply::Accepted {
        operation, result, ..
    } = mutate(
        db,
        Action::Send {
            unit: "unit".into(),
            launch: None,
            conversation_revision: None,
            text: text.into(),
            attachments: vec![],
            draft: false,
        },
        false,
    )?
    else {
        return Err(Error::NotFound);
    };
    apply(db, Request::Arm(operation), 1000)?;
    result["message_id"]
        .as_str()
        .map(String::from)
        .ok_or(Error::NotFound)
}
fn insert_decision(db: &Connection, id: &str) -> Result<()> {
    db.execute("INSERT INTO decisions(id,host,asker_key,asker_kind,asker,question,recommendation,options,context,status,revision,created_at,updated_at,delivery) VALUES(?1,'fixture','unit:unit','unit','{\"kind\":\"unit\",\"unit\":\"unit\"}','Which?','verbatim\nanswer','[\"one\",\"two\"]','','open',1,1000,1000,'pane')",[id])?;
    Ok(())
}
pub(crate) fn answer(db: &mut Connection, id: &str) -> Result<String> {
    let Reply::Accepted { operation, .. } = mutate(
        db,
        Action::Answer {
            id: id.into(),
            text: None,
            accept: true,
            choose: None,
        },
        false,
    )?
    else {
        return Err(Error::NotFound);
    };
    apply(db, Request::Arm(operation.clone()), 1000)?;
    Ok(operation)
}
pub(crate) fn intent_request(message: Option<String>, channel: &str) -> Intent {
    Intent {
        turn: None,
        control: None,
        receipt_rule: ReceiptRule::Exact,
        fence: crate::observations::Fence {
            unit: "unit".into(),
            launch: "launch".into(),
            session: Some("session".into()),
            unit_revision: 1,
            revision: 0,
        },
        channel: channel.into(),
        source: Some(Source {
            path: "/fixture/transcript".into(),
            device: 1,
            inode: 2,
            offset: 100,
        }),
        process: storage::LaunchRoot {
            launch_id: "launch".into(),
            unit_id: "unit".into(),
            pid: 42,
            native_start: "ticks:7".into(),
            boot_id: "fixture".into(),
            uid: 1000,
            gid: 1000,
            capabilities: None,
            oneshot: false,
            read_only: false,
            created_at: 1000,
        },
        pane: "%1".into(),
        socket: "fixture".into(),
        runtime: "fixture".into(),
        message,
        native_text: None,
        attachments: vec![],
    }
}
fn begin(db: &mut Connection, message: Option<String>, channel: &str) -> Result<Option<Attempt>> {
    match apply(
        db,
        Request::Intent(Box::new(intent_request(message, channel))),
        1000,
    )? {
        Reply::Attempt(attempt) => {
            if let Some(attempt) = &attempt
                && attempt.input_stage == Some(InputStage::Reserved)
            {
                paste(db, attempt)?;
            }
            Ok(attempt.map(|mut attempt| {
                if attempt.input_stage.is_some() {
                    attempt.input_stage = Some(InputStage::PasteRequested);
                }
                *attempt
            }))
        }
        _ => Err(Error::NotFound),
    }
}
fn paste(db: &mut Connection, attempt: &Attempt) -> Result<()> {
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM launch_roots)", [], |row| {
        row.get::<_, bool>(0)
    })? {
        own_input(db)?;
    }
    assert!(matches!(
        apply(db, Request::PasteIntent(attempt.id.clone()), 1000)?,
        Reply::Updated(true)
    ));
    Ok(())
}
fn submit(db: &mut Connection, attempt: &Attempt) -> Result<()> {
    let saved: String = db.query_row(
        "SELECT payload FROM delivery_attempts WHERE id=?1",
        [&attempt.id],
        |row| row.get(0),
    )?;
    if serde_json::from_str::<Attempt>(&saved)?.input_stage == Some(InputStage::Reserved) {
        paste(db, attempt)?;
    }
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM launch_roots)", [], |row| {
        row.get::<_, bool>(0)
    })? {
        own_input(db)?;
    }
    assert!(matches!(
        apply(db, Request::SubmitIntent(attempt.id.clone()), 1000)?,
        Reply::Updated(true)
    ));
    Ok(())
}
fn expire_receipt(db: &mut Connection, attempt: &Attempt) -> Result<()> {
    apply(
        db,
        Request::InputUncertain {
            attempt: attempt.id.clone(),
            reason: "Native receipt observation deadline expired".into(),
        },
        1005,
    )?;
    Ok(())
}
pub(crate) fn evidence(attempt: &Attempt) -> Evidence {
    Evidence {
        attempt: attempt.id.clone(),
        unit: "unit".into(),
        launch: "launch".into(),
        session: "session".into(),
        source: Some(Source {
            path: "/fixture/transcript".into(),
            device: 1,
            inode: 2,
            offset: 100,
        }),
        native_id: format!("native-{}", attempt.id),
        ts: attempt.created_at as f64,
        text: attempt.text.clone(),
        native_body: None,
        user: true,
        token: None,
    }
}
fn confirmed(db: &mut Connection, evidence: Evidence) -> Result<bool> {
    match apply(db, Request::Confirm(Box::new(evidence)), 1001)? {
        Reply::Updated(changed) => Ok(changed),
        _ => Err(Error::NotFound),
    }
}
#[test]
fn legacy_clear_keeps_unversioned_pending_input_unassigned() -> Result<()> {
    let mut db = database()?;
    let id = enqueue(&mut db, "legacy ambiguous input")?;
    db.execute("UPDATE delivery_queues SET payload=json_remove(payload,'$.messages[0].conversation_revision')", [])?;
    db.execute(
        "INSERT INTO unit_session_bindings VALUES('launch','session','\"ClearingHook\"')",
        [],
    )?;
    db.execute_batch(crate::units::store::SCHEMA)?;
    assert_eq!(crate::units::conversation::revision(&db, "unit")?, 1);
    assert!(begin(&mut db, Some(id), "terminal")?.is_none());
    assert!(attempts(&db, "unit")?.is_empty());
    let saved = queue(&db, "unit")?;
    assert_eq!(saved.messages[0].conversation_revision, None);
    assert_eq!(saved.messages[0].status, "pending");
    assert_eq!(
        saved.messages[0].error.as_ref().map(|value| &value["code"]),
        Some(&json!("busy"))
    );
    let tx = db.transaction()?;
    bind_queue_generation(&tx, "unit", 1, false, 1001)?;
    tx.commit()?;
    assert_eq!(queue(&db, "unit")?.messages[0].conversation_revision, None);
    Ok(())
}

#[test]
fn conversation_replacement_refuses_old_acceptance_and_old_pending_input() -> Result<()> {
    let mut db = database()?;
    let id = enqueue(&mut db, "previous conversation input")?;
    db.execute(
        "INSERT INTO unit_conversation_generations VALUES('unit',1)",
        [],
    )?;
    assert!(begin(&mut db, Some(id.clone()), "terminal")?.is_none());
    assert!(attempts(&db, "unit")?.is_empty());
    assert!(matches!(
        mutate(
            &mut db,
            Action::Send {
                unit: "unit".into(),
                launch: Some("launch".into()),
                conversation_revision: Some(0),
                text: "captured prior draft".into(),
                attachments: vec![],
                draft: false
            },
            false
        ),
        Err(Error::DeliveryCode("busy"))
    ));
    let saved = queue(&db, "unit")?;
    assert_eq!(saved.messages.len(), 1);
    assert_eq!(saved.messages[0].id, id);
    assert_eq!(saved.messages[0].status, "pending");
    assert_eq!(saved.messages[0].conversation_revision, Some(0));
    Ok(())
}

#[test]
fn old_unbound_attempt_cannot_acquire_a_new_conversation_source() -> Result<()> {
    let mut db = database()?;
    db.execute("INSERT INTO unit_fresh_launches VALUES('launch')", [])?;
    db.execute("INSERT INTO unit_jobs VALUES('start','unit','start','launch','{\"launch\":{\"mode\":\"tui\"}}','finished')", [])?;
    db.execute("UPDATE units SET session_id=NULL", [])?;
    db.execute("UPDATE runtime_observations SET session=NULL,data='{\"first_input_ready\":true,\"complete\":false}'", [])?;
    let message = enqueue(&mut db, "original unknown input")?;
    let mut intent = intent_request(Some(message.clone()), "terminal");
    intent.fence.session = None;
    intent.source = None;
    let Reply::Attempt(Some(original)) = super::intent(&mut db, intent, 1000)? else {
        return Err(Error::NotFound);
    };
    paste(&mut db, &original)?;
    expire_receipt(&mut db, &original)?;
    db.execute(
        "INSERT INTO unit_conversation_generations VALUES('unit',1)",
        [],
    )?;
    db.execute("UPDATE units SET session_id='replacement'", [])?;
    bind_first_input(
        &db,
        &original.process,
        "fixture",
        "%1",
        "replacement",
        &crate::units::SessionEvidence::StartingTranscript {
            path: "/fixture/replacement".into(),
            device: 1,
            inode: 3,
        },
    )?;
    let retained = attempts(&db, "unit")?.remove(0);
    assert!(retained.fence.session.is_none());
    assert!(retained.source.is_none());
    assert_eq!(queue(&db, "unit")?.messages[0].id, message);
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
    Ok(())
}

#[test]
fn current_conversation_input_preserves_and_bypasses_known_older_rows() -> Result<()> {
    let mut db = database()?;
    let unknown = enqueue(&mut db, "previous unknown")?;
    let original = begin(&mut db, Some(unknown.clone()), "terminal")?.ok_or(Error::NotFound)?;
    expire_receipt(&mut db, &original)?;
    let pending = enqueue(&mut db, "previous pending")?;
    let before = queue(&db, "unit")?;
    db.execute(
        "INSERT INTO unit_conversation_generations VALUES('unit',1)",
        [],
    )?;
    let current = enqueue(&mut db, "current input")?;
    let attempt = begin(&mut db, Some(current.clone()), "terminal")?.ok_or(Error::NotFound)?;
    assert_eq!(serde_json::to_value(&attempt)?["conversation_revision"], 1);
    let after = queue(&db, "unit")?;
    assert_eq!(
        serde_json::to_value(&before.messages)?,
        serde_json::to_value(&after.messages[..2])?
    );
    assert_eq!(after.messages[0].id, unknown);
    assert_eq!(after.messages[1].id, pending);
    assert_eq!(after.messages[2].id, current);
    assert_eq!(after.messages[2].status, "delivering");
    submit(&mut db, &attempt)?;
    assert!(!confirmed(&mut db, evidence(&original))?);
    assert!(confirmed(&mut db, evidence(&attempt))?);
    Ok(())
}

#[test]
fn display_equivalent_whitespace_is_not_a_native_receipt() -> Result<()> {
    let original = " \u{a0}alpha beta\t\n";
    for text in [
        "alphabeta",
        "  alpha beta\t\n",
        " \u{a0}alpha beta \n",
        " \u{a0}alpha beta\t",
        original,
    ] {
        let mut db = database()?;
        let id = enqueue(&mut db, original)?;
        let attempt = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
        submit(&mut db, &attempt)?;
        let mut observed = evidence(&attempt);
        observed.text = text.into();
        assert_eq!(confirmed(&mut db, observed)?, text == original);
        assert_eq!(
            queue(&db, "unit")?.messages[0].status,
            if text == original {
                "delivered"
            } else {
                "delivering"
            }
        );
        assert_eq!(confirmed(&mut db, evidence(&attempt))?, text != original);
        assert_eq!(queue(&db, "unit")?.messages[0].text, original);
    }
    Ok(())
}

#[test]
fn future_unknown_ownership_does_not_block_current_input() -> Result<()> {
    let mut db = database()?;
    enqueue(&mut db, "future unknown")?;
    let mut retained = queue(&db, "unit")?;
    retained.messages[0].conversation_revision = Some(1);
    retained.messages[0].status = "delivery_unknown".into();
    let tx = db.transaction()?;
    save_queue(&tx, &mut retained, 1000)?;
    tx.commit()?;
    let current = enqueue(&mut db, "current input")?;
    assert!(begin(&mut db, Some(current), "terminal")?.is_some());
    let saved = queue(&db, "unit")?;
    assert_eq!(saved.messages[0].conversation_revision, Some(1));
    assert_eq!(saved.messages[0].status, "delivery_unknown");
    assert_eq!(saved.messages[1].status, "delivering");
    assert_eq!(attempts(&db, "unit")?.len(), 1);
    Ok(())
}

#[test]
fn input_steps_follow_first_binding_and_refuse_replacement_or_supersession() -> Result<()> {
    let mut db = database()?;
    db.execute("INSERT INTO unit_fresh_launches VALUES('launch')", [])?;
    db.execute("INSERT INTO unit_jobs VALUES('start','unit','start','launch','{\"launch\":{\"mode\":\"tui\"}}','finished')", [])?;
    db.execute(
        "UPDATE units SET session_id=NULL,spec='{\"runtime\":\"fixture\",\"socket\":\"fixture\"}'",
        [],
    )?;
    db.execute("INSERT INTO launch_roots VALUES('launch','unit',42,'ticks:7','fixture',1000,1000,'[null,false,false]',1000)", [])?;
    db.execute("UPDATE unit_launches SET root_launch='launch'", [])?;
    db.execute("UPDATE runtime_observations SET session=NULL,data='{\"first_input_ready\":true,\"complete\":false}'", [])?;
    let message = enqueue(&mut db, "input spanning native first binding")?;
    let mut intent = intent_request(Some(message.clone()), "terminal");
    intent.fence.session = None;
    intent.source = None;
    let Reply::Attempt(Some(attempt)) = super::intent(&mut db, intent, 1000)? else {
        return Err(Error::NotFound);
    };
    paste(&mut db, &attempt)?;
    let active = |db: &Connection| -> Result<Option<Attempt>> {
        match input_attempt(db, &attempt.id)? {
            Reply::Attempt(attempt) => Ok(attempt.map(|attempt| *attempt)),
            _ => Err(Error::NotFound),
        }
    };
    assert!(active(&db)?.is_some());
    bind_first_input(
        &db,
        &attempt.process,
        "fixture",
        "%1",
        "session",
        &crate::units::SessionEvidence::StartingTranscript {
            path: "/fixture/transcript".into(),
            device: 1,
            inode: 2,
        },
    )?;
    db.execute(
        "UPDATE units SET session_id='session',revision=revision+1",
        [],
    )?;
    let bound = active(&db)?.ok_or(Error::NotFound)?;
    assert_eq!(bound.conversation_revision, Some(0));
    assert_eq!(bound.fence.session.as_deref(), Some("session"));
    assert!(bound.first_input && bound.source.is_some());
    let observed: Option<String> =
        db.query_row("SELECT session FROM runtime_observations", [], |row| {
            row.get(0)
        })?;
    assert!(observed.is_none());
    for (change, restore) in [
        (
            "UPDATE units SET diagnostic='Terminal launch evidence unavailable'",
            "UPDATE units SET diagnostic=NULL",
        ),
        (
            "UPDATE launch_roots SET native_start='ticks:8'",
            "UPDATE launch_roots SET native_start='ticks:7'",
        ),
        ("UPDATE units SET pane='%2'", "UPDATE units SET pane='%1'"),
        (
            "UPDATE units SET phase='stopped'",
            "UPDATE units SET phase='live'",
        ),
        (
            "UPDATE meta SET policy_revision=1",
            "UPDATE meta SET policy_revision=0",
        ),
    ] {
        db.execute(change, [])?;
        assert!(active(&db)?.is_none(), "{change}");
        db.execute(restore, [])?;
        assert!(active(&db)?.is_some());
    }
    db.execute("UPDATE delivery_input_tokens SET token='later-input'", [])?;
    assert!(active(&db)?.is_none());
    db.execute("UPDATE delivery_input_tokens SET token=?1", [&attempt.id])?;
    db.execute(
        "INSERT INTO unit_conversation_generations VALUES('unit',1)",
        [],
    )?;
    assert!(active(&db)?.is_none());
    assert_eq!(queue(&db, "unit")?.messages[0].id, message);
    expire_receipt(&mut db, &attempt)?;
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
    Ok(())
}

#[test]
fn later_conversation_cannot_confirm_an_old_unsealed_receipt() -> Result<()> {
    let mut db = database()?;
    let message = enqueue(&mut db, "same text")?;
    let attempt = begin(&mut db, Some(message), "terminal")?.ok_or(Error::NotFound)?;
    expire_receipt(&mut db, &attempt)?;
    db.execute(
        "INSERT INTO unit_conversation_generations VALUES('unit',2)",
        [],
    )?;
    assert!(!confirmed(&mut db, evidence(&attempt))?);
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
    Ok(())
}

#[test]
fn cancelling_pending_input_updates_the_original_operation() -> Result<()> {
    let mut db = database()?;
    let id = enqueue(&mut db, "cancelled input")?;
    let before = queue(&db, "unit")?;
    let operation = before.messages[0].operation.clone();
    mutate(
        &mut db,
        Action::Cancel {
            unit: "unit".into(),
            revision: before.revision,
            id: id.clone(),
        },
        false,
    )?;
    assert!(queue(&db, "unit")?.messages.is_empty());
    let (phase, result): (String, String) = db.query_row(
        "SELECT phase,result FROM operations WHERE id=?1",
        [&operation],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let result: Value = serde_json::from_str(&result)?;
    assert_eq!(phase, "cancelled");
    assert_eq!(result["message_id"], id);
    assert_eq!(result["result"], "cancelled");
    assert_eq!(result["status"], "cancelled");
    assert!(attempts(&db, "unit")?.is_empty());
    Ok(())
}
#[test]
fn active_receipt_grace_confirms_without_unknown_and_stays_unsettled() -> Result<()> {
    for channel in ["terminal", "tick"] {
        let mut db = database()?;
        own_input(&db)?;
        let id = enqueue(&mut db, "input awaiting native receipt")?;
        let Reply::Attempt(Some(attempt)) =
            super::intent(&mut db, intent_request(Some(id.clone()), channel), 1000)?
        else {
            return Err(Error::NotFound);
        };
        paste(&mut db, &attempt)?;
        submit(&mut db, &attempt)?;
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivering");
        assert!(crate::units::move_hooks::unsettled_delivery(&db, "unit")?);
        assert!(begin(&mut db, Some(id), channel)?.is_none());
        assert!(matches!(
            apply(
                &mut db,
                Request::NoInputEffect {
                    attempt: attempt.id.clone(),
                    reason: "not proof".into()
                },
                1001
            )?,
            Reply::Updated(false)
        ));
        apply(
            &mut db,
            Request::ReceiptIssue {
                attempt: attempt.id.clone(),
                reason: "partial native record".into(),
                terminal: false,
            },
            1002,
        )?;
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivering");
        assert!(confirmed(&mut db, evidence(&attempt))?);
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivered");
        assert!(!crate::units::move_hooks::unsettled_delivery(&db, "unit")?);
        assert!(matches!(
            apply(
                &mut db,
                Request::InputUncertain {
                    attempt: attempt.id.clone(),
                    reason: "deadline".into()
                },
                1005
            )?,
            Reply::Updated(false)
        ));
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivered");
    }
    Ok(())
}

#[test]
fn receipt_grace_expiry_and_restart_never_release_attempted_input() -> Result<()> {
    for end in ["deadline", "restart", "paste_restart"] {
        let mut db = database()?;
        own_input(&db)?;
        let id = enqueue(&mut db, "input awaiting native receipt")?;
        let Reply::Attempt(Some(attempt)) =
            super::intent(&mut db, intent_request(Some(id.clone()), "terminal"), 1000)?
        else {
            return Err(Error::NotFound);
        };
        paste(&mut db, &attempt)?;
        if end != "paste_restart" {
            submit(&mut db, &attempt)?;
        }
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivering");
        if end == "deadline" {
            apply(
                &mut db,
                Request::InputUncertain {
                    attempt: attempt.id.clone(),
                    reason: "deadline".into(),
                },
                1005,
            )?;
        } else {
            reservation::recover(&mut db, 1001)?;
        }
        let saved = queue(&db, "unit")?;
        assert_eq!(saved.messages[0].status, "delivery_unknown");
        assert!(saved.messages[0].error.is_some());
        reservation::recover(&mut db, 1006)?;
        assert_eq!(
            serde_json::to_value(queue(&db, "unit")?)?,
            serde_json::to_value(saved)?
        );
        assert!(begin(&mut db, Some(id), "terminal")?.is_none());
        assert_eq!(attempts(&db, "unit")?.len(), 1);
        assert_eq!(
            confirmed(&mut db, evidence(&attempt))?,
            end != "paste_restart"
        );
    }
    Ok(())
}

#[test]
fn terminal_receipt_failure_ends_grace_immediately() -> Result<()> {
    let mut db = database()?;
    own_input(&db)?;
    let id = enqueue(&mut db, "input awaiting native receipt")?;
    let Reply::Attempt(Some(attempt)) =
        super::intent(&mut db, intent_request(Some(id), "terminal"), 1000)?
    else {
        return Err(Error::NotFound);
    };
    paste(&mut db, &attempt)?;
    submit(&mut db, &attempt)?;
    apply(
        &mut db,
        Request::ReceiptIssue {
            attempt: attempt.id.clone(),
            reason: "unrelated native input".into(),
            terminal: true,
        },
        1001,
    )?;
    let saved = queue(&db, "unit")?;
    assert_eq!(saved.messages[0].status, "delivery_unknown");
    assert_eq!(
        saved.messages[0]
            .error
            .as_ref()
            .map(|value| &value["details"]["reason"]),
        Some(&json!("unrelated native input"))
    );
    assert!(confirmed(&mut db, evidence(&attempt))?);
    Ok(())
}

#[test]
fn unversioned_pending_input_reserves_and_pastes_in_the_original_conversation() -> Result<()> {
    for expected in [None, Some("session")] {
        let mut db = database()?;
        own_input(&db)?;
        db.execute("INSERT INTO unit_fresh_launches VALUES('launch')", [])?;
        db.execute("INSERT INTO unit_jobs VALUES('start','unit','start','launch','{\"launch\":{\"mode\":\"tui\"}}','finished')", [])?;
        db.execute("UPDATE units SET session_id=?1", [expected])?;
        db.execute("UPDATE runtime_observations SET session=?1,data='{\"first_input_ready\":true,\"complete\":false}'", [expected])?;
        crate::units::conversation::initialize(&db, "launch", 0, None)?;
        let id = enqueue(&mut db, "original unversioned input")?;
        db.execute("UPDATE delivery_queues SET payload=json_remove(payload,'$.messages[0].conversation_revision')", [])?;
        let original = queue(&db, "unit")?.messages.remove(0);
        let mut request = intent_request(Some(id.clone()), "terminal");
        request.fence.session = expected.map(String::from);
        request.source = None;
        let Reply::Attempt(Some(attempt)) = super::intent(&mut db, request, 1000)? else {
            return Err(Error::NotFound);
        };
        assert_eq!(attempt.input_stage, Some(InputStage::Reserved));
        assert!(matches!(
            apply(&mut db, Request::PasteIntent(attempt.id.clone()), 1001)?,
            Reply::Updated(true)
        ));
        let row = queue(&db, "unit")?.messages.remove(0);
        assert_eq!(row.id, id);
        assert_eq!(row.operation, original.operation);
        assert_eq!(row.text, original.text);
        assert_eq!(row.conversation_revision, Some(0));
        assert_eq!(row.status, "delivering");
        assert!(matches!(
            apply(&mut db, Request::PasteIntent(attempt.id), 1002)?,
            Reply::Updated(false)
        ));
    }
    Ok(())
}

#[test]
fn unversioned_reserved_input_recovers_without_reassigning_a_changed_conversation() -> Result<()> {
    for revision in [0, 1] {
        let mut db = database()?;
        own_input(&db)?;
        let id = enqueue(&mut db, "original reserved input")?;
        let original = queue(&db, "unit")?.messages.remove(0);
        let Reply::Attempt(Some(attempt)) =
            super::intent(&mut db, intent_request(Some(id.clone()), "terminal"), 1000)?
        else {
            return Err(Error::NotFound);
        };
        db.execute("UPDATE delivery_queues SET payload=json_remove(payload,'$.messages[0].conversation_revision')", [])?;
        db.execute("UPDATE delivery_attempts SET payload=json_set(payload,'$.receipt_closed',json('true'),'$.receipt_diagnostic','Paste intent refused changed input ownership; native receipt attribution is closed') WHERE id=?1", [&attempt.id])?;
        db.execute(
            "INSERT INTO unit_conversation_generations VALUES('unit',?1)",
            [revision],
        )?;
        reservation::recover(&mut db, 1001)?;
        let row = queue(&db, "unit")?.messages.remove(0);
        assert_eq!(row.status, "pending");
        assert_eq!(row.id, id);
        assert_eq!(row.operation, original.operation);
        assert_eq!(row.text, original.text);
        assert_eq!(
            row.error.ok_or(Error::NotFound)?["details"]["input_outcome"],
            "not_attempted"
        );
        assert!(attempts(&db, "unit")?.is_empty());
        assert!(matches!(
            apply(&mut db, Request::PasteIntent(attempt.id), 1002)?,
            Reply::Updated(false)
        ));
        let next = begin(&mut db, Some(id), "terminal")?;
        if revision == 0 {
            let next = next.ok_or(Error::NotFound)?;
            submit(&mut db, &next)?;
            assert!(confirmed(&mut db, evidence(&next))?);
        } else {
            assert!(next.is_none());
            assert_ne!(
                queue(&db, "unit")?.messages[0].conversation_revision,
                Some(1)
            );
        }
    }
    Ok(())
}

#[test]
fn no_effect_recovery_reuses_the_original_row_without_erasing_native_facts() -> Result<()> {
    for native_history in [false, true] {
        let mut db = database()?;
        own_input(&db)?;
        let id = enqueue(&mut db, "one original accepted input")?;
        let original = queue(&db, "unit")?.messages.remove(0);
        let Reply::Attempt(Some(attempt)) =
            super::intent(&mut db, intent_request(Some(id.clone()), "terminal"), 1000)?
        else {
            return Err(Error::NotFound);
        };
        if native_history {
            crate::units::conversation::record_input(&db, "launch")?;
            crate::units::conversation::record_history(&db, "launch")?;
            crate::units::conversation::record_source(&db, "launch")?;
        }
        let before = crate::units::conversation::read(&db, "unit", "launch")?;
        reservation::recover(&mut db, 1001)?;
        let after = crate::units::conversation::read(&db, "unit", "launch")?;
        assert_eq!(
            (
                before.input_seen,
                before.history_seen,
                before.transcript_bound
            ),
            (after.input_seen, after.history_seen, after.transcript_bound)
        );
        let row = queue(&db, "unit")?.messages.remove(0);
        assert_eq!(row.id, original.id);
        assert_eq!(row.operation, original.operation);
        assert_eq!(row.text, original.text);
        assert_eq!(row.conversation_revision, original.conversation_revision);
        assert_eq!(row.status, "pending");
        assert_eq!(
            row.error.ok_or(Error::NotFound)?["details"]["input_outcome"],
            "not_attempted"
        );
        assert!(attempts(&db, "unit")?.is_empty());
        assert!(matches!(
            apply(&mut db, Request::PasteIntent(attempt.id.clone()), 1001)?,
            Reply::Updated(false)
        ));
        assert!(matches!(
            apply(
                &mut db,
                Request::NoInputEffect {
                    attempt: attempt.id,
                    reason: "repeat".into()
                },
                1001
            )?,
            Reply::Updated(false)
        ));
        let next = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
        assert_ne!(next.input_stage, Some(InputStage::Reserved));
        submit(&mut db, &next)?;
        assert!(confirmed(&mut db, evidence(&next))?);
        assert_eq!(
            queue(&db, "unit")?.messages[0].native_event_id,
            Some(format!("native-{}", next.id))
        );
    }
    Ok(())
}

#[test]
fn paste_request_and_legacy_unknown_never_recover_as_not_attempted() -> Result<()> {
    for channel in ["terminal", "tick", "draft"] {
        for legacy in [false, true] {
            let mut db = database()?;
            let id = enqueue(&mut db, "uncertain native input")?;
            let attempt = begin(&mut db, Some(id), channel)?.ok_or(Error::NotFound)?;
            if legacy {
                db.execute("UPDATE delivery_attempts SET payload=json_remove(payload,'$.input_stage') WHERE id=?1",[&attempt.id])?;
            }
            assert!(matches!(
                apply(
                    &mut db,
                    Request::NoInputEffect {
                        attempt: attempt.id.clone(),
                        reason: "transport failed".into()
                    },
                    1001
                )?,
                Reply::Updated(false)
            ));
            reservation::recover(&mut db, 1002)?;
            assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
            assert_eq!(attempts(&db, "unit")?.len(), 1);
            assert!(begin(&mut db, attempt.message.clone(), channel)?.is_none());
        }
    }
    Ok(())
}

#[test]
fn reserved_paste_requires_the_original_authority_and_one_transition() -> Result<()> {
    for invalidation in [
        "none", "root", "token", "policy", "revision", "session", "closed",
    ] {
        let mut db = database()?;
        own_input(&db)?;
        let id = enqueue(&mut db, "reserved input")?;
        let Reply::Attempt(Some(attempt)) =
            super::intent(&mut db, intent_request(Some(id), "terminal"), 1000)?
        else {
            return Err(Error::NotFound);
        };
        match invalidation {
            "root" => {
                db.execute("UPDATE launch_roots SET native_start='ticks:9'", [])?;
            }
            "token" => {
                db.execute("UPDATE delivery_input_tokens SET token='later-owner'", [])?;
            }
            "policy" => {
                db.execute("UPDATE meta SET policy_revision=1", [])?;
            }
            "revision" => {
                db.execute(
                    "INSERT INTO unit_conversation_generations VALUES('unit',1)",
                    [],
                )?;
            }
            "session" => {
                db.execute("UPDATE units SET session_id='other-session'", [])?;
            }
            "closed" => {
                db.execute("UPDATE units SET closed=1001", [])?;
            }
            _ => {}
        }
        assert!(
            matches!(apply(&mut db,Request::PasteIntent(attempt.id.clone()),1001)?,Reply::Updated(changed) if changed==(invalidation=="none"))
        );
        assert!(matches!(
            apply(&mut db, Request::PasteIntent(attempt.id), 1001)?,
            Reply::Updated(false)
        ));
    }
    Ok(())
}
#[test]
fn edited_input_recovery_preserves_operation_and_rejects_wrong_association() -> Result<()> {
    for wrong in [false, true] {
        let mut db = database()?;
        own_input(&db)?;
        let id = enqueue(&mut db, "original body")?;
        let original = queue(&db, "unit")?;
        let operation = original.messages[0].operation.clone();
        mutate(
            &mut db,
            Action::Edit {
                unit: "unit".into(),
                revision: original.revision,
                id: id.clone(),
                text: "edited body".into(),
            },
            false,
        )?;
        let Reply::Attempt(Some(attempt)) =
            super::intent(&mut db, intent_request(Some(id.clone()), "terminal"), 1000)?
        else {
            return Err(Error::NotFound);
        };
        if wrong {
            db.execute("UPDATE operations SET result=json_set(result,'$.message_id','different-message') WHERE id=?1",[&operation])?;
        }
        assert!(
            matches!(apply(&mut db,Request::NoInputEffect{attempt:attempt.id.clone(),reason:"not ready".into()},1001)?,Reply::Updated(value) if value!=wrong)
        );
        if wrong {
            assert_eq!(queue(&db, "unit")?.messages[0].status, "delivering");
            continue;
        }
        reservation::recover(&mut db, 1002)?;
        let row = queue(&db, "unit")?.messages.remove(0);
        assert_eq!(row.id, id);
        assert_eq!(row.operation, operation);
        assert_eq!(row.text, "edited body");
        assert_eq!(row.status, "pending");
        let next = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
        assert_eq!(next.text, "edited body");
        submit(&mut db, &next)?;
        assert!(confirmed(&mut db, evidence(&next))?);
    }
    Ok(())
}
#[test]
fn first_input_reservation_does_not_claim_an_external_effect() -> Result<()> {
    for expected in [None, Some("session")] {
        let mut db = database()?;
        own_input(&db)?;
        db.execute("INSERT INTO unit_fresh_launches VALUES('launch')", [])?;
        db.execute("INSERT INTO unit_jobs VALUES('start','unit','start','launch','{\"launch\":{\"mode\":\"tui\"}}','finished')", [])?;
        db.execute("UPDATE units SET session_id=?1", [expected])?;
        db.execute("UPDATE runtime_observations SET session=?1,data='{\"first_input_ready\":true,\"complete\":false}'", [expected])?;
        crate::units::conversation::initialize(&db, "launch", 0, None)?;
        let id = enqueue(&mut db, "same accepted first input")?;
        let original = queue(&db, "unit")?.messages.remove(0);
        let operation: String = db.query_row(
            "SELECT phase || ':' || outcome || ':' || result FROM operations WHERE id=?1",
            [&original.operation],
            |row| row.get(0),
        )?;
        let mut intent = intent_request(Some(id.clone()), "terminal");
        intent.fence.session = expected.map(String::from);
        intent.source = None;
        let Reply::Attempt(Some(attempt)) = super::intent(&mut db, intent.clone(), 1000)? else {
            return Err(Error::NotFound);
        };
        let state = crate::units::conversation::read(&db, "unit", "launch")?;
        assert!(!state.input_seen && state.first_input());
        let row = queue(&db, "unit")?.messages.remove(0);
        assert_eq!(row.id, id);
        assert_eq!(row.operation, original.operation);
        assert_eq!(row.text, original.text);
        assert_eq!(row.status, "delivering");
        assert_eq!(
            operation,
            db.query_row(
                "SELECT phase || ':' || outcome || ':' || result FROM operations WHERE id=?1",
                [&original.operation],
                |row| row.get::<_, String>(0)
            )?
        );
        assert!(!confirmed(&mut db, evidence(&attempt))?);
        assert!(matches!(
            super::intent(&mut db, intent, 1000)?,
            Reply::Attempt(None)
        ));
    }
    Ok(())
}
#[test]
fn first_input_requires_ready_launch_and_binds_only_observed_receipt() -> Result<()> {
    for (expected, old_event) in [
        (None, false),
        (None, true),
        (Some("session"), false),
        (Some("session"), true),
    ] {
        let mut db = database()?;
        db.execute("INSERT INTO unit_fresh_launches VALUES('launch')", [])?;
        db.execute("INSERT INTO unit_jobs VALUES('start','unit','start','launch','{\"launch\":{\"mode\":\"tui\"}}','finished')", [])?;
        db.execute("UPDATE units SET session_id=?1", [expected])?;
        db.execute(
            "UPDATE runtime_observations SET session=?1,data='{}'",
            [expected],
        )?;
        let message = enqueue(&mut db, "first exact input")?;
        let mut intent = intent_request(Some(message.clone()), "terminal");
        intent.fence.session = expected.map(String::from);
        intent.source = None;
        assert!(matches!(
            super::intent(&mut db, intent.clone(), 1000)?,
            Reply::Attempt(None)
        ));
        db.execute("UPDATE runtime_observations SET data='{\"first_input_ready\":true,\"complete\":false}'", [])?;
        let mut stale = intent.clone();
        stale.fence.launch = "stale-launch".into();
        assert!(matches!(
            super::intent(&mut db, stale, 1000),
            Err(Error::RevisionChanged)
        ));
        let Reply::Attempt(Some(attempt)) = super::intent(&mut db, intent.clone(), 1000)? else {
            return Err(Error::NotFound);
        };
        assert!(matches!(
            super::intent(&mut db, intent, 1000)?,
            Reply::Attempt(None)
        ));
        submit(&mut db, &attempt)?;
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivering");
        assert!(!confirmed(&mut db, evidence(&attempt))?);
        let binding = crate::units::SessionEvidence::StartingTranscript {
            path: "/fixture/transcript".into(),
            device: 1,
            inode: 2,
        };
        let mut stale_root = attempt.process.clone();
        stale_root.native_start = "ticks:8".into();
        bind_first_input(&db, &stale_root, "fixture", "%1", "session", &binding)?;
        let payload: String = db.query_row(
            "SELECT payload FROM delivery_attempts WHERE id=?1",
            [&attempt.id],
            |row| row.get(0),
        )?;
        assert_eq!(
            serde_json::from_str::<Attempt>(&payload)?
                .fence
                .session
                .as_deref(),
            expected
        );
        if expected.is_some() {
            bind_first_input(
                &db,
                &attempt.process,
                "fixture",
                "%1",
                "foreign-session",
                &binding,
            )?;
            let unchanged: String = db.query_row(
                "SELECT payload FROM delivery_attempts WHERE id=?1",
                [&attempt.id],
                |row| row.get(0),
            )?;
            let unchanged: Attempt = serde_json::from_str(&unchanged)?;
            assert!(unchanged.source.is_none());
            assert_eq!(unchanged.fence.session.as_deref(), expected);
        }
        bind_first_input(&db, &attempt.process, "fixture", "%1", "session", &binding)?;
        db.execute("UPDATE units SET session_id='session'", [])?;
        if old_event {
            let mut old = evidence(&attempt);
            old.ts = 998.0;
            assert!(!confirmed(&mut db, old)?);
            assert!(confirmed(&mut db, evidence(&attempt))?);
            assert_eq!(queue(&db, "unit")?.messages[0].status, "delivered");
            continue;
        }
        let mut wrong = evidence(&attempt);
        if let Some(source) = wrong.source.as_mut() {
            source.inode = 3;
        }
        assert!(!confirmed(&mut db, wrong)?);
        assert!(confirmed(&mut db, evidence(&attempt))?);
        assert!(!confirmed(&mut db, evidence(&attempt))?);
        let queue = queue(&db, "unit")?;
        assert_eq!(queue.messages[0].status, "delivered");
        assert_eq!(queue.messages[0].session_id.as_deref(), Some("session"));
        bind_first_input(
            &db,
            &attempt.process,
            "fixture",
            "%1",
            "replacement",
            &binding,
        )?;
        let payload: String = db.query_row(
            "SELECT payload FROM delivery_attempts WHERE id=?1",
            [&attempt.id],
            |row| row.get(0),
        )?;
        assert_eq!(
            serde_json::from_str::<Attempt>(&payload)?
                .fence
                .session
                .as_deref(),
            Some("session")
        );
    }
    Ok(())
}
#[test]
fn stop_intent_survives_reopen_without_stdout_and_never_replays() -> Result<()> {
    let mut db = database()?;
    insert_decision(&db, "d-fixture")?;
    answer(&mut db, "d-fixture")?;
    let attempt = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
    assert_eq!(
        attempt.text,
        "Answers arrived while you were working:\n[answer d-fixture] Q: Which? — A: verbatim\nanswer"
    );
    assert_eq!(decision(&db, "d-fixture")?.status, "delivery_unknown");
    for channel in ["Stop", "SessionStart", "terminal"] {
        assert!(begin(&mut db, None, channel)?.is_none());
    }
    db.execute_batch(SCHEMA)?;
    assert!(begin(&mut db, None, "Stop")?.is_none());
    assert!(!decision(&db, "d-fixture")?.delivered);
    assert!(confirmed(&mut db, evidence(&attempt))?);
    assert!(decision(&db, "d-fixture")?.delivered);
    assert!(begin(&mut db, None, "Stop")?.is_none());
    Ok(())
}
fn unsubmitted_native_attempt(db: &mut Connection, text: &str) -> Result<Attempt> {
    let message = enqueue(db, text)?;
    let mut intent = intent_request(Some(message), "terminal");
    intent.receipt_rule = ReceiptRule::NativeWhitespaceV1;
    match apply(db, Request::Intent(Box::new(intent)), 1000)? {
        Reply::Attempt(Some(mut attempt)) => {
            paste(db, &attempt)?;
            attempt.input_stage = Some(InputStage::PasteRequested);
            Ok(*attempt)
        }
        _ => Err(Error::NotFound),
    }
}
fn native_attempt(db: &mut Connection, text: &str) -> Result<Attempt> {
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM launch_roots)", [], |row| {
        row.get::<_, bool>(0)
    })? {
        own_input(db)?;
    }
    let attempt = unsubmitted_native_attempt(db, text)?;
    assert!(matches!(
        apply(db, Request::SubmitIntent(attempt.id.clone()), 1000)?,
        Reply::Updated(true)
    ));
    Ok(attempt)
}
#[test]
fn native_receipt_mismatch_does_not_prevent_later_confirmation() -> Result<()> {
    let mut db = database()?;
    let attempt = native_attempt(&mut db, "intended text")?;
    let mut first = evidence(&attempt);
    first.text = "different complete native input ".repeat(2048);
    first.native_id = "native-first".into();
    assert!(!confirmed(&mut db, first)?);
    db.execute_batch(SCHEMA)?;
    let mut later = evidence(&attempt);
    later.native_id = "native-later".into();
    later.source.as_mut().ok_or(Error::NotFound)?.offset = 200;
    assert!(confirmed(&mut db, later)?);
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivered");
    Ok(())
}
#[test]
fn native_receipt_before_submit_cannot_confirm_manual_input() -> Result<()> {
    for text in ["intended text", "intendedtext"] {
        let mut db = database()?;
        let attempt = unsubmitted_native_attempt(&mut db, "intended text")?;
        let mut native = evidence(&attempt);
        native.text = text.into();
        assert!(!confirmed(&mut db, native)?);
        apply(
            &mut db,
            Request::Supersede {
                fence: attempt.fence.clone(),
            },
            1001,
        )?;
        db.execute_batch(SCHEMA)?;
        assert!(!confirmed(&mut db, evidence(&attempt))?);
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
    }
    Ok(())
}
#[test]
fn native_submit_intent_is_fenced_once_and_survives_reopen() -> Result<()> {
    for invalidation in [
        "none",
        "token",
        "policy",
        "generation",
        "root",
        "diagnostic",
    ] {
        let mut db = database()?;
        own_input(&db)?;
        let attempt = unsubmitted_native_attempt(&mut db, "owned native input")?;
        match invalidation {
            "token" => {
                db.execute("UPDATE delivery_input_tokens SET token='newer-input'", [])?;
            }
            "policy" => {
                db.execute("UPDATE meta SET policy_revision=1", [])?;
            }
            "generation" => {
                db.execute(
                    "INSERT INTO unit_conversation_generations VALUES('unit',1)",
                    [],
                )?;
            }
            "root" => {
                db.execute("UPDATE launch_roots SET native_start='ticks:8'", [])?;
            }
            "diagnostic" => {
                db.execute("UPDATE units SET diagnostic='unavailable proof'", [])?;
            }
            _ => {}
        }
        assert!(
            matches!(apply(&mut db, Request::SubmitIntent(attempt.id.clone()), 1000)?, Reply::Updated(changed) if changed == (invalidation == "none"))
        );
        assert!(matches!(
            apply(&mut db, Request::SubmitIntent(attempt.id.clone()), 1000)?,
            Reply::Updated(false)
        ));
        db.execute_batch(SCHEMA)?;
        assert_eq!(
            confirmed(&mut db, evidence(&attempt))?,
            invalidation == "none"
        );
    }
    Ok(())
}
#[test]
fn native_hook_before_submit_closes_owner_without_restoring_effect_token() -> Result<()> {
    let mut db = database()?;
    own_input(&db)?;
    let attempt = unsubmitted_native_attempt(&mut db, "owned native input")?;
    apply(
        &mut db,
        Request::Supersede {
            fence: attempt.fence.clone(),
        },
        1000,
    )?;
    assert!(matches!(
        apply(&mut db, Request::SubmitIntent(attempt.id.clone()), 1000)?,
        Reply::Updated(false)
    ));
    assert!(!confirmed(&mut db, evidence(&attempt))?);
    db.execute_batch(SCHEMA)?;
    assert!(attempts(&db, "unit")?[0].receipt_closed);
    assert!(!attempts(&db, "unit")?[0].submit_intended);
    Ok(())
}
#[test]
fn receipt_diagnostics_are_visible_idempotent_and_do_not_replay() -> Result<()> {
    let mut db = database()?;
    let attempt = native_attempt(&mut db, "original input")?;
    for index in 0..3 {
        let reply = apply(
            &mut db,
            Request::ReceiptIssue {
                attempt: attempt.id.clone(),
                reason: "Native receipt source is unavailable (PermissionDenied)".into(),
                terminal: false,
            },
            1001,
        )?;
        assert!(matches!(reply, Reply::Updated(changed) if changed == (index == 0)));
    }
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivering");
    expire_receipt(&mut db, &attempt)?;
    let saved = queue(&db, "unit")?;
    assert_eq!(saved.messages[0].status, "delivery_unknown");
    assert_eq!(saved.messages[0].text, "original input");
    assert_eq!(
        saved.messages[0].error.as_ref().ok_or(Error::NotFound)?["details"]["reason"],
        "Native receipt source is unavailable (PermissionDenied)"
    );
    assert!(begin(&mut db, attempt.message.clone(), "terminal")?.is_none());
    assert!(confirmed(&mut db, evidence(&attempt))?);
    assert!(queue(&db, "unit")?.messages[0].error.is_none());
    Ok(())
}
#[test]
fn legacy_closed_receipt_recovers_after_schema_reopen() -> Result<()> {
    let mut db = database()?;
    let attempt = native_attempt(&mut db, "original input")?;
    apply(
        &mut db,
        Request::ReceiptIssue {
            attempt: attempt.id.clone(),
            reason: "Legacy parser refused a new format".into(),
            terminal: true,
        },
        1001,
    )?;
    db.execute_batch(SCHEMA)?;
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
    assert!(attempts(&db, "unit")?[0].can_reconcile());
    assert!(confirmed(&mut db, evidence(&attempt))?);
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivered");
    assert!(queue(&db, "unit")?.messages[0].error.is_none());
    Ok(())
}

#[test]
fn existing_confirmed_queue_backfills_native_event_consumption() -> Result<()> {
    let mut db = database()?;
    let first = native_attempt(&mut db, "first input")?;
    let native = evidence(&first);
    let native_id = native.native_id.clone();
    assert!(confirmed(&mut db, native)?);
    db.execute("DELETE FROM delivery_native_receipts", [])?;
    db.execute_batch(SCHEMA)?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM delivery_native_receipts", [], |row| {
            row.get::<_, i64>(0)
        })?,
        1
    );
    let second = native_attempt(&mut db, "firstinput")?;
    let mut reused = evidence(&second);
    reused.native_id = native_id;
    assert!(!confirmed(&mut db, reused)?);
    Ok(())
}
#[test]
fn native_receipt_event_cannot_settle_two_equivalent_attempts() -> Result<()> {
    let mut db = database()?;
    let first = native_attempt(&mut db, "a b")?;
    let mut original = evidence(&first);
    original.native_id = "one-native-event".into();
    assert!(confirmed(&mut db, original)?);
    let second = native_attempt(&mut db, "ab")?;
    let mut duplicate = evidence(&second);
    duplicate.native_id = "one-native-event".into();
    duplicate.text = "a b".into();
    assert!(!confirmed(&mut db, duplicate)?);
    expire_receipt(&mut db, &second)?;
    assert_eq!(queue(&db, "unit")?.messages[1].status, "delivery_unknown");
    Ok(())
}
#[test]
fn later_submit_does_not_close_message_receipt() -> Result<()> {
    for submits in [1, 2] {
        let mut db = database()?;
        let attempt = native_attempt(&mut db, "owned input")?;
        for _ in 0..submits {
            apply(
                &mut db,
                Request::Supersede {
                    fence: attempt.fence.clone(),
                },
                1000,
            )?;
        }
        assert!(confirmed(&mut db, evidence(&attempt))?);
    }
    Ok(())
}

#[test]
fn newer_hook_context_keeps_message_receipt_recoverable() -> Result<()> {
    let mut db = database()?;
    let first = native_attempt(&mut db, "prior native input")?;
    insert_decision(&db, "d-new-context")?;
    answer(&mut db, "d-new-context")?;
    let second = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
    assert_eq!(second.receipt_rule, ReceiptRule::Exact);
    assert!(confirmed(&mut db, evidence(&first))?);
    assert!(confirmed(&mut db, evidence(&second))?);
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivered");
    Ok(())
}
fn exact_hook_attempt(db: &mut Connection, channel: &str) -> Result<Attempt> {
    insert_decision(db, "hook-receipt")?;
    answer(db, "hook-receipt")?;
    begin(db, None, channel)?.ok_or(Error::NotFound)
}

#[test]
fn submitted_message_receipt_survives_owner_replacement() -> Result<()> {
    for channel in ["terminal", "tick"] {
        let mut db = database()?;
        let id = enqueue(&mut db, "exact submitted input")?;
        let attempt = begin(&mut db, Some(id), channel)?.ok_or(Error::NotFound)?;
        submit(&mut db, &attempt)?;
        db.execute("DELETE FROM delivery_receipt_owners WHERE unit='unit'", [])?;
        db.execute_batch(SCHEMA)?;
        assert!(confirmed(&mut db, evidence(&attempt))?);
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivered");
    }
    Ok(())
}

#[test]
fn exact_hook_receipt_cannot_skip_an_intervening_native_user() -> Result<()> {
    for channel in ["Stop", "SessionStart"] {
        let mut db = database()?;
        let attempt = exact_hook_attempt(&mut db, channel)?;
        let mut other = evidence(&attempt);
        other.native_id = "manual-other".into();
        other.text = "other manual input".into();
        assert!(!confirmed(&mut db, other)?);
        db.execute_batch(SCHEMA)?;
        assert!(!confirmed(&mut db, evidence(&attempt))?);
        assert_eq!(decision(&db, "hook-receipt")?.status, "delivery_unknown");
    }
    Ok(())
}

#[test]
fn exact_hook_receipt_requires_its_unsuperseded_owner() -> Result<()> {
    for channel in ["Stop", "SessionStart"] {
        for boundary in ["manual", "control", "legacy"] {
            let mut db = database()?;
            let attempt = exact_hook_attempt(&mut db, channel)?;
            match boundary {
                "manual" => {
                    apply(
                        &mut db,
                        Request::Supersede {
                            fence: attempt.fence.clone(),
                        },
                        1000,
                    )?;
                }
                "control" => {
                    let tx = db.transaction()?;
                    close_receipt_owner(
                        &tx,
                        "unit",
                        "A native control closed receipt attribution",
                        1000,
                    )?;
                    tx.commit()?;
                }
                _ => {
                    db.execute("DELETE FROM delivery_receipt_owners WHERE unit='unit'", [])?;
                }
            }
            db.execute_batch(SCHEMA)?;
            assert!(!confirmed(&mut db, evidence(&attempt))?);
            assert!(!decision(&db, "hook-receipt")?.delivered);
        }
    }
    Ok(())
}

#[test]
fn legacy_terminal_without_submit_proof_cannot_claim_later_manual_input() -> Result<()> {
    for channel in ["terminal", "tick"] {
        let mut db = database()?;
        let id = enqueue(&mut db, "legacy exact input")?;
        let attempt = begin(&mut db, Some(id.clone()), channel)?.ok_or(Error::NotFound)?;
        let mut stored = serde_json::to_value(&attempt)?;
        let fields = stored.as_object_mut().ok_or(Error::NotFound)?;
        for field in [
            "receipt_rule",
            "submit_intended",
            "receipt_closed",
            "receipt_diagnostic",
        ] {
            fields.remove(field);
        }
        db.execute(
            "UPDATE delivery_attempts SET payload=?1 WHERE id=?2",
            params![stored.to_string(), attempt.id],
        )?;
        db.execute("DELETE FROM delivery_receipt_owners WHERE unit='unit'", [])?;
        db.execute_batch(SCHEMA)?;
        let restored = attempts(&db, "unit")?
            .into_iter()
            .find(|row| row.id == attempt.id)
            .ok_or(Error::NotFound)?;
        assert_eq!(restored.receipt_rule, ReceiptRule::Exact);
        assert!(!restored.submit_intended);
        let mut other = evidence(&attempt);
        other.native_id = "manual-other".into();
        other.text = "other manual input".into();
        assert!(!confirmed(&mut db, other)?);
        db.execute_batch(SCHEMA)?;
        let mut identical = evidence(&attempt);
        identical.native_id = "manual-identical".into();
        assert!(!confirmed(&mut db, identical)?);
        let after = queue(&db, "unit")?;
        assert_eq!(after.messages[0].id, id);
        assert_eq!(after.messages[0].text, "legacy exact input");
        assert_eq!(after.messages[0].status, "delivery_unknown");
        assert_eq!(
            db.query_row("SELECT count(*) FROM delivery_receipts", [], |row| row
                .get::<_, i64>(0))?,
            0
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM delivery_native_receipts", [], |row| {
                row.get::<_, i64>(0)
            })?,
            0
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM delivery_attempts", [], |row| row
                .get::<_, i64>(0))?,
            1
        );
    }
    Ok(())
}

#[test]
fn confirmed_legacy_receipt_survives_missing_submit_fields_and_reopen() -> Result<()> {
    let mut db = database()?;
    let attempt = native_attempt(&mut db, "confirmed legacy input")?;
    assert!(confirmed(&mut db, evidence(&attempt))?);
    let before = serde_json::to_value(queue(&db, "unit")?)?;
    let receipt: String = db.query_row(
        "SELECT native_id FROM delivery_native_receipts WHERE attempt=?1",
        [&attempt.id],
        |row| row.get(0),
    )?;
    db.execute("UPDATE delivery_attempts SET payload=json_remove(payload,'$.receipt_rule','$.submit_intended','$.receipt_closed','$.receipt_diagnostic') WHERE id=?1", [&attempt.id])?;
    db.execute_batch(SCHEMA)?;
    assert_eq!(serde_json::to_value(queue(&db, "unit")?)?, before);
    assert_eq!(
        db.query_row(
            "SELECT native_id FROM delivery_native_receipts WHERE attempt=?1",
            [&attempt.id],
            |row| row.get::<_, String>(0)
        )?,
        receipt
    );
    assert!(!confirmed(&mut db, evidence(&attempt))?);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM delivery_native_receipts WHERE attempt=?1",
            [&attempt.id],
            |row| row.get::<_, i64>(0)
        )?,
        1
    );
    Ok(())
}

#[test]
fn legacy_receipt_without_rule_stays_exact_after_schema_reopen() -> Result<()> {
    for text in ["exact input", "  exact\tinput  "] {
        let mut db = database()?;
        let id = enqueue(&mut db, "  exact\tinput  ")?;
        let attempt = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
        submit(&mut db, &attempt)?;
        db.execute("UPDATE delivery_attempts SET payload=json_remove(payload,'$.receipt_rule') WHERE id=?1", [&attempt.id])?;
        db.execute_batch(SCHEMA)?;
        let restored = attempts(&db, "unit")?.remove(0);
        assert_eq!(restored.receipt_rule, ReceiptRule::Exact);
        assert!(restored.submit_intended);
        let mut observed = evidence(&attempt);
        observed.text = text.into();
        assert_eq!(confirmed(&mut db, observed)?, text == attempt.text);
        assert_eq!(
            confirmed(&mut db, evidence(&attempt))?,
            text != attempt.text
        );
    }
    Ok(())
}

#[test]
fn native_receipt_keeps_every_non_whitespace_character() -> Result<()> {
    for text in [
        "alphaBeta",
        "alpha beta!",
        "alphabetaX",
        "alphabeta\u{200b}",
    ] {
        let mut db = database()?;
        let attempt = native_attempt(&mut db, "alpha beta")?;
        let mut changed = evidence(&attempt);
        changed.text = text.into();
        assert!(!confirmed(&mut db, changed)?, "{text}");
    }
    let mut db = database()?;
    let attempt = native_attempt(&mut db, "alpha beta")?;
    let mut spacing = evidence(&attempt);
    spacing.text = "\u{a0}alpha\u{2003}beta\t\n".into();
    assert!(confirmed(&mut db, spacing)?);
    Ok(())
}

#[test]
fn versioned_native_receipt_allows_whitespace_without_changing_payload() -> Result<()> {
    let mut db = database()?;
    let original = "  first\tsecond\r\nλ  ";
    let attempt = native_attempt(&mut db, original)?;
    assert_eq!(attempt.receipt_rule, ReceiptRule::NativeWhitespaceV1);
    let mut observed = evidence(&attempt);
    observed.text = "first    second\nλ".into();
    assert!(confirmed(&mut db, observed)?);
    assert_eq!(queue(&db, "unit")?.messages[0].text, original);
    let saved: String = db.query_row(
        "SELECT payload FROM delivery_attempts WHERE id=?1",
        [&attempt.id],
        |row| row.get(0),
    )?;
    let saved: Attempt = serde_json::from_str(&saved)?;
    assert_eq!(saved.text, original);
    assert!(saved.confirmed);
    Ok(())
}

#[test]
fn old_baseline_and_superseded_generic_tokens_cannot_confirm() -> Result<()> {
    let mut db = database()?;
    db.execute(
        "INSERT INTO runtime_transcript_events VALUES('unit','launch','old','{}',0)",
        [],
    )?;
    let id = enqueue(&mut db, "same text")?;
    let first = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
    submit(&mut db, &first)?;
    let mut old = evidence(&first);
    old.native_id = "old".into();
    assert!(!confirmed(&mut db, old)?);
    insert_decision(&db, "d-next")?;
    answer(&mut db, "d-next")?;
    let second = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
    let mut generic = evidence(&first);
    generic.token = Some(first.id.clone());
    generic.source = None;
    assert!(!confirmed(&mut db, generic)?);
    assert!(confirmed(&mut db, evidence(&first))?);
    assert!(confirmed(&mut db, evidence(&second))?);
    Ok(())
}
#[test]
fn uncertain_head_allows_later_input_after_priority_answers() -> Result<()> {
    let mut db = database()?;
    let first = enqueue(&mut db, "first")?;
    let second = enqueue(&mut db, "second")?;
    assert!(begin(&mut db, Some(second.clone()), "terminal")?.is_none());
    let unknown = begin(&mut db, Some(first.clone()), "terminal")?.ok_or(Error::NotFound)?;
    assert!(begin(&mut db, Some(first), "terminal")?.is_none());
    assert!(begin(&mut db, Some(second.clone()), "terminal")?.is_none());
    insert_decision(&db, "d-priority")?;
    answer(&mut db, "d-priority")?;
    let priority = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
    assert_eq!(priority.decisions, vec!["d-priority"]);
    assert!(!confirmed(&mut db, evidence(&unknown))?);
    assert!(confirmed(&mut db, evidence(&priority))?);
    assert!(begin(&mut db, Some(second), "terminal")?.is_some());
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
    Ok(())
}
#[test]
fn queue_cas_unknown_edit_and_capacity_are_atomic() -> Result<()> {
    let mut db = database()?;
    let id = enqueue(&mut db, "first")?;
    let before = queue(&db, "unit")?.revision;
    mutate(
        &mut db,
        Action::Edit {
            unit: "unit".into(),
            revision: before,
            id: id.clone(),
            text: "changed".into(),
        },
        false,
    )?;
    assert!(matches!(
        mutate(
            &mut db,
            Action::Cancel {
                unit: "unit".into(),
                revision: before,
                id: id.clone()
            },
            false
        ),
        Err(Error::DeliveryCode("queue_changed"))
    ));
    let attempt = begin(&mut db, Some(id.clone()), "terminal")?.ok_or(Error::NotFound)?;
    assert!(
        matches!(apply(&mut db, Request::PendingUnits, 1000)?, Reply::PendingUnits(units) if units == ["unit"])
    );
    let revision = queue(&db, "unit")?.revision;
    assert!(matches!(
        mutate(
            &mut db,
            Action::Edit {
                unit: "unit".into(),
                revision,
                id,
                text: "retry".into()
            },
            false
        ),
        Err(Error::DeliveryCode("queue_delivering"))
    ));
    for _ in 1..20 {
        enqueue(&mut db, "pending")?;
    }
    assert!(matches!(
        enqueue(&mut db, "overflow"),
        Err(Error::DeliveryCode("outbox_full"))
    ));
    assert_eq!(queue(&db, "unit")?.messages.len(), 20);
    submit(&mut db, &attempt)?;
    assert!(confirmed(&mut db, evidence(&attempt))?);
    assert!(
        matches!(apply(&mut db, Request::PendingUnits, 1000)?, Reply::PendingUnits(units) if units.is_empty())
    );
    enqueue(&mut db, "now fits")?;
    Ok(())
}
#[test]
fn work_units_skip_closed_queue_and_decision_history_within_a_fixed_query_budget() -> Result<()> {
    let mut db = database()?;
    enqueue(&mut db, "waiting")?;
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<500)
         INSERT INTO units SELECT 'old-'||i,'old-'||i,'fixture','{}','past-'||i,
         NULL,NULL,'closed',NULL,1,1000,1001,'start' FROM n;
         INSERT INTO delivery_queues SELECT id,1,json_set(payload,'$.unit',id,
         '$.messages[0].text',printf('%.*c',8192,'x'))
         FROM units CROSS JOIN delivery_queues WHERE closed IS NOT NULL AND unit='unit';
         INSERT INTO decisions(id,host,asker_key,asker_kind,asker,question,recommendation,options,
                               context,status,revision,created_at,updated_at,answer,answered_at,delivery)
         SELECT 'decision-'||id,host,'unit:'||id,'unit',json_object('kind','unit','unit',id),
                'Which?','one','[]','','answered',2,1000,1001,'one',1001,'pane'
         FROM units WHERE closed IS NOT NULL;
         INSERT INTO units VALUES('idle','idle','fixture','{}','idle-launch','idle-session',
                                  '%2','live',NULL,1,1000,NULL,'start');",
    )?;
    db.progress_handler(1000, Some(|| true))?;
    assert!(matches!(apply(&mut db, Request::WorkUnits, 1000)?,
        Reply::PendingUnits(units) if units == ["unit"]));
    Ok(())
}

#[test]
fn work_units_include_queued_answers_and_uncertain_deliveries() -> Result<()> {
    let mut db = database()?;
    let work = |db: &mut Connection| -> Result<Vec<String>> {
        match apply(db, Request::WorkUnits, 1000)? {
            Reply::PendingUnits(units) => Ok(units),
            _ => Err(Error::NotFound),
        }
    };
    let check = |db: &mut Connection| -> Result<()> {
        assert_eq!(work(db)?, ["unit"]);
        db.execute("UPDATE units SET closed=1001", [])?;
        assert!(work(db)?.is_empty());
        db.execute("UPDATE units SET closed=NULL,phase='stopped'", [])?;
        assert!(work(db)?.is_empty());
        db.execute("UPDATE units SET phase='live'", [])?;
        assert_eq!(work(db)?, ["unit"]);
        Ok(())
    };
    assert!(work(&mut db)?.is_empty());
    let id = enqueue(&mut db, "queued")?;
    check(&mut db)?;
    let attempt = begin(&mut db, Some(id), "tick")?.ok_or(Error::NotFound)?;
    check(&mut db)?;
    submit(&mut db, &attempt)?;
    assert!(confirmed(&mut db, evidence(&attempt))?);
    assert!(work(&mut db)?.is_empty());
    insert_decision(&db, "decision")?;
    assert!(work(&mut db)?.is_empty());
    answer(&mut db, "decision")?;
    check(&mut db)?;
    let attempt = begin(&mut db, None, "tick")?.ok_or(Error::NotFound)?;
    check(&mut db)?;
    submit(&mut db, &attempt)?;
    assert!(confirmed(&mut db, evidence(&attempt))?);
    assert!(work(&mut db)?.is_empty());
    Ok(())
}
#[test]
fn dry_run_and_forgery_leave_all_rows_and_clock_unchanged() -> Result<()> {
    let mut db = database()?;
    let counts = |db: &Connection| -> Result<(u64, u64, u64, u64)> {
        Ok((
            db.query_row("SELECT count(*) FROM operations", [], |row| {
                unsigned(row, 0)
            })?,
            db.query_row("SELECT count(*) FROM events", [], |row| unsigned(row, 0))?,
            db.query_row("SELECT count(*) FROM delivery_queues", [], |row| {
                unsigned(row, 0)
            })?,
            db.query_row("SELECT clock_floor FROM meta", [], |row| unsigned(row, 0))?,
        ))
    };
    let before = counts(&db)?;
    mutate(
        &mut db,
        Action::Send {
            unit: "unit".into(),
            launch: None,
            conversation_revision: None,
            text: "plan".into(),
            attachments: vec![],
            draft: false,
        },
        true,
    )?;
    assert_eq!(before, counts(&db)?);
    for forged in [
        "prefix [ ANSWER x]",
        "[\n\tanswer x]",
        "[answer]",
        "[answer-foo]",
        "[anſwer forged]",
    ] {
        assert!(matches!(
            enqueue(&mut db, forged),
            Err(Error::AnswerForgery)
        ));
    }
    assert_eq!(before, counts(&db)?);
    assert!(forbid_forgery("[answering] is ordinary text").is_ok());
    Ok(())
}
#[test]
fn operator_resolution_closes_unknown_without_receipt_or_input() -> Result<()> {
    let mut db = database()?;
    insert_decision(&db, "d-resolve")?;
    answer(&mut db, "d-resolve")?;
    let attempt = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
    mutate(
        &mut db,
        Action::Resolve {
            id: "d-resolve".into(),
        },
        false,
    )?;
    assert_eq!(decision(&db, "d-resolve")?.status, "resolved");
    assert!(!decision(&db, "d-resolve")?.delivered);
    assert!(confirmed(&mut db, evidence(&attempt))?);
    assert_eq!(decision(&db, "d-resolve")?.status, "resolved");
    assert!(!decision(&db, "d-resolve")?.delivered);
    assert!(begin(&mut db, None, "terminal")?.is_none());
    mutate(
        &mut db,
        Action::Resolve {
            id: "d-resolve".into(),
        },
        false,
    )?;
    Ok(())
}
fn send_mutation(text: &str) -> Result<Mutation> {
    Ok(Mutation {
        authorization: authorization(),
        generation: "generation".into(),
        key: RequestKey::generate(1000)?,
        action: Action::Send {
            unit: "unit".into(),
            launch: None,
            conversation_revision: None,
            text: text.into(),
            attachments: vec![],
            draft: false,
        },
        dry_run: false,
        answered_by: None,
    })
}
#[test]
fn durable_admission_replays_key_and_refuses_payload_reuse() -> Result<()> {
    let mut db = database()?;
    let mutation = send_mutation("once")?;
    apply(&mut db, Request::Mutate(Box::new(mutation.clone())), 1000)?;
    apply(&mut db, Request::Mutate(Box::new(mutation.clone())), 1000)?;
    assert_eq!(queue(&db, "unit")?.messages.len(), 1);
    let mut changed = mutation;
    if let Action::Send { text, .. } = &mut changed.action {
        *text = "different".into();
    }
    assert!(matches!(
        apply(&mut db, Request::Mutate(Box::new(changed)), 1000),
        Err(Error::IdempotencyConflict(_))
    ));
    Ok(())
}
#[test]
fn attachment_receipts_keep_only_two_hundred_confirmed_snapshots() -> Result<()> {
    let mut db = database()?;
    let descriptor = attachments::Attachment {
        name: "source.txt".into(),
        host_path: "/fixture/source.txt".into(),
        size: 1,
        kind: "file".into(),
        host: "fixture".into(),
        delivery: "host_reference".into(),
        sha256: "a".repeat(64),
        line_start: None,
        line_end: None,
    };
    let mut first = String::new();
    for index in 0..201 {
        let Reply::Accepted {
            operation, result, ..
        } = mutate(
            &mut db,
            Action::Send {
                unit: "unit".into(),
                launch: None,
                conversation_revision: None,
                text: format!("message {index}"),
                attachments: vec![descriptor.clone()],
                draft: false,
            },
            false,
        )?
        else {
            return Err(Error::NotFound);
        };
        apply(&mut db, Request::Arm(operation), 1000)?;
        let mut intent =
            intent_request(result["message_id"].as_str().map(String::from), "terminal");
        intent.attachments = vec![descriptor.clone()];
        let Reply::Attempt(Some(attempt)) =
            apply(&mut db, Request::Intent(Box::new(intent)), 1000)?
        else {
            return Err(Error::NotFound);
        };
        if index == 0 {
            first = attempt.id.clone();
        }
        submit(&mut db, &attempt)?;
        let mut proof = evidence(&attempt);
        proof.native_id = format!("native-{index}");
        assert!(confirmed(&mut db, proof)?);
    }
    let count: u64 = db.query_row("SELECT count(*) FROM delivery_receipts", [], |row| {
        unsigned(row, 0)
    })?;
    assert_eq!(count, 200);
    let retained: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_receipts WHERE attempt=?1)",
        [first],
        |row| row.get(0),
    )?;
    assert!(!retained);
    Ok(())
}
#[test]
fn captured_launch_and_close_fence_queue_acceptance_atomically() -> Result<()> {
    let mut db = database()?;
    let action = |launch: &str| Action::Send {
        unit: "unit".into(),
        launch: Some(launch.into()),
        conversation_revision: None,
        text: "preserved draft".into(),
        attachments: vec![],
        draft: false,
    };
    assert!(matches!(
        mutate(&mut db, action("stale-launch"), false),
        Err(Error::DeliveryCode("busy"))
    ));
    assert!(queue(&db, "unit")?.messages.is_empty());
    db.execute("UPDATE units SET phase='stop_intent'", [])?;
    db.execute(
        "INSERT INTO unit_jobs VALUES('start','unit','close','launch','{}','accepted')",
        [],
    )?;
    assert!(matches!(
        mutate(&mut db, action("launch"), false),
        Err(Error::DeliveryCode("busy"))
    ));
    assert!(queue(&db, "unit")?.messages.is_empty());
    db.execute("UPDATE unit_jobs SET command='stop'", [])?;
    assert!(matches!(
        mutate(&mut db, action("launch"), false)?,
        Reply::Accepted { .. }
    ));
    assert_eq!(queue(&db, "unit")?.messages.len(), 1);
    Ok(())
}
#[test]
fn same_text_hook_cannot_supply_its_own_attempt_proof() -> Result<()> {
    let mut db = database()?;
    let id = enqueue(&mut db, "repeated exact text")?;
    let first = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
    submit(&mut db, &first)?;
    assert!(confirmed(&mut db, evidence(&first))?);
    let id = enqueue(&mut db, "repeated exact text")?;
    let next = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
    submit(&mut db, &next)?;
    let mut delayed_hook = evidence(&next);
    delayed_hook.source = None;
    delayed_hook.native_id.clear();
    delayed_hook.token = Some(next.id.clone());
    assert!(!confirmed(&mut db, delayed_hook)?);
    assert_eq!(queue(&db, "unit")?.messages[1].status, "delivering");
    assert!(confirmed(&mut db, evidence(&next))?);
    Ok(())
}
#[test]
fn native_inputs_and_control_keys_supersede_generic_submit_tokens() -> Result<()> {
    let mut db = database()?;
    let id = enqueue(&mut db, "prior input")?;
    let attempt = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
    apply(
        &mut db,
        Request::Supersede {
            fence: attempt.fence.clone(),
        },
        1000,
    )?;
    let mut generic = evidence(&attempt);
    generic.source = None;
    generic.token = Some(attempt.id.clone());
    assert!(!confirmed(&mut db, generic)?);
    assert!(!confirmed(&mut db, evidence(&attempt))?);
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
    let mut db = database()?;
    let id = enqueue(&mut db, "another input")?;
    let prior = begin(&mut db, Some(id), "terminal")?.ok_or(Error::NotFound)?;
    submit(&mut db, &prior)?;
    let Reply::Accepted { operation, .. } = mutate(
        &mut db,
        Action::Control {
            conversation_revision: None,
            unit: "unit".into(),
            launch: "launch".into(),
            session: Some("session".into()),
            kind: "dialog".into(),
            choice: Some(1),
            fingerprint: Some("fingerprint".into()),
        },
        false,
    )?
    else {
        return Err(Error::NotFound);
    };
    apply(&mut db, Request::Arm(operation.clone()), 1000)?;
    let step = super::super::controls::Step {
        move_trust: None,
        id: String::new(),
        operation,
        fence: prior.fence.clone(),
        kind: "dialog".into(),
        fingerprint: "fingerprint".into(),
        choice: Some(1),
        position: Some(1),
        key: "Enter".into(),
        process: prior.process.clone(),
        pane: "%1".into(),
        confirmed: false,
        created_at: 1000,
        source: None,
        turn_token: None,
        startup_trust: false,
        conversation_revision: None,
        bound_session: None,
    };
    apply(
        &mut db,
        Request::Control(super::super::controls::Request::Intent(Box::new(step))),
        1000,
    )?;
    let mut generic = evidence(&prior);
    generic.source = None;
    generic.token = Some(prior.id.clone());
    assert!(!confirmed(&mut db, generic)?);
    assert!(confirmed(&mut db, evidence(&prior))?);
    Ok(())
}
#[test]
fn incomplete_and_stale_observation_revisions_cannot_create_input_intent() -> Result<()> {
    let mut db = database()?;
    let id = enqueue(&mut db, "wait")?;
    db.execute(
        "UPDATE runtime_observations SET data='{\"complete\":false}'",
        [],
    )?;
    assert!(begin(&mut db, Some(id.clone()), "terminal")?.is_none());
    db.execute(
        "UPDATE runtime_observations SET data='{\"complete\":true}',revision=1",
        [],
    )?;
    assert!(begin(&mut db, Some(id), "terminal")?.is_none());
    assert_eq!(queue(&db, "unit")?.messages[0].status, "pending");
    Ok(())
}
#[test]
fn answer_batch_excludes_unknown_and_keeps_answered_order_with_equal_timestamps() -> Result<()> {
    let mut db = database()?;
    insert_decision(&db, "d-z-first")?;
    insert_decision(&db, "d-a-second")?;
    answer(&mut db, "d-z-first")?;
    answer(&mut db, "d-a-second")?;
    let attempt = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
    assert_eq!(attempt.decisions, vec!["d-z-first", "d-a-second"]);
    insert_decision(&db, "d-open")?;
    let Reply::Accepted { result, .. } = mutate(
        &mut db,
        Action::AnswerBatch {
            ids: vec![],
            asker: None,
        },
        false,
    )?
    else {
        return Err(Error::NotFound);
    };
    assert_eq!(result["answered"].as_array().map(Vec::len), Some(1));
    assert_eq!(result["answered"], json!(["d-open"]));
    assert_eq!(result["skipped"], json!([]));
    assert_eq!(decision(&db, "d-z-first")?.status, "delivery_unknown");
    Ok(())
}
#[test]
fn answer_text_trims_only_trailing_whitespace_and_batch_arms_relay() -> Result<()> {
    let mut db = database()?;
    insert_decision(&db, "d-exact")?;
    let Reply::Accepted { operation, .. } = mutate(
        &mut db,
        Action::Answer {
            id: "d-exact".into(),
            text: Some("line\ninner line\n\n \t".into()),
            accept: false,
            choose: None,
        },
        false,
    )?
    else {
        return Err(Error::NotFound);
    };
    apply(&mut db, Request::Arm(operation), 1000)?;
    let attempt = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
    assert!(attempt.text.ends_with("line\ninner line"));
    insert_decision(&db, "d-batch")?;
    let Reply::Accepted {
        operation, result, ..
    } = mutate(
        &mut db,
        Action::AnswerBatch {
            ids: vec!["d-batch".into(), "d-missing".into(), "d-exact".into()],
            asker: None,
        },
        false,
    )?
    else {
        return Err(Error::NotFound);
    };
    assert_eq!(result["answered"], json!(["d-batch"]));
    assert_eq!(result["skipped"].as_array().map(Vec::len), Some(2));
    assert!(begin(&mut db, None, "SessionStart")?.is_none());
    apply(&mut db, Request::Arm(operation), 1000)?;
    assert_eq!(
        begin(&mut db, None, "SessionStart")?
            .ok_or(Error::NotFound)?
            .decisions,
        vec!["d-batch"]
    );
    Ok(())
}
#[test]
fn verified_hook_channels_can_relay_before_transcript_projection_completes() -> Result<()> {
    let mut db = database()?;
    insert_decision(&db, "d-hook")?;
    answer(&mut db, "d-hook")?;
    db.execute(
        "UPDATE runtime_observations SET data='{\"complete\":false}'",
        [],
    )?;
    assert!(begin(&mut db, None, "terminal")?.is_none());
    assert!(begin(&mut db, None, "SessionStart")?.is_some());
    assert!(begin(&mut db, None, "Stop")?.is_none());
    Ok(())
}
#[test]
fn draft_paste_is_confirmed_without_inventing_a_native_user_receipt() -> Result<()> {
    let mut db = database()?;
    own_input(&db)?;
    let Reply::Accepted {
        operation, result, ..
    } = mutate(
        &mut db,
        Action::Send {
            unit: "unit".into(),
            launch: None,
            conversation_revision: None,
            text: "draft".into(),
            attachments: vec![],
            draft: true,
        },
        false,
    )?
    else {
        return Err(Error::NotFound);
    };
    apply(&mut db, Request::Arm(operation), 1000)?;
    let attempt = begin(
        &mut db,
        result["message_id"].as_str().map(String::from),
        "draft",
    )?
    .ok_or(Error::NotFound)?;
    assert!(matches!(
        apply(
            &mut db,
            Request::ConfirmDraft {
                attempt: attempt.id.clone(),
                fence: attempt.fence.clone(),
                text: "draft".into()
            },
            1001
        )?,
        Reply::Updated(true)
    ));
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivered");
    assert!(attempts(&db, "unit")?.is_empty());
    let receipts: u64 = db.query_row("SELECT count(*) FROM delivery_receipts", [], |row| {
        unsigned(row, 0)
    })?;
    assert_eq!(receipts, 0);
    assert!(!confirmed(&mut db, evidence(&attempt))?);
    assert!(attempts(&db, "unit")?.is_empty());
    assert!(queue(&db, "unit")?.messages[0].native_event_id.is_none());
    Ok(())
}

fn own_input(db: &Connection) -> Result<()> {
    db.execute(
        "UPDATE units SET spec='{\"runtime\":\"fixture\",\"socket\":\"fixture\"}'",
        [],
    )?;
    db.execute("INSERT INTO launch_roots VALUES('launch','unit',42,'ticks:7','fixture',1000,1000,'[null,false,false]',1000)", [])?;
    db.execute("UPDATE unit_launches SET root_launch='launch'", [])?;
    Ok(())
}

#[test]
fn draft_placement_follows_only_the_same_conversation_binding() -> Result<()> {
    for invalidation in ["none", "generation", "token", "policy", "root"] {
        let mut db = database()?;
        own_input(&db)?;
        db.execute("INSERT INTO unit_fresh_launches VALUES('launch')", [])?;
        db.execute("INSERT INTO unit_jobs VALUES('start','unit','start','launch','{\"launch\":{\"mode\":\"tui\"}}','finished')", [])?;
        db.execute("UPDATE units SET session_id=NULL", [])?;
        db.execute("UPDATE runtime_observations SET session=NULL,data='{\"first_input_ready\":true,\"complete\":false}'", [])?;
        let id = enqueue(&mut db, "draft spanning native binding")?;
        let mut intent = intent_request(Some(id), "draft");
        intent.fence.session = None;
        intent.source = None;
        let Reply::Attempt(Some(attempt)) = super::intent(&mut db, intent, 1000)? else {
            return Err(Error::NotFound);
        };
        paste(&mut db, &attempt)?;
        bind_first_input(
            &db,
            &attempt.process,
            "fixture",
            "%1",
            "session",
            &crate::units::SessionEvidence::StartingTranscript {
                path: "/fixture/transcript".into(),
                device: 1,
                inode: 2,
            },
        )?;
        db.execute(
            "UPDATE units SET session_id='session',revision=revision+1",
            [],
        )?;
        let bound = attempts(&db, "unit")?.remove(0);
        assert_eq!(bound.fence.session.as_deref(), Some("session"));
        assert!(bound.source.is_some());
        match invalidation {
            "generation" => {
                db.execute(
                    "INSERT INTO unit_conversation_generations VALUES('unit',1)",
                    [],
                )?;
            }
            "token" => {
                db.execute("UPDATE delivery_input_tokens SET token='replacement'", [])?;
            }
            "policy" => {
                db.execute("UPDATE meta SET policy_revision=1", [])?;
            }
            "root" => {
                db.execute("UPDATE launch_roots SET pid=43", [])?;
            }
            _ => {}
        }
        let confirmed = apply(
            &mut db,
            Request::ConfirmDraft {
                attempt: bound.id,
                fence: bound.fence,
                text: bound.text,
            },
            1001,
        )?;
        assert!(matches!(confirmed, Reply::Updated(value) if value == (invalidation == "none")));
        assert_eq!(
            attempts(&db, "unit")?.len(),
            usize::from(invalidation != "none")
        );
        assert!(queue(&db, "unit")?.messages[0].native_event_id.is_none());
    }
    Ok(())
}

#[test]
fn control_receipts_are_session_scoped_and_superseded_keys_cannot_confirm() -> Result<()> {
    let mut db = database()?;
    db.execute_batch("UPDATE runtime_observations SET data='{\"submitted_at\":999}'")?;
    let Reply::Accepted { operation, .. } = mutate(
        &mut db,
        Action::Control {
            conversation_revision: None,
            unit: "unit".into(),
            launch: "launch".into(),
            session: Some("session".into()),
            kind: "dialog".into(),
            choice: Some(1),
            fingerprint: Some("menu".into()),
        },
        false,
    )?
    else {
        return Err(Error::NotFound);
    };
    apply(&mut db, Request::Arm(operation.clone()), 1000)?;
    let proof = intent_request(None, "terminal");
    let step = super::super::controls::Step {
        move_trust: None,
        id: String::new(),
        operation,
        fence: proof.fence.clone(),
        kind: "dialog".into(),
        fingerprint: "menu".into(),
        choice: Some(1),
        key: "Enter".into(),
        position: Some(1),
        process: proof.process,
        pane: proof.pane,
        confirmed: false,
        created_at: 1000,
        source: None,
        turn_token: None,
        startup_trust: false,
        conversation_revision: None,
        bound_session: None,
    };
    let intent = super::super::controls::Request::Intent(Box::new(step));
    let Reply::Result(saved) = apply(&mut db, Request::Control(intent), 1000)? else {
        return Err(Error::NotFound);
    };
    let saved: super::super::controls::Step = serde_json::from_value(saved)?;
    let find = |session: &str, choice| {
        Request::Control(super::super::controls::Request::Find {
            unit: "unit".into(),
            launch: "launch".into(),
            session: Some(session.into()),
            kind: "dialog".into(),
            fingerprint: "menu".into(),
            choice,
        })
    };
    assert!(
        matches!(apply(&mut db, find("other-session", Some(1)), 1001)?, Reply::Result(value) if value.is_null())
    );
    assert!(
        matches!(apply(&mut db, find("session", Some(2)), 1001)?, Reply::Result(value) if value["id"]==saved.id)
    );
    apply(
        &mut db,
        Request::Supersede {
            fence: saved.fence.clone(),
        },
        1001,
    )?;
    assert!(matches!(
        apply(
            &mut db,
            Request::Control(super::super::controls::Request::Confirm {
                id: saved.id,
                fence: saved.fence
            }),
            1001
        )?,
        Reply::Updated(false)
    ));
    Ok(())
}

#[test]
fn startup_trust_acknowledges_before_queued_delivery() -> Result<()> {
    for (session, has_source) in [
        (None, false),
        (Some("session"), false),
        (Some("session"), true),
    ] {
        let mut db = database()?;
        db.execute("UPDATE units SET session_id=?1", [session])?;
        db.execute("UPDATE runtime_observations SET session=?1,data=?2", params![session,
            json!({"complete":has_source,"observation":{"blocked":{"kind":"trust"},"transcript":has_source.then_some("/fixture/native.jsonl")}}).to_string()])?;
        let id = enqueue(&mut db, "after-trust")?;
        let Reply::Accepted { operation, .. } = mutate(
            &mut db,
            Action::Control {
                conversation_revision: None,
                unit: "unit".into(),
                launch: "launch".into(),
                session: session.map(String::from),
                kind: "dialog".into(),
                choice: Some(1),
                fingerprint: Some("trust".into()),
            },
            false,
        )?
        else {
            return Err(Error::NotFound);
        };
        apply(&mut db, Request::Arm(operation.clone()), 1000)?;
        let proof = intent_request(None, "terminal");
        let mut fence = proof.fence;
        fence.session = session.map(String::from);
        let step = super::super::controls::Step {
            move_trust: None,
            id: String::new(),
            operation,
            fence: fence.clone(),
            kind: "dialog".into(),
            fingerprint: "trust".into(),
            choice: Some(1),
            key: "Enter".into(),
            position: Some(1),
            process: proof.process,
            pane: proof.pane,
            confirmed: false,
            created_at: 1000,
            source: if has_source { proof.source } else { None },
            turn_token: None,
            startup_trust: true,
            conversation_revision: None,
            bound_session: None,
        };
        let Reply::Result(saved) = apply(
            &mut db,
            Request::Control(super::super::controls::Request::Intent(Box::new(step))),
            1000,
        )?
        else {
            return Err(Error::NotFound);
        };
        let saved: super::super::controls::Step = serde_json::from_value(saved)?;
        let find = |session| {
            Request::Control(super::super::controls::Request::Find {
                unit: "unit".into(),
                launch: "launch".into(),
                session,
                kind: "dialog".into(),
                fingerprint: "trust".into(),
                choice: Some(1),
            })
        };
        assert!(
            matches!(apply(&mut db, find(Some("other-session".into())),1000)?, Reply::Result(value) if value.is_null())
        );
        assert!(
            matches!(apply(&mut db, find(session.map(String::from)),1000)?, Reply::Result(value) if value["id"]==saved.id)
        );
        db.execute(
            "UPDATE runtime_observations SET data='{\"complete\":true}'",
            [],
        )?;
        if session.is_some() {
            assert!(begin(&mut db, Some(id.clone()), "terminal")?.is_none());
            apply(
                &mut db,
                Request::Supersede {
                    fence: fence.clone(),
                },
                1001,
            )?;
            let token: String = db.query_row(
                "SELECT token FROM delivery_input_tokens WHERE unit='unit'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(token, saved.id);
            let turn: String = db.query_row(
                "SELECT token FROM delivery_turn_tokens WHERE unit='unit'",
                [],
                |row| row.get(0),
            )?;
            assert!(turn.starts_with("native-"));
        }
        assert!(matches!(
            apply(
                &mut db,
                Request::Control(super::super::controls::Request::Confirm {
                    id: saved.id,
                    fence,
                }),
                1001
            )?,
            Reply::Updated(true)
        ));
        if session.is_some() {
            let attempt = begin(&mut db, Some(id.clone()), "terminal")?.ok_or(Error::NotFound)?;
            submit(&mut db, &attempt)?;
            assert!(confirmed(&mut db, evidence(&attempt))?);
            assert!(begin(&mut db, Some(id), "terminal")?.is_none());
        }
    }
    Ok(())
}

#[test]
fn public_decisions_use_protocol_names_and_retain_uncertainty_after_resolution() -> Result<()> {
    let mut db = database()?;
    insert_decision(&db, "d-public")?;
    answer(&mut db, "d-public")?;
    let attempt = begin(&mut db, None, "Stop")?.ok_or(Error::NotFound)?;
    let saved = decision(&db, "d-public")?;
    let value = decision_public(&saved, 1001, Some(&attempt));
    assert_eq!(value["created"], 1000);
    assert_eq!(value["answered"], 1000);
    assert_eq!(value["answered_by"]["kind"], "operator");
    assert_eq!(value["delivered_via"], "hook_stop");
    assert_eq!(value["delivered_at"], 1000);
    assert_eq!(value["delivery_pending"], true);
    assert!(value.get("input").is_none());
    assert!(decision_public(&saved, 1010, Some(&attempt))["delivery_hint"].is_string());
    mutate(&mut db, Action::Resolve { id: saved.id }, false)?;
    let value = decision_public(&decision(&db, "d-public")?, 1010, Some(&attempt));
    assert_eq!(value["resolved_at"], 1000);
    assert_eq!(value["delivered"], false);
    assert_eq!(value["delivery_pending"], false);
    Ok(())
}

#[test]
fn typed_proposals_cannot_be_accepted_by_generic_answers() -> Result<()> {
    let mut db = database()?;
    insert_decision(&db, "proposal")?;
    db.execute("INSERT INTO decision_actions VALUES('proposal',?1)",[json!({"kind":"host.add","host_id":"box-b","ssh":"box-b","check":{"verdict":"ok","checks":[]}}).to_string()])?;
    assert!(matches!(
        answer(&mut db, "proposal"),
        Err(Error::DeliveryCode("operator_only"))
    ));
    let batch = mutate(
        &mut db,
        Action::AnswerBatch {
            ids: vec!["proposal".into()],
            asker: None,
        },
        false,
    )?;
    assert!(
        matches!(batch,Reply::Accepted{ref result,..} if result["answered"].as_array().is_some_and(Vec::is_empty))
    );
    assert_eq!(decision(&db, "proposal")?.status, "open");
    mutate(
        &mut db,
        Action::Answer {
            id: "proposal".into(),
            text: Some("Not now".into()),
            accept: false,
            choose: None,
        },
        false,
    )?;
    assert_eq!(
        decision(&db, "proposal")?.answer.as_deref(),
        Some("Not now")
    );
    Ok(())
}
include!("move_tests.rs");

#[path = "queue_tests.rs"]
mod queue_tests;
