use super::*;
use crate::{
    delivery::{self, controls, store as delivery_store},
    observations::Fence,
};
use serde_json::json;

fn intent() -> Result<(Connection, Unit, controls::Step)> {
    intent_key("Enter")
}

fn intent_key(key: &str) -> Result<(Connection, Unit, controls::Step)> {
    intent_for("trust", key)
}

fn intent_for(dialog: &str, key: &str) -> Result<(Connection, Unit, controls::Step)> {
    let mut db = database()?;
    let mut unit = live(&mut db, "idle-trust")?;
    db.execute(
        "DELETE FROM unit_session_bindings WHERE launch=?1",
        [&unit.launch_id],
    )?;
    db.execute("UPDATE units SET session_id=NULL WHERE id=?1", [&unit.id])?;
    unit.session_id = None;
    db.execute(
        "INSERT INTO runtime_observations VALUES(?1,?2,NULL,'fixture',1,0,?3)",
        params![
            unit.id,
            unit.launch_id,
            json!({"complete":false,"observation":{"blocked":{"kind":dialog},"transcript":null}})
                .to_string()
        ],
    )?;
    let mut authorization = begin_request("idle-trust")?.authorization;
    authorization.inspect = InspectionScope::Operator;
    let delivery::Reply::Accepted { operation, .. } = delivery_store::apply(
        &mut db,
        delivery::Request::Mutate(Box::new(delivery::Mutation {
            authorization,
            generation: "generation".into(),
            key: RequestKey::generate(1002)?,
            dry_run: false,
            answered_by: None,
            action: delivery::Action::Control {
                conversation_revision: None,
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                session: None,
                kind: "dialog".into(),
                choice: Some(1),
                fingerprint: Some("trust".into()),
            },
        })),
        1002,
    )?
    else {
        return Err(Error::NotFound);
    };
    delivery_store::apply(&mut db, delivery::Request::Arm(operation.clone()), 1002)?;
    let root = snapshot(&db)?
        .launches
        .remove(0)
        .root
        .ok_or(Error::NotFound)?;
    let step = controls::Step {
        move_trust: None,
        id: String::new(),
        operation,
        fence: Fence {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            session: None,
            revision: 0,
            unit_revision: unit.revision,
        },
        kind: "dialog".into(),
        fingerprint: "trust".into(),
        choice: Some(1),
        key: key.into(),
        position: Some(1),
        process: root,
        pane: "%1".into(),
        confirmed: false,
        created_at: 1002,
        source: None,
        turn_token: None,
        startup_trust: true,
        conversation_revision: None,
        bound_session: None,
    };
    let delivery::Reply::Result(saved) = delivery_store::apply(
        &mut db,
        delivery::Request::Control(controls::Request::Intent(Box::new(step))),
        1002,
    )?
    else {
        return Err(Error::NotFound);
    };
    Ok((db, unit, serde_json::from_value(saved)?))
}

#[test]
fn first_binding_preserves_uncertain_startup_input_without_replay() -> Result<()> {
    for (dialog, key) in [
        ("trust", "Up"),
        ("trust", "Down"),
        ("trust", "Escape"),
        ("question", "Enter"),
    ] {
        let (mut db, unit, step) = intent_for(dialog, key)?;
        apply(&mut db, binding(&unit, &step), 1003)?;
        assert_eq!(
            find(&mut db, &unit, Some("authentic-session"))?["id"],
            step.id,
            "{key}"
        );
        assert!(
            matches!(
                delivery_store::apply(
                    &mut db,
                    delivery::Request::Control(controls::Request::Confirm {
                        id: step.id,
                        fence: step.fence
                    }),
                    1004
                )?,
                delivery::Reply::Updated(true)
            ),
            "{key}"
        );
    }
    Ok(())
}

fn binding(unit: &Unit, step: &controls::Step) -> Request {
    Request::BindSession {
        unit: unit.id.clone(),
        launch: unit.launch_id.clone(),
        revision: unit.revision,
        expected: None,
        session: "authentic-session".into(),
        runtime: unit.spec.runtime.clone(),
        pane: step.pane.clone(),
        root: step.process.clone(),
        evidence: SessionEvidence::StartingTranscript {
            path: "/fixture/native.jsonl".into(),
            device: 1,
            inode: 2,
        },
    }
}

fn find(db: &mut Connection, unit: &Unit, session: Option<&str>) -> Result<Value> {
    let delivery::Reply::Result(value) = delivery_store::apply(
        db,
        delivery::Request::Control(controls::Request::Find {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            session: session.map(String::from),
            kind: "dialog".into(),
            fingerprint: "trust".into(),
            choice: Some(1),
        }),
        1004,
    )?
    else {
        return Err(Error::NotFound);
    };
    Ok(value)
}

#[test]
fn authentic_first_binding_preserves_pending_trust_receipt() -> Result<()> {
    let (mut db, unit, step) = intent()?;
    apply(&mut db, binding(&unit, &step), 1003)?;
    let bound = snapshot(&db)?.units.remove(0);
    assert_eq!(bound.session_id.as_deref(), Some("authentic-session"));
    assert_eq!(bound.conversation_revision, unit.conversation_revision);
    let found = find(&mut db, &bound, Some("authentic-session"))?;
    assert_eq!(
        found["id"], step.id,
        "authentic first binding lost the original pending control"
    );
    assert!(matches!(
        delivery_store::apply(
            &mut db,
            delivery::Request::Control(controls::Request::Confirm {
                id: step.id.clone(),
                fence: step.fence.clone()
            }),
            1004
        )?,
        delivery::Reply::Updated(true)
    ));
    assert!(matches!(
        delivery_store::apply(
            &mut db,
            delivery::Request::Control(controls::Request::Confirm {
                id: step.id,
                fence: step.fence
            }),
            1005
        )?,
        delivery::Reply::Updated(false)
    ));
    assert_eq!(
        find(&mut db, &bound, Some("authentic-session"))?["confirmed"],
        true
    );
    Ok(())
}

#[test]
fn trust_binding_refuses_stale_launch_identity_and_ownership() -> Result<()> {
    for stale in ["root", "pane", "launch", "runtime", "unit_revision"] {
        let (mut db, unit, step) = intent()?;
        let mut request = binding(&unit, &step);
        if let Request::BindSession {
            root,
            pane,
            launch,
            runtime,
            revision,
            ..
        } = &mut request
        {
            match stale {
                "root" => root.native_start = "ticks:200".into(),
                "pane" => *pane = "%2".into(),
                "launch" => *launch = "stale-launch".into(),
                "runtime" => *runtime = "stale-runtime".into(),
                _ => *revision += 1,
            }
        }
        assert!(
            matches!(apply(&mut db, request, 1003), Err(Error::RevisionChanged)),
            "{stale}"
        );
        assert_eq!(find(&mut db, &unit, None)?["bound_session"], Value::Null);
        assert_eq!(snapshot(&db)?.units[0].session_id, None);
    }
    for stale in ["token", "policy", "conversation", "legacy", "non_startup"] {
        let (mut db, unit, step) = intent()?;
        match stale {
            "token" => {
                db.execute("UPDATE delivery_input_tokens SET token='another-key'", [])?;
            }
            "policy" => {
                db.execute("UPDATE meta SET policy_revision=1", [])?;
            }
            "conversation" => {
                db.execute("UPDATE delivery_controls SET payload=json_set(payload,'$.conversation_revision',1)", [])?;
            }
            "legacy" => {
                db.execute("UPDATE delivery_controls SET payload=json_remove(payload,'$.conversation_revision','$.bound_session')", [])?;
            }
            _ => {
                db.execute(
                    "UPDATE delivery_controls SET payload=json_set(payload,'$.startup_trust',json('false'))",
                    [],
                )?;
            }
        }
        apply(&mut db, binding(&unit, &step), 1003)?;
        assert!(
            find(&mut db, &unit, Some("authentic-session"))?.is_null(),
            "{stale}"
        );
        assert!(
            matches!(
                delivery_store::apply(
                    &mut db,
                    delivery::Request::Control(controls::Request::Confirm {
                        id: step.id,
                        fence: step.fence
                    }),
                    1004
                )?,
                delivery::Reply::Updated(false)
            ),
            "{stale}"
        );
    }
    Ok(())
}

#[test]
fn bound_trust_confirmation_requires_the_same_conversation_and_root() -> Result<()> {
    for stale in [
        "root", "pane", "launch", "policy", "token", "clear", "supplied",
    ] {
        let (mut db, unit, mut step) = intent()?;
        apply(&mut db, binding(&unit, &step), 1003)?;
        assert_eq!(
            find(&mut db, &unit, Some("authentic-session"))?["id"],
            step.id
        );
        match stale {
            "root" => {
                db.execute("UPDATE launch_roots SET native_start='ticks:stale'", [])?;
            }
            "pane" => {
                db.execute("UPDATE units SET pane='%2'", [])?;
            }
            "launch" => {
                db.execute("UPDATE units SET launch_id='stale-launch'", [])?;
            }
            "policy" => {
                db.execute("UPDATE meta SET policy_revision=1", [])?;
            }
            "token" => {
                db.execute("UPDATE delivery_input_tokens SET token='another-key'", [])?;
            }
            "clear" => {
                let current = snapshot(&db)?.units.remove(0);
                let mut request = binding(&current, &step);
                if let Request::BindSession {
                    expected,
                    session,
                    evidence,
                    ..
                } = &mut request
                {
                    *expected = current.session_id;
                    *session = "replacement-session".into();
                    *evidence = SessionEvidence::ClearingHook;
                }
                apply(&mut db, request, 1004)?;
            }
            _ => {
                step.fence.session = Some("unrelated-session".into());
            }
        }
        assert!(
            matches!(
                delivery_store::apply(
                    &mut db,
                    delivery::Request::Control(controls::Request::Confirm {
                        id: step.id,
                        fence: step.fence
                    }),
                    1005
                )?,
                delivery::Reply::Updated(false)
            ),
            "{stale}"
        );
    }
    let (mut db, unit, mut step) = intent()?;
    apply(&mut db, binding(&unit, &step), 1003)?;
    step.fence.session = Some("authentic-session".into());
    assert!(matches!(
        delivery_store::apply(
            &mut db,
            delivery::Request::Control(controls::Request::Confirm {
                id: step.id,
                fence: step.fence
            }),
            1004
        )?,
        delivery::Reply::Updated(true)
    ));
    Ok(())
}
