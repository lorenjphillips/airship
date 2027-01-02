use super::completion_tests::{copy_finished_lane, finish, launch, quiet, transition};
use super::lanes_tests::{Pair, accept_command, pair};
use super::remote_completion_tests::{completed, queue};
use super::start_tests::{Fixture, TestResult, failure, run};
use super::*;
use airship_engine::units::{Unit, session_ops};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

fn reporting(service: &mut Service) -> TestResult {
    let context = service.units.as_mut().ok_or("missing context")?;
    context.framework = "default".into();
    context
        .read_adapters
        .insert("stub".into(), context.runtimes["stub"].read_adapter());
    Ok(())
}

async fn history(
    root: &Path,
    closed: usize,
    forwarded: bool,
    pending: bool,
) -> TestResult<(Pair, Unit, Unit)> {
    let mut pair = pair(root).await?;
    reporting(Arc::get_mut(&mut pair.origin).ok_or("shared origin")?)?;
    let destination = if forwarded {
        reporting(Arc::get_mut(&mut pair.peer).ok_or("shared peer")?)?;
        &pair.peer
    } else {
        &pair.origin
    };
    let owner = launch(destination, "planner", None, 70).await?;
    let parent = if forwarded {
        format!("peer:{}", owner.id)
    } else {
        owner.id.clone()
    };
    let template = completed(&pair.origin, "finished", &parent).await?;
    transition(&pair.origin, &template, "closed").await?;
    for pid in 72..76 {
        launch(&pair.origin, &format!("open-{pid}"), Some(&parent), pid).await?;
    }
    {
        let path = pair.origin.home.join("state/control.sqlite3");
        let mut db = rusqlite::Connection::open(path)?;
        let tx = db.transaction()?;
        for index in 1..closed {
            copy_finished_lane(&tx, &template, &format!("build-{index}"), &parent)?;
        }
        let receipts = tx.execute(
            "INSERT INTO unit_session_state
            SELECT id,json_set(?1,'$.reported_launch',launch_id) FROM units
            WHERE closed IS NOT NULL AND id<>?2
            ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload",
            (
                serde_json::to_string(&session_ops::State::default())?,
                if pending { &template.id } else { "" },
            ),
        )?;
        assert_eq!(receipts, closed - usize::from(pending));
        tx.commit()?;
    }
    let pair = pair.restart().await?;
    if forwarded {
        pair.connect().await?;
    }
    Ok((pair, owner, template))
}

#[derive(Default)]
pub(super) struct Reads {
    requests: AtomicUsize,
    selections: AtomicUsize,
    batches: AtomicUsize,
    lanes: AtomicUsize,
    snapshots: AtomicUsize,
    verification: AtomicUsize,
    revisions: AtomicUsize,
}

impl Reads {
    pub(super) fn observe(service: &Service, forwarded: bool) -> TestResult<Arc<Self>> {
        let reads = Arc::new(Self::default());
        let probe = reads.clone();
        service.writer.on_submission(Box::new(move |request| {
            probe.requests.fetch_add(1, Relaxed);
            if matches!(request, storage::DbRequest::UnitsRevision) {
                probe.revisions.fetch_add(1, Relaxed);
            }
            if let storage::DbRequest::Units(op) = request {
                match op {
                    Request::Read => {
                        probe.snapshots.fetch_add(1, Relaxed);
                    }
                    Request::VerificationRoots(_) => {
                        probe.verification.fetch_add(1, Relaxed);
                    }
                    Request::Session(op) => {
                        if matches!(op.as_ref(), session_ops::Request::CompletionUnits) {
                            probe.selections.fetch_add(1, Relaxed);
                        }
                        if let session_ops::Request::Completions {
                            units,
                            forwarded: route,
                        } = op.as_ref()
                        {
                            assert_eq!(*route, forwarded);
                            probe.batches.fetch_add(1, Relaxed);
                            probe.lanes.fetch_add(units.len(), Relaxed);
                        }
                    }
                    _ => {}
                }
            }
            Ok(())
        }))?;
        Ok(reads)
    }

    pub(super) fn check_batch(&self, lanes: usize) {
        assert_eq!(self.selections.load(Relaxed), 1);
        assert_eq!(self.batches.load(Relaxed), 1);
        assert_eq!(self.lanes.load(Relaxed), lanes);
    }
}

async fn measure(closed: usize, forwarded: bool, pending: bool) -> TestResult {
    let fixture = Fixture::new()?;
    let (pair, owner, lane) = history(&fixture.0, closed, forwarded, pending).await?;
    let source = session_cmds::completions::candidates(&pair.origin)
        .await
        .map_err(failure)?;
    assert_eq!(
        source.units.len(),
        4 + usize::from(!forwarded) + usize::from(pending)
    );
    assert_eq!(source.pending.contains(&lane.id), pending);
    let reads = Reads::observe(&pair.origin, forwarded)?;
    let peer = Reads::observe(&pair.peer, false)?;
    let start = std::time::Instant::now();
    session_cmds::completions::pass(&pair.origin, &mut Default::default()).await;
    let elapsed = start.elapsed();
    let requests = reads.requests.load(Relaxed);
    let revisions = reads.revisions.load(Relaxed);
    let units = source.units.len();
    let batches = reads.batches.load(Relaxed);
    let lanes = reads.lanes.load(Relaxed);
    eprintln!(
        "closed={closed} forwarded={forwarded} pending={pending} {elapsed:?} \
         units={units} batches={batches} lanes={lanes} requests={requests} revisions={revisions} \
         snapshots={} verification={} peer_requests={} peer_snapshots={} peer_verification={}",
        reads.snapshots.load(Relaxed),
        reads.verification.load(Relaxed),
        peer.requests.load(Relaxed),
        peer.snapshots.load(Relaxed),
        peer.verification.load(Relaxed),
    );
    let expected = match (forwarded, pending) {
        (false, false) => 4,
        (true, false) => 2,
        (false, true) => 26 + revisions,
        (true, true) => 11,
    };
    assert_eq!(requests, expected);
    assert_eq!(
        reads.snapshots.load(Relaxed),
        if pending && !forwarded { 2 } else { 0 }
    );
    assert_eq!(reads.verification.load(Relaxed), usize::from(pending));
    reads.check_batch(4 + usize::from(pending));
    let destination = if forwarded { &pair.peer } else { &pair.origin };
    assert_eq!(
        queue(destination, &owner).await?.messages.len(),
        usize::from(pending)
    );
    assert_eq!(
        session_cmds::state(&pair.origin, &lane.id)
            .await
            .map_err(failure)?
            .reported_launch,
        Some(lane.launch_id)
    );
    pair.peer.jobs.abort().await;
    Ok(())
}

async fn deliver_past_closed_owners(stale: usize) -> TestResult<usize> {
    let fixture = Fixture::new()?;
    let mut pair = pair(&fixture.0).await?;
    reporting(Arc::get_mut(&mut pair.origin).ok_or("shared origin")?)?;
    reporting(Arc::get_mut(&mut pair.peer).ok_or("shared peer")?)?;
    let owner = launch(&pair.peer, "planner", None, 70).await?;
    let retired = launch(&pair.origin, "retired", None, 72).await?;
    let lane = completed(&pair.origin, "current", &format!("peer:{}", owner.id)).await?;
    transition(&pair.origin, &lane, "closed").await?;
    transition(&pair.origin, &retired, "closed").await?;
    {
        let mut db = rusqlite::Connection::open(pair.origin.home.join("state/control.sqlite3"))?;
        let tx = db.transaction()?;
        for index in 0..stale {
            copy_finished_lane(&tx, &lane, &format!("past-{index}"), &retired.id)?;
        }
        tx.commit()?;
    }
    let pair = pair.restart().await?;
    pair.connect().await?;
    let source = session_cmds::completions::candidates(&pair.origin).await;
    let reads = Reads::observe(&pair.origin, true)?;
    let mut forwarding = Default::default();
    let start = std::time::Instant::now();
    session_cmds::completions::pass(&pair.origin, &mut forwarding).await;
    let elapsed = start.elapsed();
    let requests = reads.requests.load(Relaxed);
    eprintln!(
        "stale={stale} {elapsed:?} units={:?} requests={requests} batches={} lanes={}",
        source.as_ref().map(|s| s.units.len()).map_err(|e| &e.code),
        reads.batches.load(Relaxed),
        reads.lanes.load(Relaxed)
    );
    let source = source.map_err(failure)?;
    assert_eq!(source.units.len(), 1);
    assert!(source.pending.contains(&lane.id));
    reads.check_batch(1);
    assert_eq!(reads.snapshots.load(Relaxed), 0);
    assert_eq!(
        session_cmds::state(&pair.origin, &lane.id)
            .await
            .map_err(failure)?
            .reported_launch,
        Some(lane.launch_id)
    );
    session_cmds::completions::pass(&pair.origin, &mut forwarding).await;
    assert_eq!(reads.lanes.load(Relaxed), 1);
    assert_eq!(queue(&pair.peer, &owner).await?.messages.len(), 1);
    pair.peer.jobs.abort().await;
    Ok(requests)
}

#[test]
fn closed_owners_do_not_add_work_or_block_delivery() -> TestResult {
    run(async {
        let baseline = deliver_past_closed_owners(0).await?;
        assert_eq!(deliver_past_closed_owners(10_001).await?, baseline);
        Ok(())
    })
}

async fn pending(service: &Service) -> TestResult<BTreeSet<String>> {
    Ok(session_cmds::completions::candidates(service)
        .await
        .map_err(failure)?
        .pending)
}

#[test]
fn closed_direct_parent_excludes_early_and_late_results_across_restart() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let mut pair = pair(&fixture.0).await?;
        reporting(Arc::get_mut(&mut pair.origin).ok_or("shared origin")?)?;
        let service = &pair.origin;
        let root = launch(service, "planner", None, 70).await?;
        let owner = launch(service, "child", Some(&root.id), 71).await?;
        let early = completed(service, "early", &owner.id).await?;
        transition(service, &early, "closed").await?;
        let late = launch(service, "late", Some(&owner.id), 72).await?;
        let local = completed(service, "same-host", &format!("origin:{}", owner.id)).await?;
        transition(service, &local, "closed").await?;
        let qualified = completed(service, "qualified", &format!("peer:{}", owner.id)).await?;
        transition(service, &qualified, "closed").await?;
        assert!(pending(service).await?.contains(&early.id));
        transition(service, &owner, "closed").await?;
        assert!(pending(service).await?.is_empty());
        finish(service, &late, json!({"status":"done","summary":"late"})).await?;
        assert!(pending(service).await?.is_empty());
        transition(service, &late, "closed").await?;
        assert!(pending(service).await?.is_empty());
        session_cmds::completions::pass(service, &mut Default::default()).await;
        assert!(queue(service, &root).await?.messages.is_empty());
        assert!(queue(service, &owner).await?.messages.is_empty());
        for lane in [early, late, local, qualified] {
            assert!(
                session_cmds::state(service, &lane.id)
                    .await
                    .map_err(failure)?
                    .reported_launch
                    .is_none()
            );
        }
        let remote = completed(service, "remote", "peer:unknown").await?;
        let unknown = completed(service, "unknown", "missing").await?;
        let follows = completed(service, "follows", &root.id).await?;
        transition(service, &follows, "closed").await?;
        units::request(
            &service.writer,
            Request::Transition {
                unit: root.id,
                operation: root.operation_id,
                phase: "closed".into(),
                diagnostic: Some("moved to peer".into()),
            },
        )
        .await?;
        let expected = BTreeSet::from([remote.id, unknown.id, follows.id]);
        assert_eq!(pending(service).await?, expected);
        let restarted = pair.restart().await?;
        assert_eq!(pending(&restarted.origin).await?, expected);
        Ok(())
    })
}

async fn return_owner(service: &Service, owner: &Unit) -> TestResult {
    use airship_engine::moves;
    let mut incoming = owner.clone();
    incoming.host = "peer".into();
    incoming.launch_id = units::new_launch_id()?;
    let driver = moves::Driver {
        host: "peer".into(),
        operation: "return".into(),
        service_generation: "peer-generation".into(),
        epoch: 1,
        beat: now(),
    };
    let source = json!({
        "binding":{"id":"return","unit":owner.id,"source":"peer","destination":service.host,
            "source_generation":"peer-generation","destination_generation":service.generation,
            "source_launch":incoming.launch_id},
        "role":"source","state":"snapshotted","phase":"snapshot","name":owner.name,
        "revision":1,"driver":driver,"created":now(),"updated":now(),"report":{},
        "spec":{"unit":incoming,"conversation":{"revision":0,"session_id":null,
            "input_seen":false,"history_seen":false,"transcript_bound":false}}
    });
    let db = rusqlite::Connection::open(service.home.join("state/control.sqlite3"))?;
    db.execute(
        "INSERT INTO move_records VALUES('return','destination','\"staged\"',1,
            json_set(?1,'$.role','destination','$.state','staged','$.phase','transfer'),0,1)",
        [source.to_string()],
    )?;
    db.execute(
        "INSERT INTO move_reservations VALUES('return',?1,unixepoch()+7200)",
        [&owner.name],
    )?;
    moves::request(
        &service.writer,
        moves::Request::Peer(Box::new(serde_json::from_value(source)?)),
    )
    .await?;
    moves::request(
        &service.writer,
        moves::Request::ImportCarry {
            id: "return".into(),
            driver,
            carry: serde_json::from_value(json!({"steps":[],"decisions":[]}))?,
        },
    )
    .await?;
    db.execute_batch(
        "BEGIN;
         UPDATE move_records SET terminal=1,state='\"committed\"',
            payload=json_set(payload,'$.state','committed') WHERE id='return';
         DELETE FROM move_unit_leases WHERE move_id='return';
         DELETE FROM move_reservations WHERE move_id='return';
         COMMIT;",
    )?;
    units::request(
        &service.writer,
        Request::Receipt {
            launch: incoming.launch_id.clone(),
            pane: "%73".into(),
            root: serde_json::from_value(json!({
                "launch_id":incoming.launch_id,"unit_id":owner.id,"pid":73,"native_start":"ticks:1",
                "boot_id":"fixture-boot","uid":service.uid,"gid":service.uid,
                "oneshot":false,"read_only":false,"created_at":now()
            }))?,
        },
    )
    .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn returning_move_import_restores_unreported_results_once() -> TestResult {
    for moved in [false, true] {
        let fixture = Fixture::new()?;
        let mut service = quiet(&fixture.0).await?;
        reporting(&mut service)?;
        let owner = launch(&service, "planner", None, 71).await?;
        let lane = launch(&service, "away", Some(&owner.id), 72).await?;
        units::request(
            &service.writer,
            Request::Transition {
                unit: owner.id.clone(),
                operation: owner.operation_id.clone(),
                phase: "closed".into(),
                diagnostic: moved.then(|| "moved to peer".into()),
            },
        )
        .await?;
        finish(&service, &lane, json!({"status":"done","summary":"away"})).await?;
        transition(&service, &lane, "closed").await?;
        assert_eq!(pending(&service).await?.contains(&lane.id), moved);
        return_owner(&service, &owner).await?;
        assert!(pending(&service).await?.contains(&lane.id));
        let mut forwarding = Default::default();
        session_cmds::completions::pass(&service, &mut forwarding).await;
        assert!(pending(&service).await?.is_empty());
        assert_eq!(
            session_cmds::state(&service, &lane.id)
                .await
                .map_err(failure)?
                .reported_launch,
            Some(lane.launch_id)
        );
        tokio::time::advance(Duration::from_secs(3600)).await;
        super::completion_tests::rewrite(&service, &owner.id, |state| state.framework_sent_at = 0)
            .await?;
        session_cmds::completions::pass(&service, &mut forwarding).await;
        assert_eq!(queue(&service, &owner).await?.messages.len(), 1);
    }
    Ok(())
}

#[test]
#[ignore]
fn completion_pass_cost() -> TestResult {
    run(async {
        for closed in [1000, 9995, 10000] {
            for forwarded in [false, true] {
                measure(closed, forwarded, false).await?;
                measure(closed, forwarded, true).await?;
            }
        }
        Ok(())
    })
}

#[tokio::test(start_paused = true)]
async fn a_closed_lane_remains_reportable_until_the_owner_send_commits() -> TestResult {
    let fixture = Fixture::new()?;
    let mut service = quiet(&fixture.0).await?;
    reporting(&mut service)?;
    let owner = launch(&service, "planner", None, 71).await?;
    let previous = completed(&service, "finished", &owner.id).await?;
    transition(&service, &previous, "stopped").await?;
    session_ops::request(
        &service.writer,
        session_ops::Request::Reported(vec![(previous.id.clone(), previous.launch_id.clone())]),
    )
    .await?;
    let operation = accept_command(&service, CommandId::Restart, &previous.id, false).await?;
    let saved = snapshot(&service).await.map_err(failure)?;
    let job = saved
        .jobs
        .iter()
        .find(|job| job.operation == operation)
        .ok_or("missing restart")?;
    let mut lane = previous.clone();
    lane.operation_id = operation.clone();
    transition(&service, &lane, "stopped").await?;
    lane.launch_id = job.launch.clone();
    units::request(
        &service.writer,
        Request::Replace {
            unit: lane.id.clone(),
            operation,
            launch: lane.launch_id.clone(),
            permissions: job.spec.permissions.clone(),
        },
    )
    .await?;
    units::request(
        &service.writer,
        Request::Receipt {
            launch: lane.launch_id.clone(),
            pane: "%72".into(),
            root: serde_json::from_value(json!({
                "launch_id":lane.launch_id,"unit_id":lane.id,"pid":72,"native_start":"ticks:1",
                "boot_id":"fixture-boot","uid":service.uid,"gid":service.uid,
                "oneshot":true,"read_only":false,"created_at":now()
            }))?,
        },
    )
    .await?;
    assert_ne!(previous.launch_id, lane.launch_id);
    assert_eq!(
        session_cmds::state(&service, &lane.id)
            .await
            .map_err(failure)?
            .reported_launch,
        Some(previous.launch_id)
    );
    finish(
        &service,
        &lane,
        json!({"launch_id":lane.launch_id,"status":"done","summary":"replacement"}),
    )
    .await?;
    transition(&service, &lane, "closed").await?;
    let mut forwarding = Default::default();
    session_cmds::completions::pass(&service, &mut forwarding).await;
    let messages = queue(&service, &owner).await?.messages;
    assert_eq!(messages.len(), 1);
    assert!(messages[0].text.contains("replacement"));
    assert_eq!(
        session_cmds::state(&service, &lane.id)
            .await
            .map_err(failure)?
            .reported_launch,
        Some(lane.launch_id)
    );
    tokio::time::advance(Duration::from_secs(3600)).await;
    session_cmds::completions::pass(&service, &mut forwarding).await;
    assert_eq!(queue(&service, &owner).await?.messages.len(), 1);
    let source = session_cmds::completions::candidates(&service)
        .await
        .map_err(failure)?;
    assert!(source.units.iter().all(|unit| unit.id != lane.id));
    Ok(())
}

async fn deliver_with_history(forwarded: bool) -> TestResult {
    let fixture = Fixture::new()?;
    let (pair, owner, lane) = history(&fixture.0, 1, forwarded, true).await?;
    let retired = launch(&pair.origin, "retired", None, 76).await?;
    let unreported = completed(&pair.origin, "unreported", &retired.id).await?;
    transition(&pair.origin, &unreported, "closed").await?;
    transition(&pair.origin, &retired, "closed").await?;
    for service in [&pair.origin, &pair.peer]
        .into_iter()
        .take(1 + usize::from(forwarded))
    {
        let db = rusqlite::Connection::open(service.home.join("state/control.sqlite3"))?;
        db.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10001)
             INSERT INTO units SELECT 'past-'||i,'past-'||i,host,
             json_set(spec,'$.cwd','/fixture/work-'||i,'$.launch.cwd','/fixture/work-'||i,
             '$.launch.unit','past-'||i,'$.launch.env.AIRSHIP_UNIT','past-'||i),
             'launch-'||i,NULL,NULL,'closed',NULL,1,1,2,operation_id
             FROM n CROSS JOIN (SELECT * FROM units WHERE closed IS NULL LIMIT 1);",
        )?;
    }
    let pair = pair.restart().await?;
    if forwarded {
        pair.connect().await?;
    }
    let destination = if forwarded { &pair.peer } else { &pair.origin };
    let mut forwarding = Default::default();
    for _ in 0..2 {
        session_cmds::completions::pass(&pair.origin, &mut forwarding).await;
    }
    let messages = queue(destination, &owner).await?.messages;
    pair.peer.jobs.abort().await;
    assert_eq!(messages.len(), 1);
    assert!(
        session_cmds::state(&pair.origin, &unreported.id)
            .await
            .map_err(failure)?
            .reported_launch
            .is_none()
    );
    assert_eq!(
        session_cmds::state(&pair.origin, &lane.id)
            .await
            .map_err(failure)?
            .reported_launch,
        Some(lane.launch_id)
    );
    Ok(())
}

#[test]
fn local_delivery_with_closed_units() -> TestResult {
    run(deliver_with_history(false))
}

#[test]
fn forwarded_delivery_with_closed_units() -> TestResult {
    run(deliver_with_history(true))
}
