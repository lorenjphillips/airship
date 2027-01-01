use super::*;
use crate::service::tests::HANG_GUARD;
use crate::service::units::start_tests::{Fixture, TestResult, run, service};

const FAST: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(10),
    Duration::from_millis(1),
];

fn expect_restart(
    service: &Arc<Service>,
    answers: impl Fn(&Path) -> bool + Send + 'static,
) -> TestResult {
    let (alive, ended) = mpsc::sync_channel(1);
    let (exit, exited) = mpsc::sync_channel(1);
    let watched = Arc::downgrade(service);
    let thread = std::thread::spawn(move || {
        watch(
            &watched,
            true,
            poll_until_stopped(ended),
            FAST,
            answers,
            || {
                let _ = exit.send(());
            },
        );
    });
    exited.recv_timeout(HANG_GUARD)?;
    drop(alive);
    thread.join().map_err(|_| "watch panicked")?;
    Ok(())
}

#[test]
fn only_a_stalled_service_that_fails_its_clients_restarts() -> TestResult {
    run(async {
        for (busy, harmed, answers, managed, restarts) in [
            (false, true, true, true, true),
            (false, false, false, true, true),
            (false, false, true, true, false),
            (true, true, false, true, false),
            (false, true, false, false, false),
        ] {
            let fixture = Fixture::new()?;
            let service = Arc::new(service(&fixture.0).await?);
            let stall = &service.connections.stall;
            if harmed {
                stall.harm();
            }
            let mut at = Instant::now();
            let mut polls = 0;
            let mut exited = false;
            let probed = std::cell::Cell::new(false);
            watch(
                &Arc::downgrade(&service),
                managed,
                |poll| {
                    if polls == 30 {
                        return None;
                    }
                    polls += 1;
                    if busy && polls % 5 == 1 {
                        stall.progress_at(at);
                    }
                    at += poll;
                    Some(at)
                },
                [STALL, POLL, Duration::ZERO],
                |_| {
                    probed.set(true);
                    answers
                },
                || exited = true,
            );
            if !harmed {
                assert!(probed.get());
            }
            assert_eq!(exited, restarts);
            if !restarts {
                assert_eq!(polls, 30);
            }
            assert_eq!(service.connections.stall.restarting(), restarts);
            assert_eq!(*service.stop.borrow(), restarts);
            let rows = saved(&service.home);
            assert_eq!(rows.len(), usize::from(restarts || !managed));
            assert_eq!(check(&service.home).is_some(), !rows.is_empty());
        }
        Ok(())
    })
}

#[test]
fn a_service_with_every_worker_blocked_is_restarted() -> TestResult {
    let fixture = Fixture::new()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let service = Arc::new(runtime.block_on(service(&fixture.0))?);
    let name = airship_engine::units::new_launch_id()?;
    let near = Fixture(Path::new("/tmp").join(format!("as-{}", &name[..12])));
    std::fs::create_dir_all(near.0.join("run"))?;
    let socket = near.0.join("run/service.sock");
    let listener = {
        let _context = runtime.enter();
        UnixListener::bind(socket)?
    };
    let accepting = service.clone();
    runtime.spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let limit = Arc::new(Semaphore::new(1));
            let Ok(permit) = limit.clone().try_acquire_owned() else {
                return;
            };
            let admission = lifecycle::Admission::new(permit, limit);
            tokio::spawn(connection(stream, accepting.clone(), admission));
        }
    });
    assert!(answers(&near.0));
    let (release, blocked) = mpsc::sync_channel::<()>(1);
    let blocked = Arc::new(Mutex::new(blocked));
    let (entered, workers) = mpsc::channel();
    for _ in 0..2 {
        let entered = entered.clone();
        let blocked = blocked.clone();
        runtime.spawn(async move {
            let _ = entered.send(());
            let _ = blocked.lock().map(|blocked| blocked.recv());
        });
    }
    drop(entered);
    for _ in 0..2 {
        workers.recv_timeout(HANG_GUARD)?;
    }
    expect_restart(&service, {
        let near = near.0.clone();
        move |_| answers(&near)
    })?;
    drop(release);
    assert_eq!(saved(&service.home).len(), 1);
    drop(service);
    runtime.shutdown_timeout(Duration::from_secs(5));
    Ok(())
}

#[test]
fn a_lasting_stall_restarts_once_the_hourly_limit_allows_it() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = Arc::new(service(&fixture.0).await?);
        let spent: Vec<_> = (0..3)
            .map(|_| json!({"at":now(),"restarted":true,"open_requests":[]}))
            .collect();
        save(&service.home, &spent)?;
        expect_restart(&service, |home| {
            let mut rows = saved(home);
            if rows.len() == 4 {
                assert_eq!(rows[3]["restarted"], false);
                rows[0]["at"] = json!(now() - HOUR);
                assert!(save(home, &rows).is_ok());
            }
            false
        })?;
        let rows = saved(&service.home);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[3]["restarted"], true);
        Ok(())
    })
}

#[test]
fn restarts_are_limited_and_the_record_stays_bounded() -> TestResult {
    let fixture = Fixture::new()?;
    std::fs::create_dir(fixture.0.join("state"))?;
    let open = [json!({"command":"send","seconds":200})];
    let restarted = (0..5)
        .map(|index| record(&fixture.0, true, &open, 10_000 + index * 200, false))
        .collect::<io::Result<Vec<_>>>()?;
    assert_eq!(restarted, [true, true, true, false, false]);
    assert!(record(&fixture.0, true, &open, 10_000 + 2 * HOUR, false)?);
    for index in 0..20 {
        record(&fixture.0, false, &open, 50_000 + index, false)?;
    }
    assert_eq!(saved(&fixture.0).len(), KEPT);
    let (release, wait) = mpsc::channel::<()>();
    assert!(within(Duration::from_millis(20), move || wait.recv()).is_none());
    drop(release);
    Ok(())
}
