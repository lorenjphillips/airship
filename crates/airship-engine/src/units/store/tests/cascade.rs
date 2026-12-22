use super::*;
use crate::units::lineage;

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
    let Reply::Cascade { pending, lanes, .. } = apply(&mut db, cascade, 1003)? else {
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

#[test]
fn stop_accepted_without_the_flag_never_stops_a_lane_that_came_back() -> Result<()> {
    let mut db = database()?;
    let owner = launch(&mut db, "planner", "orchestrator", None)?;
    let lane = launch(&mut db, "one", "lane", Some(&owner.id))?;
    db.execute("UPDATE units SET phase='stopped' WHERE id=?1", [&lane.id])?;
    let Reply::Accepted { unit: stopping, .. } = apply(&mut db, stop(false)?, 1001)? else {
        return Err(Error::Closed);
    };
    for phase in ["live", "launch_unknown"] {
        db.execute(
            "UPDATE units SET phase=?1 WHERE id=?2",
            params![phase, lane.id],
        )?;
        for reap in [Vec::new(), vec![lane.id.clone()]] {
            let asked = reap.is_empty();
            let cascade = Request::Cascade {
                operation: stopping.operation_id.clone(),
                reap,
            };
            let Reply::Cascade { pending, left, .. } = apply(&mut db, cascade, 1002)? else {
                return Err(Error::Closed);
            };
            assert!(pending.is_empty());
            assert_eq!(left, if asked { vec!["one"] } else { Vec::new() });
            let saved = snapshot(&db)?;
            let kept = saved.units.iter().find(|unit| unit.id == lane.id);
            assert_eq!(kept.ok_or(Error::NotFound)?.phase, phase);
            assert!(saved.jobs.iter().all(|job| !job.with_lanes));
        }
    }
    Ok(())
}

#[test]
fn moved_orchestrator_keeps_its_lanes_whatever_host_prefix_they_recorded() -> Result<()> {
    let mut db = database()?;
    let owner = launch(&mut db, "planner", "orchestrator", None)?;
    for (name, parent) in [
        ("bare", owner.id.clone()),
        ("prefixed", format!("old-host:{}", owner.id)),
        ("other", "old-host:u-other".into()),
    ] {
        launch(&mut db, name, "lane", Some(&parent))?;
    }
    let units = snapshot(&db)?.units;
    let mut running: Vec<_> = lineage::running(&units, &owner.id)
        .iter()
        .map(|lane| lane.name.as_str())
        .collect();
    running.sort_unstable();
    assert_eq!(running, ["bare", "prefixed"]);
    assert!(matches!(
        apply(&mut db, stop(false)?, 1001),
        Err(Error::InvalidRequest("lanes_running"))
    ));
    apply(&mut db, stop(true)?, 1002)?;
    let saved = snapshot(&db)?;
    assert!(saved.jobs.iter().any(|job| job.with_lanes));
    db.execute(
        "UPDATE units SET phase='closed',closed=1003 WHERE id=?1",
        [&owner.id],
    )?;
    let units = snapshot(&db)?.units;
    let owner_of = |name: &str| {
        let lane = units.iter().find(|unit| unit.name == name);
        lane.map(|lane| lineage::owner(&units, lane))
    };
    assert!(matches!(
        owner_of("prefixed"),
        Some(lineage::Owner::Gone(1003))
    ));
    assert!(matches!(
        owner_of("other"),
        Some(lineage::Owner::Elsewhere {
            host: "old-host",
            unit: "u-other"
        })
    ));
    Ok(())
}
