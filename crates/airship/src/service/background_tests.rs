use super::*;
use crate::service::units::start_tests::{Fixture, TestResult, service};

#[tokio::test(start_paused = true)]
async fn each_work_table_wakes_the_loop() -> TestResult {
    let fixture = Fixture::new()?;
    let service = Arc::new(service(&fixture.0).await?);
    let unit = units::completion_tests::launch_with(&service, "probe", None, 71, |_| {}).await?;
    airship_engine::units::steps::hold(&service.writer, &unit.id, &unit.launch_id, "move").await?;
    let db = rusqlite::Connection::open(service.home.join("state/control.sqlite3"))?;
    let writes = [
        "UPDATE units SET revision=revision+1",
        "UPDATE unit_jobs SET phase='finished'",
        "UPDATE unit_reservations SET created_at=created_at+1",
        "UPDATE unit_launches SET created_at=created_at+1",
        "UPDATE unit_launch_specs SET spec=spec||' '",
        "UPDATE launch_roots SET created_at=created_at+1",
        "INSERT INTO unit_stop_evidence SELECT launch_id,'[]' FROM units",
        "INSERT INTO unit_session_state SELECT id,'{}' FROM units",
        "INSERT INTO unit_session_bindings SELECT launch_id,'session','{}' FROM units",
        "DELETE FROM unit_fresh_launches WHERE launch IN (SELECT launch_id FROM units)",
        "UPDATE unit_conversation_facts SET input_seen=1",
        "INSERT INTO unit_conversation_generations SELECT id,1 FROM units",
        "INSERT INTO delivery_queues SELECT id,1,'{}' FROM units",
        "INSERT INTO delivery_attempts SELECT 'attempt',id,launch_id,'{}',1,1 FROM units",
        "INSERT INTO delivery_jobs SELECT operation_id,'{}',1 FROM units",
        "INSERT INTO decisions VALUES('d','local','external','external','{}','q','r','[]','{}','open',1,1,1,NULL,NULL,NULL,'poll',0,NULL,NULL,NULL,NULL)",
        "INSERT INTO move_records VALUES('move','source','finished',1,'{}',1,1)",
        "INSERT INTO move_steps VALUES('move','source','create',0,'hash','{}')",
        "INSERT INTO move_unit_leases SELECT id,'move',launch_id,'source',1 FROM units",
        "INSERT INTO move_reservations VALUES('move','fixture',1)",
        "INSERT INTO controller_tag_intents SELECT id,pane,name,launch_id,host,'applied' FROM units",
        "INSERT INTO permission_notifications VALUES('op','local','notice','delivered')",
        "INSERT INTO runner_steps SELECT id,'test',1,launch_id,0,'{}',1 FROM units",
        "UPDATE runner_step_holds SET released=1",
        "INSERT INTO runtime_observations SELECT id,launch_id,NULL,'stub',revision,1,'{}' FROM units",
    ];
    let tick = Duration::from_millis(100);
    let start = Instant::now();
    let mut passes = Vec::new();
    let mut statements = writes.iter();
    background_loop(&service, service.stop.subscribe(), tick, || {
        passes.push(start.elapsed());
        let statement = statements.next();
        let service = &service;
        let db = &db;
        async move {
            if let Some(sql) = statement {
                let trigger = db.execute_batch(&format!(
                    "DROP TRIGGER IF EXISTS exercise;
                     CREATE TRIGGER exercise AFTER UPDATE OF clock_floor ON meta BEGIN {sql}; END;"
                ));
                assert!(trigger.is_ok(), "{sql}: {trigger:?}");
                let write = service.writer.submit(DbRequest::Maintain).await;
                assert!(write.is_ok(), "{sql}: {:?}", write.err());
            } else {
                service.stop.send_replace(true);
            }
            Ok(false)
        }
    })
    .await;
    service.jobs.drain().await;
    for (pair, sql) in passes.windows(2).zip(writes) {
        assert_eq!(pair[1] - pair[0], tick, "{sql}");
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn refusal_wait_starts_after_slow_health_work() -> TestResult {
    let fixture = Fixture::new()?;
    let service = Arc::new(units::completion_tests::quiet(&fixture.0).await?);
    let mut config = units::raw_config(&service.home).map_err(units::start_tests::failure)?;
    config["tick"]["fast_seconds"] = json!(1);
    std::fs::write(
        service.home.join("config.json"),
        serde_json::to_vec(&config)?,
    )?;
    let gate = service.units.as_ref().ok_or("units")?.gate.lock().await;
    let tick = Duration::from_millis(250);
    let start = Instant::now();
    let mut passes = Vec::new();
    let refused = tokio::sync::Notify::new();
    let worker = background_loop(&service, service.stop.subscribe(), tick, || {
        passes.push(start.elapsed());
        if passes.len() == 2 {
            assert_eq!(start.elapsed(), Duration::from_secs(1));
            refused.notify_one();
            return std::future::ready(Err(error("store_busy", "refused")));
        }
        if passes.len() == 3 {
            service.stop.send_replace(true);
        }
        std::future::ready(Ok(false))
    });
    let slow = async {
        refused.notified().await;
        for _ in 0..100_000 {
            if service.tick_gate.try_lock().is_err() {
                tokio::time::advance(Duration::from_secs(3)).await;
                drop(gate);
                return TestResult::Ok(());
            }
            tokio::task::yield_now().await;
        }
        Err("health pass did not start".into())
    };
    let ((), health) = tokio::join!(worker, slow);
    health?;
    service.jobs.drain().await;
    assert_eq!(passes[2] - passes[1], Duration::from_secs(5));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn blocked_completion_waits_for_idle_and_remains_pending() -> TestResult {
    let fixture = Fixture::new()?;
    let service = Arc::new(service(&fixture.0).await?);
    let gate = service.tick_gate.lock().await;
    service
        .completion_schedule
        .lock()
        .map_err(|_| "schedule")?
        .retry(1);
    let tick = Duration::from_millis(250);
    let start = Instant::now();
    let mut passes = Vec::new();
    background_loop(&service, service.stop.subscribe(), tick, || {
        passes.push(start.elapsed());
        if passes.len() == 4 {
            service.stop.send_replace(true);
        }
        std::future::ready(Ok(false))
    })
    .await;
    drop(gate);
    assert_eq!(passes, [tick, tick * 4, tick * 8, tick * 12]);
    assert!(
        audit::Background::default()
            .completions(&service)
            .await
            .map_err(units::start_tests::failure)?
    );
    service.jobs.drain().await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn maintenance_owner_stops_at_thirty_seconds_only_while_in_maintenance() -> TestResult {
    for (seconds, clear) in [(5, false), (60, false), (5, true)] {
        let fixture = Fixture::new()?;
        let mut service = service(&fixture.0).await?;
        service.maintenance_owner = true;
        service.maintenance = true.into();
        let service = Arc::new(service);
        let start = Instant::now();
        let tick = Duration::from_secs(seconds);
        let mut last = None;
        let worker = background_loop(&service, service.stop.subscribe(), tick, || {
            let at = start.elapsed();
            if let Some(previous) = last.replace(at) {
                assert!(at - previous >= tick);
            }
            if at > Duration::from_secs(60) {
                service.stop.send_replace(true);
            }
            std::future::ready(Ok(true))
        });
        let uninstall = async {
            if clear {
                tokio::time::sleep(Duration::from_secs(10)).await;
                service
                    .maintenance
                    .store(false, std::sync::atomic::Ordering::Release);
            }
        };
        tokio::join!(worker, uninstall);
        service.jobs.drain().await;
        if clear {
            assert!(last.is_some_and(|at| at > Duration::from_secs(60)));
        } else {
            assert!(last.is_none());
            assert!(*service.stop.borrow());
            assert_eq!(start.elapsed(), Duration::from_secs(30));
        }
    }
    Ok(())
}
