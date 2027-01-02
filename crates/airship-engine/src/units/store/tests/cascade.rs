use super::*;
use crate::units::lineage;

fn launch(db: &mut Connection, name: &str, role: &str, parent: Option<&str>) -> Result<Unit> {
    let mut request = begin_request(name)?;
    request.slots = 10;
    let spec = request.spec.as_mut().ok_or(Error::Closed)?;
    spec.role = role.into();
    spec.parent = parent.map(str::to_owned);
    let Reply::Accepted { unit, .. } = apply(db, Request::Begin(Box::new(request)), 1000)? else {
        return Err(Error::Closed);
    };
    db.execute("UPDATE units SET phase='live' WHERE id=?1", [&unit.id])?;
    db.execute(
        "UPDATE unit_jobs SET phase='finished' WHERE operation=?1",
        [&unit.operation_id],
    )?;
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
fn closed_job_history_does_not_crowd_out_stops_expiry_or_replay() -> Result<()> {
    let mut db = database()?;
    let original = begin_request("archived")?;
    let Reply::Accepted { unit: old, .. } =
        apply(&mut db, Request::Begin(Box::new(original.clone())), 1000)?
    else {
        return Err(Error::Closed);
    };
    db.execute_batch(
        "UPDATE units SET phase='closed', closed=1001, operation_id='history-10001';
         DELETE FROM unit_reservations;
         UPDATE unit_jobs SET phase='finished';
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10001)
         INSERT INTO operations
         SELECT 'generation','history-'||i,'history-'||i,1000,'fixture','hash',NULL,'stop',
                'succeeded','confirmed',1,'{}',1000,1001,NULL,0 FROM n;
         INSERT INTO unit_jobs
         SELECT o.id,u.id,'stop',u.launch_id,u.spec,'finished'
         FROM operations o CROSS JOIN units u WHERE o.id LIKE 'history-%';",
    )?;
    launch(&mut db, "planner", "lane", None)?;
    let Reply::Accepted { unit, .. } = apply(&mut db, stop(false)?, 1002)? else {
        return Err(Error::Closed);
    };
    apply(
        &mut db,
        Request::Transition {
            unit: unit.id.clone(),
            operation: unit.operation_id.clone(),
            phase: "stopped".into(),
            diagnostic: None,
        },
        1003,
    )?;
    apply(
        &mut db,
        Request::Complete {
            unit: unit.id,
            operation: unit.operation_id,
            command: "stop".into(),
            result: serde_json::json!({}),
        },
        1003,
    )?;
    let inert = Request::Begin(Box::new(begin_request("inert")?));
    let Reply::Accepted { unit: pending, .. } = apply(&mut db, inert.clone(), 1004)? else {
        return Err(Error::Closed);
    };
    db.progress_handler(10000, Some(|| true))?;
    let saved = snapshot(&db)?;
    db.progress_handler(0, None::<fn() -> bool>)?;
    assert!(
        saved
            .jobs
            .iter()
            .any(|job| job.operation == pending.operation_id && job.phase == "accepted")
    );
    apply(&mut db, Request::ExpireAccepted, 87401)?;
    let saved = snapshot(&db)?;
    let stopped = lineage::stopped(&saved.units);
    assert_eq!(stopped.len(), 1);
    assert!(lineage::stop_requested(&saved, stopped[0]));
    assert_eq!(saved.jobs.len(), 1);
    assert!(matches!(
        apply(&mut db, Request::PendingJobs, 87401)?,
        Reply::PendingJobs(1)
    ));
    assert!(matches!(
        apply(&mut db, inert, 87402),
        Err(Error::IdempotencyConflict("key_expired"))
    ));
    let Reply::Accepted {
        unit, replay: true, ..
    } = apply(&mut db, Request::Begin(Box::new(original)), 87402)?
    else {
        return Err(Error::Closed);
    };
    assert_eq!(unit.id, old.id);
    assert_eq!(unit.operation_id, old.operation_id);
    db.execute(
        "UPDATE unit_jobs SET phase='ready' WHERE operation LIKE 'history-%'",
        [],
    )?;
    assert!(matches!(snapshot(&db), Err(Error::StoreBusy)));
    Ok(())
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
        reap: None,
    };
    db.execute(
        "INSERT INTO move_reservations VALUES('move','two',1004)",
        [],
    )?;
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<10001)
         INSERT INTO operations
         SELECT 'generation','prior-'||i,'prior-'||i,1000,'fixture','hash',NULL,'stop',
                'succeeded','confirmed',1,'{}',1000,1001,NULL,0 FROM n;",
    )?;
    db.progress_handler(10000, Some(|| true))?;
    let Reply::Cascade { blocked, lanes, .. } = apply(&mut db, cascade.clone(), 1003)? else {
        return Err(Error::Closed);
    };
    assert!(blocked);
    assert_eq!(lanes, ["nested", "one"]);
    db.progress_handler(0, None::<fn() -> bool>)?;
    let Reply::Cascade { pending, lanes, .. } = apply(&mut db, cascade, 1004)? else {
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
        let notes = LaneNotes { asking: None };
        for reap in [None, Some(BTreeMap::from([(lane.id.clone(), notes)]))] {
            let asked = reap.is_none();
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
        Some(lineage::Owner::Gone { closed: 1003, .. })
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

#[test]
fn closed_launch_history_keeps_snapshot_and_begin_available() -> Result<()> {
    let mut db = database()?;
    let mut original = begin_request("archived")?;
    let spec = original.spec.as_mut().ok_or(Error::Closed)?;
    spec.role = "lane".into();
    spec.parent = Some("planner".into());
    spec.runner = Some(Runner {
        argv: vec!["/fixture/runner".into()],
        directory: "/fixture".into(),
        specification: serde_json::json!({}),
        login_shell: None,
        failure: None,
    });
    let Reply::Accepted { unit: lane, .. } =
        apply(&mut db, Request::Begin(Box::new(original.clone())), 1000)?
    else {
        return Err(Error::Closed);
    };
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10001)
         INSERT INTO launch_roots
         SELECT 'past-'||i,id,i,'ticks:1','fixture',1000,1000,'[[],false,false]',999
         FROM n CROSS JOIN units;
         INSERT INTO unit_launches(id,operation_id,unit_id,phase,root_launch,created_at)
         SELECT r.launch_id,u.operation_id,u.id,'released',r.launch_id,999
         FROM launch_roots r JOIN units u ON r.unit_id=u.id;
         INSERT INTO unit_launch_specs SELECT 'past-10001',json_set(spec,'$.model','earlier') FROM units;
         UPDATE unit_launches SET root_launch='past-10000' WHERE id='past-10001';
         UPDATE unit_launches SET previous='past-10001' WHERE id=(SELECT launch_id FROM units);
         INSERT INTO runner_steps SELECT id,'_finish',1,launch_id,0,
             '{\"result\":{\"finished\":true,\"result\":{\"status\":\"done\"}}}',1001 FROM units;",
    )?;
    apply(
        &mut db,
        Request::Transition {
            unit: lane.id.clone(),
            operation: lane.operation_id.clone(),
            phase: "closed".into(),
            diagnostic: None,
        },
        1002,
    )?;
    let saved = snapshot(&db)?;
    assert!(saved.launches.is_empty());
    session_ops::initialize_completions(&db)?;
    let session_ops::Reply::CompletionUnits(source) =
        session_ops::apply(&mut db, session_ops::Request::CompletionUnits, 1003)?
    else {
        return Err(Error::Closed);
    };
    let reportable = lineage::reportable(&source.units, &["planner"].into(), false);
    let reports = session_ops::Request::Completions {
        units: reportable.iter().map(|unit| unit.id.clone()).collect(),
        forwarded: false,
    };
    let Reply::Session(session_ops::Reply::Completions(results)) =
        apply(&mut db, Request::Session(Box::new(reports)), 1003)?
    else {
        return Err(Error::Closed);
    };
    assert_eq!(results[&lane.launch_id]["status"], "done");
    assert_eq!(recorded(&db)?[0].record["result"]["status"], "done");

    let Reply::Accepted {
        launch: replay,
        replay: true,
        ..
    } = apply(&mut db, Request::Begin(Box::new(original)), 1004)?
    else {
        return Err(Error::Closed);
    };
    let previous = Request::Launch {
        unit: lane.id.clone(),
        launch: replay.previous.ok_or(Error::NotFound)?,
    };
    let Reply::Launch(record) = apply(&mut db, previous, 1004)? else {
        return Err(Error::Closed);
    };
    let prior = record.launch.ok_or(Error::NotFound)?;
    assert_eq!(
        prior.applied_spec.and_then(|spec| spec.model).as_deref(),
        Some("earlier")
    );
    assert_eq!(prior.root.ok_or(Error::NotFound)?.pid, 10000);
    assert_eq!(
        record.unit.ok_or(Error::NotFound)?.launch_id,
        lane.launch_id
    );
    let Reply::Accepted { unit: active, .. } = begin(&mut db, begin_request("active")?, 1004)?
    else {
        return Err(Error::Closed);
    };
    let wrong = Request::Launch {
        unit: active.id.clone(),
        launch: lane.launch_id.clone(),
    };
    let Reply::Launch(record) = apply(&mut db, wrong, 1004)? else {
        return Err(Error::Closed);
    };
    assert!(record.launch.is_none() && record.other_owner);
    let saved = snapshot(&db)?;
    assert_eq!(saved.launches.len(), 1);
    assert_eq!(saved.launches[0].id, active.launch_id);
    db.execute(
        "UPDATE units SET closed=NULL,phase='stopped' WHERE id=?1",
        [&lane.id],
    )?;
    let mut request = begin_request("excess")?;
    request.dry_run = true;
    assert!(matches!(
        apply(&mut db, Request::Begin(Box::new(request)), 1005),
        Err(Error::StoreBusy)
    ));
    assert!(matches!(snapshot(&db), Err(Error::StoreBusy)));
    Ok(())
}

fn closed_units() -> Result<Connection> {
    let mut db = database()?;
    launch(&mut db, "planner", "orchestrator", None)?;
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10001)
         INSERT INTO units SELECT 'past-'||i,'build',host,json_set(spec,'$.role','lane'),
         'launch-'||i,NULL,NULL,'closed',NULL,1,1,i,operation_id FROM n CROSS JOIN units;
         INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at)
         SELECT launch_id,operation_id,id,'released',1 FROM units WHERE closed IS NOT NULL;
         INSERT INTO unit_history SELECT 'h-'||id,id,launch_id,name,host,'lane','fixture','/fixture',
         NULL,started,closed,NULL,'{}' FROM units WHERE closed IS NOT NULL;",
    )?;
    Ok(db)
}

#[test]
fn closed_units_leave_the_snapshot_and_remain_in_history() -> Result<()> {
    let mut db = closed_units()?;
    initialize(&db)?;
    let saved = snapshot(&db)?;
    assert_eq!(saved.units.len(), 1);
    assert_eq!(saved.units[0].name, "planner");
    db.execute("INSERT OR IGNORE INTO unit_session_state SELECT id,'{\"alias_launches\":{}}' FROM units WHERE closed IS NOT NULL", [])?;
    db.progress_handler(10000, Some(|| true))?;
    for selection in [Selection::Worktree("/missing".into()), Selection::Aliases] {
        assert!(read::select(&db, &selection)?.is_empty());
    }
    assert!(matches!(
        apply(&mut db, Request::LaneActivity(saved.units[0].id.clone()), 1002)?,
        Reply::LaneActivity(token) if token == hash(b"[]")
    ));
    assert_eq!(snapshot(&db)?.units.len(), 1);
    db.execute("UPDATE units SET pane='%8' WHERE id='past-2'", [])?;
    let panes = read::select(&db, &Selection::PreviousPanes("build".into()))?;
    assert!(panes.iter().any(|unit| unit.pane.as_deref() == Some("%8")));
    for (target, expected) in [("build", "past-10001"), ("past-2", "past-2")] {
        let rows = read::select(&db, &Selection::ClosedLane(target.into()))?;
        assert_eq!(rows[0].id, expected);
    }
    assert_eq!(
        read::select(&db, &Selection::Workspaces)?[0].name,
        "planner"
    );
    let branches = Selection::Branches {
        since: 0,
        known: Vec::new(),
        limit: 64,
    };
    assert_eq!(read::select(&db, &branches)?.len(), 1);
    for (key, id) in [
        (None, "past-10001"),
        (Some("build"), "past-10001"),
        (Some("launch-1"), "past-1"),
        (Some("h-past-2"), "past-2"),
    ] {
        assert_eq!(history(&db, 1, true, key)?[0].unit_id, id);
    }
    db.execute(
        "UPDATE units SET name='past-3',spec=json_set(spec,'$.role','lane','$.parent','past-4') WHERE id=?1",
        [&saved.units[0].id],
    )?;
    let units = snapshot(&db)?.units;
    let resolve = |target| crate::units::resolve_target(&units, target).ok_or(Error::NotFound);
    assert_eq!(resolve("past-3")?.closed, Some(3));
    let lane = resolve(&saved.units[0].id)?;
    assert!(matches!(
        lineage::owner(&units, lane),
        lineage::Owner::Gone { closed: 4, .. }
    ));
    Ok(())
}

#[test]
fn closed_units_allow_name_reuse_but_cannot_own_new_lanes() -> Result<()> {
    let mut db = closed_units()?;
    let lane = launch(&mut db, "build", "lane", None)?;
    db.progress_handler(30000, Some(|| true))?;
    assert!(matches!(
        launch(&mut db, "build", "lane", None),
        Err(Error::InvalidRequest("unit_exists"))
    ));
    assert!(matches!(
        launch(&mut db, "child", "lane", Some("past-1")),
        Err(Error::InvalidRequest("owner_stopping"))
    ));
    apply(
        &mut db,
        Request::Transition {
            unit: lane.id.clone(),
            operation: lane.operation_id,
            phase: "closed".into(),
            diagnostic: None,
        },
        1002,
    )?;
    assert_eq!(
        history(&db, 1, true, Some(&lane.launch_id))?[0].unit_id,
        lane.id
    );
    Ok(())
}

#[test]
fn framework_reads_skip_unrelated_fetches_branches_and_previous_launches() -> Result<()> {
    let mut db = database()?;
    initialize(&db)?;
    let owner = launch(&mut db, "planner", "orchestrator", None)?;
    db.execute_batch(r#"WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10001)
        INSERT INTO units SELECT 'past-'||i,'past-'||i,host,json_set(spec,'$.role','lane','$.parent',id,
        '$.worktree',json('{"source":"/fixture","path":"/tree","base":"head","branch":"","detach":true,"git":"git","common":"/fixture","common_identity":[1,2],"default_fetch_started":1000}'),
        '$.runner',json('{"argv":[],"directory":"/fixture","specification":{"framework":"other","base":"head","role":"gate"}}')),
        'launch-'||i,NULL,NULL,'closed',NULL,1,1001,1002,operation_id FROM n CROSS JOIN units;
        INSERT INTO units SELECT 'match','match',host,json_set(spec,'$.runner.specification.framework','wanted'),
        'match',NULL,NULL,'closed',NULL,1,1001,1002,operation_id FROM units WHERE id='past-1';"#)?;
    db.progress_handler(2000, Some(|| true))?;
    let gates = read::select(
        &db,
        &Selection::Fetches {
            owners: [(
                owner.id.clone(),
                FetchOwner {
                    since: 1000,
                    common_identity: (1, 2),
                },
            )]
            .into(),
            framework: "wanted".into(),
            role: "gate".into(),
            until: 1001,
        },
    );
    assert_eq!(
        gates?.iter().map(|u| u.id.as_str()).collect::<Vec<_>>(),
        ["match"]
    );
    let Reply::LaneActivity(before) =
        apply(&mut db, Request::LaneActivity(owner.id.clone()), 1003)?
    else {
        return Err(Error::Closed);
    };
    db.progress_handler(0, None::<fn() -> bool>)?;
    db.execute_batch("UPDATE units SET spec=json_set(spec,'$.worktree.detach',json('false'),'$.parent','gone') WHERE id LIKE 'past-%';
        UPDATE units SET spec=json_set(spec,'$.worktree.detach',json('false')) WHERE id='match';")?;
    db.progress_handler(2000, Some(|| true))?;
    let branches = read::select(
        &db,
        &Selection::Branches {
            since: 1000,
            known: vec![],
            limit: 64,
        },
    );
    assert_eq!(
        branches?
            .iter()
            .map(|u| u.name.as_str())
            .collect::<Vec<_>>(),
        ["match", "planner"]
    );
    assert!(
        matches!(apply(&mut db, Request::LaneActivity(owner.id),1004)?, Reply::LaneActivity(after) if after!=before)
    );
    Ok(())
}

#[test]
fn lane_activity_preserves_existing_backoff_and_tracks_finished_launches() -> Result<()> {
    let mut db = database()?;
    let owner = launch(&mut db, "planner", "orchestrator", None)?;
    let lane = launch(&mut db, "build", "lane", Some(&owner.id))?;
    db.execute(
        "INSERT INTO units SELECT 'previous','previous',host,json_set(spec,'$.parent','peer:'||?1),
        'previous',NULL,NULL,'closed',NULL,1,1,2,operation_id FROM units WHERE id=?2",
        params![owner.id, lane.id],
    )?;
    db.execute(
        "UPDATE units SET phase='stop_intent' WHERE id=?1",
        [&lane.id],
    )?;
    initialize(&db)?;
    let mut launches = [(lane.launch_id.as_str(), false), ("previous", true)];
    launches.sort_unstable();
    let token = || activity::read(&db, &owner.id);
    let seeded = token()?;
    assert_eq!(seeded, hash(&serde_json::to_vec(&launches)?));
    db.execute(
        "UPDATE units SET phase='launch_unknown' WHERE id=?1",
        [&lane.id],
    )?;
    let unknown = token()?;
    assert_ne!(unknown, seeded);
    db.execute("UPDATE units SET phase='stopped' WHERE id=?1", [&lane.id])?;
    let stopped = token()?;
    assert_ne!(stopped, unknown);
    initialize(&db)?;
    db.execute(
        "UPDATE units SET phase='closed',closed=1002 WHERE id=?1",
        [&lane.id],
    )?;
    assert_eq!(token()?, stopped);
    db.execute(
        "UPDATE units SET launch_id='replacement' WHERE id=?1",
        [&lane.id],
    )?;
    assert_ne!(token()?, stopped);
    Ok(())
}

#[test]
fn malformed_specs_and_non_text_parents_do_not_count_as_lanes() -> Result<()> {
    let mut db = database()?;
    let unit = launch(&mut db, "planner", "orchestrator", None)?;
    for batch in ["seed", "insert"] {
        for (i, spec) in [
            "{",
            r#"{"role":"lane","parent":42}"#,
            r#"{"role":"lane","parent":{}}"#,
        ]
        .iter()
        .enumerate()
        {
            db.execute(
                "INSERT INTO units SELECT ?1,?1,host,?2,?1,NULL,NULL,'live',NULL,1,1,NULL,operation_id
                 FROM units WHERE id=?3",
                params![format!("{batch}-{i}"),spec,unit.id],
            )?;
        }
        if batch == "seed" {
            initialize(&db)?;
        }
        db.execute("UPDATE units SET phase='stopped' WHERE id<>?1", [&unit.id])?;
        for owner in ["42", "{}"] {
            assert_eq!(activity::read(&db, owner)?, hash(b"[]"));
        }
        assert_eq!(db.execute("DELETE FROM units WHERE id<>?1", [&unit.id])?, 3);
    }
    Ok(())
}
