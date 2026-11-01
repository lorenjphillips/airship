use super::*;
use crate::delivery::{self, controls};

fn fixture() -> Result<(Connection, controls::Step)> {
    let mut db = database()?;
    setup(&mut db)?;
    snapshot(&mut db)?;
    prepare(&mut db)?;
    start(&mut db)?;
    let mut destination = record(&db, Role::Destination)?;
    destination.report = json!({"workspace_created":true,"trust_dialog":true,"created":[{"kind":"workspace","path":"/fixture/landing","created":true}]});
    let tx = db.transaction()?;
    store::persist(&tx, &destination, None, 1000)?;
    tx.commit()?;
    db.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES('generation-test','op-sample','start',1000,'external:fixture','hash',x'7b7d','start','succeeded','confirmed',1,1000,1000,0)",[])?;
    db.execute("UPDATE units SET launch_id='launch-destination',pane='%1',spec='{\"cwd\":\"/fixture/landing\"}',phase='live'",[])?;
    db.execute("INSERT INTO launch_roots VALUES('launch-destination','u-sample',42,'ticks:7','fixture',1000,1000,'[null,false,false]',1000)",[])?;
    db.execute("INSERT INTO unit_launches(id,operation_id,unit_id,phase,root_launch,created_at) VALUES('launch-destination','op-sample','u-sample','released','launch-destination',1000)",[])?;
    db.execute("INSERT INTO runtime_observations VALUES('u-sample','launch-destination','session-test','fixture',1,0,'{\"observation\":{\"blocked\":{\"kind\":\"trust\"}}}')",[])?;
    let verify = step(
        &db,
        Role::Destination,
        Phase::Verify,
        State::Verified,
        Evidence::None,
    )?;
    intent(&mut db, &verify)?;
    let revision = db.query_row(
        "SELECT revision FROM units WHERE id='u-sample'",
        [],
        |row| storage::unsigned(row, 0),
    )?;
    Ok((
        db,
        controls::Step {
            id: String::new(),
            operation: "op-sample".into(),
            fence: crate::observations::Fence {
                unit: "u-sample".into(),
                launch: "launch-destination".into(),
                session: Some("session-test".into()),
                unit_revision: revision,
                revision: 0,
            },
            move_trust: Some(Box::new(controls::MoveTrust {
                key: verify.key,
                driver: verify.driver,
                revision: verify.expected_revision,
                directory: "/fixture/landing".into(),
                policy_revision: None,
            })),
            kind: "dialog".into(),
            fingerprint: "trust-frame".into(),
            choice: Some(1),
            key: "Enter".into(),
            position: Some(1),
            process: storage::LaunchRoot {
                launch_id: "launch-destination".into(),
                unit_id: "u-sample".into(),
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
            confirmed: false,
            created_at: 1000,
            source: None,
            turn_token: None,
            startup_trust: true,
            conversation_revision: None,
            bound_session: None,
        },
    ))
}

fn control(db: &mut Connection, request: controls::Request) -> Result<delivery::Reply> {
    delivery::store::apply(db, delivery::Request::Control(request), 1000)
}

#[test]
fn move_trust_rejects_non_owned_input_and_fences_every_authority_fact() -> TestResult {
    for change in [
        "none",
        "ordinary",
        "epoch",
        "driver",
        "step_revision",
        "phase",
        "operation",
        "directory",
        "unit",
        "launch",
        "session",
        "pane",
        "start",
        "boot",
        "uid",
        "key",
        "choice",
        "lease",
        "created",
    ] {
        let (mut db, mut key) = fixture()?;
        match change {
            "ordinary" => key.move_trust = None,
            "epoch" => key.move_trust.as_mut().ok_or("scope")?.driver.epoch += 1,
            "driver" => key
                .move_trust
                .as_mut()
                .ok_or("scope")?
                .driver
                .operation
                .push('x'),
            "step_revision" => key.move_trust.as_mut().ok_or("scope")?.revision += 1,
            "phase" => key.move_trust.as_mut().ok_or("scope")?.key.phase = Phase::Go,
            "operation" => key.operation.push('x'),
            "directory" => {
                key.move_trust.as_mut().ok_or("scope")?.directory = "/fixture/other".into()
            }
            "unit" => key.fence.unit.push('x'),
            "launch" => key.fence.launch.push('x'),
            "session" => key.fence.session = Some("other".into()),
            "pane" => key.pane = "%2".into(),
            "start" => key.process.native_start = "ticks:8".into(),
            "boot" => key.process.boot_id.push('x'),
            "uid" => key.process.uid += 1,
            "key" => key.key = "Down".into(),
            "choice" => key.choice = Some(2),
            "lease" => {
                db.execute("DELETE FROM move_unit_leases", [])?;
            }
            "created" => {
                db.execute("UPDATE move_records SET payload=json_set(payload,'$.report.workspace_created',0) WHERE role='destination'",[])?;
            }
            _ => {}
        }
        let result = control(&mut db, controls::Request::Intent(Box::new(key)));
        assert_eq!(result.is_ok(), change == "none", "{change}");
    }
    Ok(())
}

#[test]
fn move_trust_intent_is_single_and_retains_current_authority_until_confirmation() -> TestResult {
    for change in [
        "none", "revision", "policy", "pane", "root", "token", "driver",
    ] {
        let (mut db, key) = fixture()?;
        let delivery::Reply::Result(saved) =
            control(&mut db, controls::Request::Intent(Box::new(key.clone())))?
        else {
            return Err("missing key".into());
        };
        let saved: controls::Step = serde_json::from_value(saved)?;
        assert!(control(&mut db, controls::Request::Intent(Box::new(key))).is_err());
        let id = saved
            .move_trust
            .as_ref()
            .ok_or("scope")?
            .key
            .move_id
            .clone();
        let delivery::Reply::Result(found) = control(&mut db, controls::Request::MoveFind(id))?
        else {
            return Err("lookup".into());
        };
        assert_eq!(found["id"], saved.id);
        match change {
            "revision" => {
                db.execute("UPDATE units SET revision=revision+1", [])?;
            }
            "policy" => {
                db.execute("UPDATE meta SET policy_revision=policy_revision+1", [])?;
            }
            "pane" => {
                db.execute("UPDATE units SET pane='%2'", [])?;
            }
            "root" => {
                db.execute("UPDATE launch_roots SET native_start='ticks:8'", [])?;
            }
            "token" => {
                db.execute("UPDATE delivery_input_tokens SET token='other'", [])?;
            }
            "driver" => {
                db.execute("UPDATE move_records SET payload=json_set(payload,'$.driver.epoch',2) WHERE role='destination'",[])?;
            }
            _ => {}
        }
        assert!(
            matches!(control(&mut db, controls::Request::Current(saved.id.clone()))?, delivery::Reply::Updated(value) if value == (change == "none"))
        );
        assert!(
            matches!(control(&mut db, controls::Request::Confirm {id:saved.id.clone(),fence:saved.fence})?,delivery::Reply::Updated(value) if value == matches!(change, "none" | "revision"))
        );
        let destination = record(&db, Role::Destination)?;
        assert_eq!(destination.report["created"][1]["receipt"], saved.id);
        assert_eq!(
            destination.report["created"][1]["outcome"],
            if matches!(change, "none" | "revision") {
                "confirmed"
            } else {
                "unknown"
            }
        );
        let count: i64 = db.query_row("SELECT count(*) FROM delivery_controls", [], |row| {
            row.get(0)
        })?;
        assert_eq!(count, 1);
    }
    Ok(())
}
