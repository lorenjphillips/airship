use super::super::super::super::{
    completion_tests::{begin, begin_at},
    lanes_tests::{pair_at, pair_with_clocks},
};
use super::*;
use moves::{Attempt, Outcome};

async fn inspect(service: &Service, src: &Record) -> TestResult<Box<moves::View>> {
    let read = moves::Request::Inspect {
        id: src.binding.id.clone(),
    };
    let moves::Reply::View(view) = request(&service.writer, read).await? else {
        return Err("missing move".into());
    };
    Ok(view)
}

async fn intended(service: &Service, src: &Record, to: State) -> TestResult<Attempt> {
    let view = *inspect(service, src).await?;
    view.attempts
        .into_iter()
        .find(|a| a.step.to == to && a.outcome == Outcome::Intended)
        .ok_or_else(|| {
            format!(
                "missing intent for {to:?}, source {:?}, destination {:?}",
                view.source.map(|r| (r.state, r.error)),
                view.destination.map(|r| (r.state, r.error))
            )
            .into()
        })
}

async fn tick(service: &Service) -> TestResult {
    boxed(|| poll(service)).await.map_err(failure)?;
    Ok(())
}

async fn restored(pair: &Pair, src: &Record) -> TestResult {
    let b = &pair.peer;
    let mut child = runtime(b, src)?;
    for _ in 0..4 {
        tick(b).await?;
    }
    child.wait()?;
    let source = inspect(b, src).await?.source.ok_or("missing source")?;
    assert_eq!(source.state, State::RolledBack, "{:?}", source.error);
    let id = &src.binding.unit;
    assert!(!units::move_hooks::moving(&b.writer, id).await?);
    let owner = live_owner(b, id).await?;
    assert_eq!(owner.session_id.as_deref(), Some("source-session"));
    assert_ne!(owner.launch_id, src.binding.source_launch);
    assert_eq!(
        std::fs::read_to_string(b.home.join("launches"))?
            .lines()
            .collect::<Vec<_>>(),
        [owner.launch_id]
    );
    pair.origin.jobs.abort().await;
    Ok(())
}

fn old_clock() -> Arc<ReservationClock> {
    Arc::new(ReservationClock(AtomicU64::new(now() - 3 * 3600)))
}

async fn drive(pair: &mut Pair, cut: State) -> TestResult<(Record, Record, impl Drop + use<>)> {
    use moves::workspace::history;
    let b = &pair.peer;
    let cwd = b.home.join("work");
    std::fs::create_dir(&cwd)?;
    let child = synthetic_runtime(b, &cwd)?;
    let owner = begin(b, "planner", None, |spec| {
        spec["cwd"] = json!(cwd);
        spec["launch"]["cwd"] = json!(cwd);
        spec["launch"]["env"]["CLAUDE_CONFIG_DIR"] = json!(b.home.join("units/planner/runtime"));
    })
    .await?;
    let process = NativeProcessInspector.inspect(child.id())?;
    let managed = ManagedRoot {
        process: process.identity,
        unit_id: owner.id.clone(),
        launch_id: owner.launch_id.clone(),
        restrictions: Default::default(),
        known_descendants: vec![],
    };
    units::request(
        &b.writer,
        Request::Receipt {
            launch: owner.launch_id.clone(),
            pane: "%73".into(),
            root: storage::LaunchRoot::from_managed(&managed, process.gid, now()),
        },
    )
    .await?;
    let pid = b.home.join(format!("pid-{}", owner.launch_id));
    std::fs::rename(b.home.join("runtime-pid"), &pid)?;
    terminals(pair, &owner.id, None).await?;
    let b = &pair.peer;
    let a = &pair.origin;
    let (src, dst) = reserve(b, a, &live_owner(b, &owner.id).await?).await?;
    request(&b.writer, moves::Request::Peer(Box::new(dst.clone()))).await?;
    let moved = b.home.join("moves").join(&src.binding.id);
    std::fs::create_dir_all(&moved)?;
    history::settle(&moved, &Default::default())?;
    let route = pair.connect_origin().await?;
    tick(b).await?;
    let child = std::sync::Mutex::new(Some(child));
    b.writer.on_submission(Box::new(move |request| {
        if matches!(request, DbRequest::Units(Request::ReadStopEvidence { .. }))
            && let Some(mut child) = child.lock().map_err(|_| storage::Error::Closed)?.take()
        {
            child.wait()?;
            std::fs::remove_file(&pid)?;
        }
        if let DbRequest::Moves(moves::Request::Resolve { key, evidence, .. }) = request
            && key.phase == Phase::Freeze
            && matches!(
                (cut, evidence.as_ref()),
                (State::Frozen, Evidence::Frozen(_))
                    | (State::RollingBack, Evidence::Destination(_))
            )
        {
            return Err(storage::Error::StoreBusy);
        }
        Ok(())
    }))?;
    tick(b).await?;

    if cut == State::Frozen {
        return Ok((src, dst, route));
    }
    for _ in 0..4 {
        tick(b).await?;
    }
    let view = inspect(b, &src).await?;
    let src = view.source.ok_or("missing source")?;
    let dst = view.destination.ok_or("missing destination")?;
    assert_eq!(
        (src.state, dst.state),
        (State::Committing, State::Prepared),
        "{:?} {:?}",
        src.error,
        dst.error
    );
    Ok((src, dst, route))
}

#[tokio::test]
async fn rollback_resumes_from_the_saved_destination_proof() -> TestResult {
    let fixture = Fixture::new()?;
    let mut pair = pair(&fixture.0).await?;
    with_frozen_time(boxed(|| async {
        let (src, dst, route) = boxed(|| drive(&mut pair, State::RollingBack)).await?;
        let b = &pair.peer;
        boxed(|| abort_local(&pair.origin, &dst))
            .await
            .map_err(failure)?;
        tick(b).await?;
        intended(b, &src, State::RollingBack).await?;
        drop(route);
        let pair = boxed(|| pair.restart()).await?;
        boxed(|| restored(&pair, &src)).await
    }))
    .await?
}

#[tokio::test]
async fn takeover_reads_expiry_without_changing_the_destination() -> TestResult {
    let fixture = Fixture::new()?;
    let clock = old_clock();
    let stale = Arc::new(ReservationClock(AtomicU64::new(now() - 180)));
    let mut pair = pair_with_clocks(&fixture.0, clock.clone(), stale).await?;
    with_frozen_time(boxed(|| async {
        let (src, dst, route) = boxed(|| drive(&mut pair, State::Expired)).await?;
        let a = &pair.origin;
        clock.0.store(now(), Ordering::Relaxed);
        interrupt(a, Cut::Finalize)?;
        tick(a).await?;
        let pending = intended(a, &src, State::Expired).await?.record;
        drop(route);
        let pair = boxed(|| pair.restart()).await?;
        let a = &pair.origin;
        let b = &pair.peer;
        let mut driver = src.driver.clone();
        driver.epoch += 1;
        driver.operation = units::new_launch_id()?;
        request(
            &b.writer,
            moves::Request::Claim {
                id: src.binding.id.clone(),
                role: Role::Source,
                expected_revision: src.revision,
                driver,
                take_over: true,
            },
        )
        .await?;
        assert!(
            request(&b.writer, moves::Request::Peer(Box::new(pending.clone())))
                .await
                .is_err()
        );
        let renew = moves::Request::Claim {
            id: src.binding.id.clone(),
            role: Role::Destination,
            expected_revision: pending.revision,
            driver: pending.driver.clone(),
            take_over: false,
        };
        assert!(request(&a.writer, renew).await.is_err());
        assert_eq!(destination(a, &dst).await?, pending);
        tick(a).await?;
        let expired = destination(a, &dst).await?;
        assert_eq!(expired.state, State::Expired);
        assert_eq!(expired.expires, dst.expires);
        assert_eq!(destination(b, &dst).await?, dst);
        let _route = pair.connect_origin().await?;
        boxed(|| restored(&pair, &src)).await?;
        assert_eq!(destination(b, &dst).await?, expired);
        assert_eq!(destination(a, &dst).await?, expired);
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    }))
    .await?
}

#[tokio::test]
async fn expiry_before_local_history_copy_recovers_even_if_cancel_is_interrupted() -> TestResult {
    let fixture = Fixture::new()?;
    let clock = old_clock();
    let pair = pair_at(&fixture.0, clock.clone()).await?;
    with_frozen_time(boxed(|| async {
        let a = &pair.origin;
        let owner = begin_at(a, "planner", None, |_| {}, clock.0.load(Ordering::Relaxed)).await?;
        receipt(a, &owner.id, &owner.launch_id).await?;
        let (src, dst) = reserve(a, a, &live_owner(a, &owner.id).await?).await?;
        let pair = boxed(|| pair.restart()).await?;
        let a = &pair.origin;
        a.writer.on_submission(Box::new(|request| {
            if let DbRequest::Moves(moves::Request::Resolve { key, .. }) = request
                && key.role == Role::Source
            {
                return Err(storage::Error::StoreBusy);
            }
            Ok(())
        }))?;
        tick(a).await?;
        assert_eq!(destination(a, &dst).await?.state, State::Expired);
        intended(a, &src, State::Cancelled).await?;
        let pair = boxed(|| pair.restart()).await?;
        let a = &pair.origin;
        tick(a).await?;
        tick(a).await?;
        assert_eq!(
            inspect(a, &src)
                .await?
                .source
                .ok_or("missing source")?
                .state,
            State::Cancelled
        );
        assert!(!units::move_hooks::moving(&a.writer, &owner.id).await?);
        assert_eq!(live_owner(a, &owner.id).await?.launch_id, owner.launch_id);
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    }))
    .await?
}

#[tokio::test]
async fn unconfirmed_expiry_stays_frozen_after_restart() -> TestResult {
    for outcome in [Outcome::Failed, Outcome::Unknown] {
        let fixture = Fixture::new()?;
        let clock = old_clock();
        let mut pair = pair_at(&fixture.0, clock.clone()).await?;
        with_frozen_time(boxed(|| async {
            let (src, dst, route) = boxed(|| drive(&mut pair, State::Expired)).await?;
            drop(route);
            let a = &pair.origin;
            clock.0.store(now(), Ordering::Relaxed);
            interrupt(a, Cut::Finalize)?;
            tick(a).await?;
            let pending = intended(a, &src, State::Expired).await?;
            let resolve = moves::Request::Resolve {
                key: pending.step.key,
                driver: pending.record.driver,
                outcome,
                failure: Some("interrupted finalization".into()),
                evidence: Box::new(Evidence::None),
            };
            let moves::Reply::Attempt { attempt, .. } = request(&a.writer, resolve).await? else {
                return Err("missing outcome".into());
            };
            let pair = boxed(|| pair.restart()).await?;
            let a = &pair.origin;
            tick(a).await?;
            let current = destination(a, &dst).await?;
            let problem = boxed(|| abort_local(a, &current))
                .await
                .err()
                .ok_or("abort succeeded")?;
            assert_eq!(problem.code, "move_frozen");
            assert_eq!(destination(a, &dst).await?, attempt.record);
            assert!(inspect(a, &src).await?.attempts.contains(&attempt));
            let db = connection(a)?;
            assert_eq!(
                units::move_hooks::lease(&db, &src.binding.unit)?.as_ref(),
                Some(&src.binding.id)
            );
            let expires: i64 = db.query_row(
                "SELECT expires_at FROM move_reservations WHERE move_id=?1",
                [&src.binding.id],
                |row| row.get(0),
            )?;
            assert_eq!(Some(u64::try_from(expires)?), dst.expires);
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        }))
        .await??;
    }
    Ok(())
}

#[tokio::test]
async fn stopped_freeze_is_reconciled_before_expiry_rollback() -> TestResult {
    let fixture = Fixture::new()?;
    let mut pair = pair_at(&fixture.0, old_clock()).await?;
    with_frozen_time(boxed(|| async {
        let (src, dst, route) = boxed(|| drive(&mut pair, State::Frozen)).await?;
        let b = &pair.peer;
        intended(b, &src, State::Frozen).await?;
        let unit = by_id(b, &src.binding.unit)
            .await
            .map_err(failure)?
            .ok_or("owner")?;
        assert_eq!(unit.phase, "stopped");
        drop(route);
        let pair = boxed(|| pair.restart()).await?;
        tick(&pair.origin).await?;
        assert_eq!(destination(&pair.origin, &dst).await?.state, State::Expired);
        let route = pair.connect_origin().await?;
        tick(&pair.peer).await?;
        let source = inspect(&pair.peer, &src).await?.source.ok_or("source")?;
        assert_eq!(source.state, State::Frozen);
        pair.peer.writer.on_submission(Box::new(|request| {
            if let DbRequest::Moves(moves::Request::Resolve { key, .. }) = request
                && key.phase == Phase::Freeze
            {
                return Err(storage::Error::StoreBusy);
            }
            Ok(())
        }))?;
        tick(&pair.peer).await?;
        intended(&pair.peer, &src, State::RollingBack).await?;
        drop(route);
        let pair = boxed(|| pair.restart()).await?;
        boxed(|| restored(&pair, &src)).await
    }))
    .await?
}
