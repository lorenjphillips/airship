use super::*;
use crate::{
    observations::{Fence, Projection, public_unit},
    units::steps,
};
use serde_json::{Value, json};

#[test]
fn a_runner_reports_its_step_whatever_its_screen_shows() -> Result<()> {
    let mut connection = database()?;
    let mut request = begin_request("runner")?;
    let spec = request.spec.as_mut().ok_or(Error::Closed)?;
    spec.runner = Some(Runner {
        argv: vec!["/fixture/runner".into()],
        directory: "/fixture".into(),
        specification: json!({}),
        login_shell: None,
        failure: None,
    });
    let Reply::Accepted { unit, .. } =
        apply(&mut connection, Request::Begin(Box::new(request)), 1000)?
    else {
        return Err(Error::Closed);
    };
    connection.execute("UPDATE units SET phase='live' WHERE id=?1", [&unit.id])?;
    let mut lane = *unit;
    lane.phase = "live".into();
    let mut projection = Projection {
        fence: Fence {
            unit: lane.id.clone(),
            launch: lane.launch_id.clone(),
            session: lane.session_id.clone(),
            unit_revision: 1,
            revision: 1,
        },
        runtime: "fixture".into(),
        data: json!({"observation":{"activity":"unknown","reason":"screen text","since":1,
            "turn_active":false,"blocked":{"kind":"trust","text":"screen text"}}}),
    };
    let shown = |connection: &Connection, projection: &Projection| -> Result<Value> {
        let progress = steps::progress(connection, &lane)?;
        let row = public_unit(&lane, Some(projection), progress);
        assert!(row["blocked"].is_null());
        assert_ne!(row["reason"], "screen text");
        assert_eq!(row["reason"] == "", row["turn_active"] == true);
        Ok(json!([row["activity"], row["turn_active"], row["since"]]))
    };
    let waiting = json!(["working", false, lane.started]);
    assert_eq!(shown(&connection, &projection)?, waiting);
    let mut step = json!({"unit_id":lane.id,"launch_id":lane.launch_id,"key":"agent",
        "session_id":"native","runtime":"fixture","provider":null,"result":null});
    for (revision, phase, at, expected) in [
        (1, "intent", 1001, json!(["working", true, 1001])),
        (2, "running", 1003, json!(["working", true, 1001])),
        (3, "unfinished", 1004, json!(["working", true, 1001])),
        (4, "finished", 1005, json!(["working", false, 1005])),
        (5, "intent", 1007, json!(["working", true, 1007])),
    ] {
        step["revision"] = json!(revision);
        step["phase"] = json!(phase);
        connection.execute(
            "INSERT INTO runner_steps VALUES(?1,'agent',?2,?3,?4,?5,?6)",
            params![
                lane.id,
                revision,
                lane.launch_id,
                phase != "finished",
                step.to_string(),
                at
            ],
        )?;
        assert_eq!(shown(&connection, &projection)?, expected, "{phase}");
    }
    projection.data["finished"] = json!(1009);
    let progress = steps::progress(&connection, &lane)?;
    let exited = public_unit(&lane, Some(&projection), progress);
    assert_eq!(exited["activity"], "stopped");
    Ok(())
}

#[test]
fn stopping_fences_step_dispatch_but_keeps_revoked_descendant_evidence() -> Result<()> {
    let mut db = database()?;
    let unit = live(&mut db, "runner")?;
    let saved = snapshot(&db)?;
    let mut root = saved.launches[0].root.clone().ok_or(Error::Closed)?;
    let launch = &unit.launch_id;
    let id = new_launch_id()?;
    root.pid = 43;
    let mut step = json!({"revision":1,"unit_id":unit.id,"launch_id":launch,"key":"agent",
        "session_id":"fixture","runtime":"fixture","phase":"running","execution":{
            "id":id,"window":format!("step-{id}"),"directory":"/fixture","root":root,
            "members":[],"dispatching":true,"stopped":false}});
    db.execute(
        "INSERT INTO runner_steps VALUES(?1,'agent',1,?2,1,?3,1001)",
        params![unit.id, launch, step.to_string()],
    )?;
    root.pid = 44;
    step["execution"]["members"] = json!([{"root":root,"parent":43,"group":43,"session":43}]);
    let execution: crate::units::step_exec::Execution =
        serde_json::from_value(step["execution"].take())?;
    let update = |revision, evidence_only, execution| steps::Request::Execution {
        unit: unit.id.clone(),
        launch: launch.clone(),
        key: "agent".into(),
        revision,
        runner: None,
        evidence_only,
        execution: Box::new(execution),
    };
    for phase in ["stop_intent", "restart_intent", "launch_unknown"] {
        db.execute("UPDATE units SET phase=?1", [phase])?;
        assert!(matches!(
            steps::apply(&mut db, update(1, false, execution.clone()), 1002),
            Err(Error::Refused)
        ));
    }
    steps::apply(&mut db, update(1, true, execution.clone()), 1002)?;
    let roots = verification_roots(&db)?;
    let runner = roots
        .iter()
        .find(|r| r.process.pid == 43)
        .ok_or(Error::Closed)?;
    assert!(runner.launch_id.is_empty());
    assert_eq!(runner.known_descendants, [root.managed()?.process]);
    let mut save = |rev, next| steps::apply(&mut db, update(rev, true, next), 1003);
    let mut dropped = execution.clone();
    dropped.members.clear();
    assert!(matches!(save(2, dropped), Err(Error::Refused)));
    let mut proven = execution.clone();
    proven.members[0].proven = true;
    save(2, proven)?;
    assert!(matches!(save(3, execution), Err(Error::Refused)));
    for phase in ["stopped", "closed"] {
        let release = Request::Transition {
            unit: unit.id.clone(),
            operation: unit.operation_id.clone(),
            phase: phase.into(),
            diagnostic: None,
        };
        assert!(matches!(
            apply(&mut db, release, 1003),
            Err(Error::RevisionChanged)
        ));
    }
    Ok(())
}
