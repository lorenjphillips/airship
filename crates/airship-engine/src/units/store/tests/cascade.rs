use super::*;

fn launch(db: &mut Connection, name: &str, role: &str, parent: Option<&str>) -> Result<Unit> {
    let mut request = begin_request(name)?;
    (request.slots, request.heavy_slots) = (10, 10);
    let spec = request.spec.as_mut().ok_or(Error::Closed)?;
    spec.role = role.into();
    spec.parent = parent.map(str::to_owned);
    let Reply::Accepted { unit, .. } = apply(db, Request::Begin(Box::new(request)), 1000)? else {
        return Err(Error::Closed);
    };
    db.execute("UPDATE units SET phase='live' WHERE id=?1", [&unit.id])?;
    db.execute("UPDATE unit_jobs SET phase='finished'", [])?;
    Ok(*unit)
}

fn stop(with_lanes: bool) -> Result<Request> {
    let mut request = begin_request("planner")?;
    request.command = "stop".into();
    request.spec = None;
    request.payload = serde_json::json!({"arguments":{"with_lanes":with_lanes}});
    Ok(Request::Begin(Box::new(request)))
}

#[test]
fn stopping_an_orchestrator_marks_its_three_lanes_and_admits_no_more() -> Result<()> {
    let mut db = database()?;
    let owner = launch(&mut db, "planner", "orchestrator", None)?;
    let one = launch(&mut db, "one", "lane", Some(&owner.id))?;
    launch(&mut db, "two", "lane", Some(&owner.id))?;
    launch(&mut db, "nested", "lane", Some(&one.id))?;
    launch(&mut db, "unrelated", "lane", None)?;
    assert!(matches!(
        apply(&mut db, stop(false)?, 1001),
        Err(Error::InvalidRequest("lanes_running"))
    ));
    let untouched = snapshot(&db)?.units;
    assert!(untouched.iter().all(|unit| unit.phase == "live"));
    let Reply::Accepted { unit: stopping, .. } = apply(&mut db, stop(true)?, 1002)? else {
        return Err(Error::Closed);
    };
    assert!(matches!(
        launch(&mut db, "late", "lane", Some(&owner.id)),
        Err(Error::InvalidRequest("owner_stopping"))
    ));
    let cascade = Request::Cascade {
        operation: stopping.operation_id.clone(),
        reap: Vec::new(),
    };
    let Reply::Cascade { pending, lanes } = apply(&mut db, cascade, 1003)? else {
        return Err(Error::Closed);
    };
    assert_eq!(pending.len(), 3);
    assert_eq!(lanes, ["nested", "one", "two"]);
    for unit in snapshot(&db)?.units {
        let live = unit.name == "unrelated";
        assert_eq!(unit.phase, if live { "live" } else { "stop_intent" });
    }
    Ok(())
}
