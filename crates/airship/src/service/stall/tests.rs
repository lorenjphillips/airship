use super::*;
use crate::service::units::start_tests::{Fixture, TestResult, run, service};
use std::sync::atomic::{AtomicBool, Ordering};

const FAST: [Duration; 3] = [
    Duration::from_millis(40),
    Duration::from_millis(10),
    Duration::from_millis(1),
];

#[test]
fn only_a_stalled_service_that_fails_its_clients_restarts() -> TestResult {
    run(async {
        for (busy, harmed, managed, restarts) in [
            (false, true, true, true),
            (false, false, true, false),
            (true, true, true, false),
            (false, true, false, false),
        ] {
            let fixture = Fixture::new()?;
            let service = Arc::new(service(&fixture.0).await?);
            let (alive, ended) = mpsc::sync_channel::<()>(1);
            let exited = Arc::new(AtomicBool::new(false));
            let (watched, exit) = (Arc::downgrade(&service), exited.clone());
            let thread = std::thread::spawn(move || {
                watch(&watched, managed, &ended, FAST, || {
                    exit.store(true, Ordering::Release);
                });
            });
            for _ in 0..40 {
                if harmed {
                    service.connections.stall.harm();
                }
                if busy {
                    service.connections.stall.progress();
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            drop(alive);
            thread.join().map_err(|_| "watch panicked")?;
            assert_eq!(exited.load(Ordering::Acquire), restarts);
            assert_eq!(service.connections.stall.restarting(), restarts);
            assert_eq!(*service.stop.borrow(), restarts);
            let rows = saved(&service.home);
            assert_eq!(rows.len(), usize::from(!busy && harmed));
            assert_eq!(check(&service.home).is_some(), !rows.is_empty());
        }
        Ok(())
    })
}

#[test]
fn restarts_are_limited_and_the_record_stays_bounded() -> TestResult {
    let fixture = Fixture::new()?;
    std::fs::create_dir(fixture.0.join("state"))?;
    let open = [json!({"command":"send","seconds":200})];
    let restarted: Vec<_> = (0..5)
        .map(|index| record(&fixture.0, true, &open, 10_000 + index * 200))
        .collect();
    assert_eq!(restarted, [true, true, true, false, false]);
    assert!(record(&fixture.0, true, &open, 10_000 + 2 * HOUR));
    for index in 0..20 {
        record(&fixture.0, false, &open, 50_000 + index);
    }
    assert_eq!(saved(&fixture.0).len(), KEPT);
    Ok(())
}
