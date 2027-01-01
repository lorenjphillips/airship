use super::completion_tests::{copy_finished_lane, launch, quiet, transition};
use super::remote_completion_tests::{completed, queue};
use super::start_tests::{Fixture, TestResult, failure, run};
use super::*;
use airship_engine::units::session_ops;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

async fn history(root: &Path, closed: usize, forwarded: bool) -> TestResult<Service> {
    let service = quiet(root).await?;
    let owner = if forwarded {
        "peer:planner".to_owned()
    } else {
        launch(&service, "planner", None, 71).await?.id
    };
    let template = completed(&service, "finished", &owner).await?;
    transition(&service, &template, "closed").await?;
    for pid in 72..76 {
        launch(&service, &format!("open-{pid}"), Some(&owner), pid).await?;
    }
    let path = service.home.join("state/control.sqlite3");
    drop(service);
    {
        let mut db = rusqlite::Connection::open(path)?;
        let tx = db.transaction()?;
        for index in 1..closed {
            copy_finished_lane(&tx, &template, &format!("build-{index}"), &owner)?;
        }
        let receipts = tx.execute(
            "INSERT INTO unit_session_state
            SELECT id,json_set(?1,'$.reported_launch',launch_id) FROM units WHERE closed IS NOT NULL
            ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload",
            [serde_json::to_string(&session_ops::State::default())?],
        )?;
        assert_eq!(receipts, closed);
        tx.commit()?;
    }
    let mut service = quiet(root).await?;
    service.units.as_mut().ok_or("missing context")?.framework = "default".into();
    Ok(service)
}

#[derive(Default)]
struct Reads {
    requests: AtomicUsize,
    batches: AtomicUsize,
    lanes: AtomicUsize,
}

#[test]
#[ignore]
fn completion_pass_cost() -> TestResult {
    run(async {
        for closed in [1000, 9995, 10000] {
            for forwarded in [false, true] {
                let fixture = Fixture::new()?;
                let service = history(&fixture.0, closed, forwarded).await?;
                let reads = Arc::new(Reads::default());
                let probe = reads.clone();
                service.writer.on_submission(Box::new(move |request| {
                    probe.requests.fetch_add(1, Relaxed);
                    if let storage::DbRequest::Units(Request::Session(op)) = request
                        && let session_ops::Request::Completions {
                            units,
                            forwarded: route,
                        } = op.as_ref()
                    {
                        assert_eq!(*route, forwarded);
                        probe.batches.fetch_add(1, Relaxed);
                        probe.lanes.fetch_add(units.len(), Relaxed);
                    }
                    Ok(())
                }))?;
                let start = std::time::Instant::now();
                session_cmds::completions::pass(&service, &mut Default::default()).await;
                let elapsed = start.elapsed();
                let requests = reads.requests.load(Relaxed);
                let source = session_cmds::completions::candidates(&service)
                    .await
                    .map_err(failure)?;
                assert_eq!(source.units.len(), if forwarded { 4 } else { 5 });
                assert_eq!(reads.batches.load(Relaxed), 1);
                assert_eq!(reads.lanes.load(Relaxed), 4);
                eprintln!(
                    "closed={closed} forwarded={forwarded} {elapsed:?} requests={requests} units={} batches={} lanes={}",
                    source.units.len(),
                    reads.batches.load(Relaxed),
                    reads.lanes.load(Relaxed)
                );
            }
        }
        Ok(())
    })
}

#[tokio::test(start_paused = true)]
async fn a_closed_lane_remains_reportable_until_the_owner_send_commits() -> TestResult {
    let fixture = Fixture::new()?;
    let mut service = quiet(&fixture.0).await?;
    let context = service.units.as_mut().ok_or("missing context")?;
    context.framework = "default".into();
    context
        .read_adapters
        .insert("stub".into(), context.runtimes["stub"].read_adapter());
    let owner = launch(&service, "planner", None, 71).await?;
    let lane = completed(&service, "finished", &owner.id).await?;
    transition(&service, &lane, "closed").await?;
    session_ops::request(
        &service.writer,
        session_ops::Request::Reported(vec![(lane.id.clone(), "previous".into())]),
    )
    .await?;
    let mut forwarding = Default::default();
    session_cmds::completions::pass(&service, &mut forwarding).await;
    assert_eq!(queue(&service, &owner).await?.messages.len(), 1);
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
