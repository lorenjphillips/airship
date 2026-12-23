use super::*;
use crate::service::units::start_tests::{Fixture, TestResult, run, service};
use std::sync::atomic::{AtomicBool, Ordering};

const FAST: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(10),
    Duration::from_millis(1),
];

struct Watched {
    alive: mpsc::SyncSender<()>,
    exited: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl Watched {
    fn new(
        service: &Arc<Service>,
        managed: bool,
        answers: impl Fn(&Path) -> bool + Send + 'static,
    ) -> Self {
        let (alive, ended) = mpsc::sync_channel(1);
        let exited = Arc::new(AtomicBool::new(false));
        let (watched, exit) = (Arc::downgrade(service), exited.clone());
        let thread = std::thread::spawn(move || {
            watch(&watched, managed, &ended, FAST, answers, || {
                exit.store(true, Ordering::Release);
            });
        });
        Self {
            alive,
            exited,
            thread,
        }
    }

    fn finish(self) -> TestResult<bool> {
        drop(self.alive);
        self.thread.join().map_err(|_| "watch panicked")?;
        Ok(self.exited.load(Ordering::Acquire))
    }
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
            let watched = Watched::new(&service, managed, move |_| answers);
            if harmed {
                service.connections.stall.harm();
            }
            for _ in 0..80 {
                if busy {
                    service.connections.stall.progress();
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(watched.finish()?, restarts);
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
    for _ in 0..2 {
        let blocked = blocked.clone();
        runtime.spawn(async move {
            let _ = blocked.lock().map(|blocked| blocked.recv());
        });
    }
    std::thread::sleep(Duration::from_millis(50));
    let watched = Watched::new(&service, true, {
        let near = near.0.clone();
        move |_| answers(&near)
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !watched.exited.load(Ordering::Acquire) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(release);
    assert!(watched.finish()?);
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
        let open_again = now() + 2;
        let spent: Vec<_> = (0..3)
            .map(|_| json!({"at":open_again - HOUR,"restarted":true,"open_requests":[]}))
            .collect();
        save(&service.home, &spent)?;
        let watched = Watched::new(&service, true, |_| false);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!watched.exited.load(Ordering::Acquire));
        assert_eq!(saved(&service.home).len(), 4);
        tokio::time::sleep(Duration::from_millis(2800)).await;
        assert!(watched.finish()?);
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
    assert!(
        within(Duration::from_millis(20), || {
            std::thread::sleep(Duration::from_millis(200));
        })
        .is_none()
    );
    Ok(())
}
