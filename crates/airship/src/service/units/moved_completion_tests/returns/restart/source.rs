use super::super::super::super::{
    completion_tests::{begin, begin_at},
    lanes_tests::pair_with_clocks,
};
use super::*;
use moves::{Attempt, Outcome, workspace::history};
use std::process::{Command, Stdio};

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
        .ok_or_else(|| format!("missing intent for {to:?}").into())
}

async fn tick(service: &Service) -> TestResult {
    boxed(|| poll(service)).await.map_err(failure)?;
    Ok(())
}

async fn questions(b: &Service, moving: bool) -> TestResult {
    let mut qs = decisions(b).await.map_err(failure)?;
    assert_eq!(qs.len(), 2);
    qs.sort_by_key(|q| q.answer.is_some());
    for (q, prior) in qs.iter().zip(["open", "answered"]) {
        assert_eq!(q.answer.is_some(), prior == "answered");
        assert!(!q.delivered);
        assert_eq!(q.status, if moving { "moving" } else { prior });
        assert_eq!(q.moving_from_status.as_deref(), moving.then_some(prior));
    }
    Ok(())
}

async fn finished(b: &Service, a: &Service, src: &Record, state: State) -> TestResult {
    let source = inspect(b, src).await?.source.ok_or("missing source")?;
    assert_eq!(source.state, state, "{:?}", source.error);
    units::move_hooks::require_available(&connection(b)?, &src.binding.unit)?;
    released(&connection(a)?, src, true)?;
    if state == State::Cancelled {
        let owner = live_owner(b, &src.binding.unit).await?;
        assert_eq!(owner.launch_id, src.binding.source_launch);
        assert!(!b.home.join("launches").exists());
    }
    Ok(())
}

async fn restored(pair: &Pair, src: &Record) -> TestResult {
    let b = &pair.peer;
    let mut child = runtime(b, src)?;
    for _ in 0..4 {
        tick(b).await?;
    }
    child.wait()?;
    finished(b, &pair.origin, src, State::RolledBack).await?;
    questions(b, false).await?;
    let owner = live_owner(b, &src.binding.unit).await?;
    assert_eq!(owner.session_id.as_deref(), Some("source-session"));
    assert_ne!(owner.launch_id, src.binding.source_launch);
    let launches = std::fs::read_to_string(b.home.join("launches"))?;
    assert_eq!(launches.lines().collect::<Vec<_>>(), [owner.launch_id]);
    pair.origin.jobs.abort().await;
    Ok(())
}

const EXPIRED: u64 = 3 * 3600;
const STALE: u64 = 180;

async fn scenario(
    age: u64,
    run: impl AsyncFnOnce(Pair, Arc<ReservationClock>) -> TestResult,
) -> TestResult {
    let fixture = Fixture::new()?;
    let clock = |seconds| Arc::new(ReservationClock(AtomicU64::new(now() - seconds)));
    let a = clock(age);
    let pair = pair_with_clocks(&fixture.0, a.clone(), clock(STALE)).await?;
    with_frozen_time(boxed(|| run(pair, a))).await?
}

async fn running(pair: &mut Pair, pid: u32) -> TestResult<Record> {
    let b = &pair.peer;
    let cwd = b.home.join("work");
    std::fs::create_dir(&cwd)?;
    register(b, &cwd, pid)?;
    std::fs::write(cwd.join("data"), "payload")?;
    let owner = begin(b, "planner", None, |spec| {
        spec["cwd"] = json!(cwd);
        spec["launch"]["cwd"] = json!(cwd);
        spec["launch"]["env"]["CLAUDE_CONFIG_DIR"] = json!(b.home.join("units/planner/runtime"));
    })
    .await?;
    let process = NativeProcessInspector.inspect(pid)?;
    let managed = ManagedRoot {
        process: process.identity,
        unit_id: owner.id.clone(),
        launch_id: owner.launch_id.clone(),
        restrictions: Default::default(),
        known_descendants: vec![],
    };
    let receipt = Request::Receipt {
        launch: owner.launch_id.clone(),
        pane: "%73".into(),
        root: storage::LaunchRoot::from_managed(&managed, process.gid, now()),
    };
    units::request(&b.writer, receipt).await?;
    let pid = b.home.join(format!("pid-{}", owner.launch_id));
    std::fs::rename(b.home.join("runtime-pid"), &pid)?;
    terminals(pair, &owner.id, None).await?;
    let b = &pair.peer;
    imports::ask(b, &owner.id).await?;
    imports::answer(b, &imports::ask(b, &owner.id).await?).await?;
    let (src, dst) = reserve(b, &pair.origin, &owner.id).await?;
    request(&b.writer, moves::Request::Peer(dst)).await?;
    let moved = b.home.join("moves").join(&src.binding.id);
    std::fs::create_dir_all(&moved)?;
    history::settle(&moved, &Default::default())?;
    Ok(*src)
}

async fn drive(pair: &mut Pair, cut: State) -> TestResult<(Record, Record, impl Drop + use<>)> {
    let child = process()?;
    let src = boxed(|| running(pair, child.id())).await?;
    let b = &pair.peer;
    let pid = b.home.join(format!("pid-{}", src.binding.source_launch));
    let route = pair.connect_origin().await?;
    let child = std::sync::Mutex::new(Some(child));
    b.writer.on_submission(Box::new(move |request| {
        if matches!(request, DbRequest::Units(Request::ReadStopEvidence { .. }))
            && let Some(mut child) = child.lock().map_err(|_| storage::Error::Closed)?.take()
        {
            child.wait()?;
            std::fs::remove_file(&pid)?;
        }
        if let DbRequest::Moves(moves::Request::Resolve { key, evidence, .. }) = request
            && matches!(
                (cut, key.phase, evidence.as_ref()),
                (State::Frozen, Phase::Freeze, Evidence::Frozen(_))
                    | (State::RollingBack, Phase::Freeze, Evidence::Destination(_))
                    | (State::Committing, Phase::Fence, _)
            )
        {
            return Err(storage::Error::StoreBusy);
        }
        Ok(())
    }))?;
    tick(b).await?;
    tick(b).await?;
    questions(b, true).await?;
    if cut != State::Frozen {
        for _ in 0..4 {
            tick(b).await?;
        }
    }
    let view = inspect(b, &src).await?;
    let src = view.source.ok_or("missing source")?;
    let dst = view.destination.ok_or("missing destination")?;
    if matches!(cut, State::Committing | State::Frozen) {
        intended(b, &src, cut).await?;
    } else {
        assert_eq!(src.state, State::Committing, "{:?}", src.error);
        assert_eq!(dst.state, State::Prepared, "{:?}", dst.error);
    }
    Ok((src, dst, route))
}

#[tokio::test]
async fn rollback_resumes_from_the_saved_destination_proof() -> TestResult {
    scenario(STALE, async |mut pair, _| {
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
    })
    .await
}

async fn takeover(b: &Service, src: &Record) -> TestResult {
    let mut driver = src.driver.clone();
    driver.epoch += 1;
    driver.operation = units::new_launch_id()?;
    let claim = moves::Request::Claim {
        id: src.binding.id.clone(),
        role: Role::Source,
        expected_revision: inspect(b, src).await?.source.ok_or("source")?.revision,
        driver,
        take_over: true,
    };
    request(&b.writer, claim).await?;
    Ok(())
}

#[tokio::test]
async fn takeover_reads_expiry_without_changing_the_destination() -> TestResult {
    scenario(EXPIRED, async |mut pair, clock| {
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
        takeover(b, &src).await?;
        let peer = moves::Request::Peer(Box::new(pending.clone()));
        assert!(request(&b.writer, peer).await.is_err());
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
        Ok(())
    })
    .await
}

#[tokio::test]
async fn expiry_before_local_history_copy_recovers_even_if_cancel_is_interrupted() -> TestResult {
    scenario(EXPIRED, async |pair, clock| {
        let a = &pair.origin;
        let owner = begin_at(a, "planner", None, |_| {}, clock.0.load(Ordering::Relaxed)).await?;
        receipt(a, &owner.id, &owner.launch_id).await?;
        let (src, dst) = reserve(a, a, &owner.id).await?;
        let pair = boxed(|| pair.restart()).await?;
        let a = &pair.origin;
        interrupt(a, Cut::Source(Phase::Finalize))?;
        tick(a).await?;
        assert_eq!(destination(a, &dst).await?.state, State::Expired);
        intended(a, &src, State::Cancelled).await?;
        let pair = boxed(|| pair.restart()).await?;
        let a = &pair.origin;
        tick(a).await?;
        tick(a).await?;
        finished(a, a, &src, State::Cancelled).await
    })
    .await
}

#[tokio::test]
async fn unconfirmed_expiry_stays_frozen_after_restart() -> TestResult {
    for outcome in [Outcome::Failed, Outcome::Unknown] {
        scenario(EXPIRED, async |mut pair, clock| {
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
            let _route = pair.connect_origin().await?;
            let b = &pair.peer;
            if attempt.outcome == Outcome::Unknown {
                takeover(b, &src).await?;
            }
            tick(b).await?;
            let waiting = inspect(b, &src).await?.source.ok_or("source")?;
            let next = waiting.report["transport"]["next"].as_u64();
            assert!(next.is_some_and(|t| t > now()));
            tick(b).await?;
            assert_eq!(inspect(b, &src).await?.source, Some(waiting));
            let db = connection(a)?;
            let lease = units::move_hooks::lease(&db, &src.binding.unit)?;
            assert_eq!(lease.as_ref(), Some(&src.binding.id));
            let expires: i64 = db.query_row(
                "SELECT expires_at FROM move_reservations WHERE move_id=?1",
                [&src.binding.id],
                |row| row.get(0),
            )?;
            assert_eq!(Some(u64::try_from(expires)?), dst.expires);
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn stopped_freeze_is_reconciled_before_expiry_rollback() -> TestResult {
    scenario(EXPIRED, async |mut pair, _| {
        let (src, dst, route) = boxed(|| drive(&mut pair, State::Frozen)).await?;
        let b = &pair.peer;
        let unit = by_id(b, &src.binding.unit).await.map_err(failure)?;
        assert_eq!(unit.ok_or("owner")?.phase, "stopped");
        drop(route);
        let pair = boxed(|| pair.restart()).await?;
        tick(&pair.origin).await?;
        assert_eq!(destination(&pair.origin, &dst).await?.state, State::Expired);
        let route = pair.connect_origin().await?;
        tick(&pair.peer).await?;
        let source = inspect(&pair.peer, &src).await?.source.ok_or("source")?;
        assert_eq!(source.state, State::Frozen);
        interrupt(&pair.peer, Cut::Source(Phase::Freeze))?;
        tick(&pair.peer).await?;
        intended(&pair.peer, &src, State::RollingBack).await?;
        drop(route);
        let pair = boxed(|| pair.restart()).await?;
        boxed(|| restored(&pair, &src)).await
    })
    .await
}

#[tokio::test]
async fn abandoned_fence_heals_without_the_destination() -> TestResult {
    scenario(EXPIRED, async |mut pair, _| {
        let (src, _, route) = boxed(|| drive(&mut pair, State::Committing)).await?;
        drop(route);
        let pair = boxed(|| pair.restart()).await?;
        let path = pair.peer.home.join("config.json");
        let mut config: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        config["moves"] = json!({"self_heal_min":1});
        std::fs::write(path, serde_json::to_vec(&config)?)?;
        tick(&pair.origin).await?;
        let _route = pair.connect_origin().await?;
        pair.origin.jobs.abort().await;
        boxed(|| restored(&pair, &src)).await
    })
    .await
}

#[tokio::test]
async fn takeover_claims_before_resuming_quiescence() -> TestResult {
    scenario(STALE, async |mut pair, _| {
        let mut child = process()?;
        let src = boxed(|| running(&mut pair, child.id())).await?;
        let route = pair.connect_origin().await?;
        interrupt(&pair.peer, Cut::Source(Phase::Quiesce))?;
        tick(&pair.peer).await?;
        intended(&pair.peer, &src, State::Quiescing).await?;
        drop(route);
        let pair = boxed(|| pair.restart()).await?;
        let (b, a) = (&pair.peer, &pair.origin);
        let _route = pair.connect_origin().await?;
        takeover(b, &src).await?;
        tick(b).await?;
        let dst = destination(a, &src).await?;
        assert_eq!(dst.driver.epoch, src.driver.epoch + 1);
        let current = inspect(b, &src).await?.source.ok_or("source")?;
        assert_eq!(current.state, State::Quiescing, "{:?}", current.error);
        boxed(|| move_command(b, &src, CommandId::MoveCancel)).await?;
        child.wait()?;
        finished(b, a, &src, State::Cancelled).await
    })
    .await
}

async fn pending_copy(pair: &Pair) -> TestResult<Box<Record>> {
    let b = &pair.peer;
    let owner = launch(b, "planner", None, 73).await?;
    let (src, dst) = reserve(b, &pair.origin, &owner.id).await?;
    request(&b.writer, moves::Request::Peer(dst)).await?;
    Ok(src)
}

#[tokio::test]
async fn pending_copy_stays_local() -> TestResult {
    scenario(STALE, async |pair, _| {
        pending_copy(&pair).await?;
        let pair = boxed(|| pair.restart()).await?;
        let _route = pair.connect_origin().await?;
        let (tx, calls) = std::sync::mpsc::sync_channel(1);
        pair.origin.writer.on_submission(Box::new(move |r| {
            if matches!(r, DbRequest::Moves(_)) {
                let _ = tx.try_send(());
            }
            Ok(())
        }))?;
        for _ in 0..3 {
            tick(&pair.peer).await?;
        }
        pair.origin.jobs.abort().await;
        assert!(calls.try_recv().is_err());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn recovered_cancel_releases_the_reservation_in_one_pass() -> TestResult {
    scenario(STALE, async |pair, _| {
        let src = pending_copy(&pair).await?;
        let b = &pair.peer;
        interrupt(b, Cut::Source(Phase::Finalize))?;
        let cancel = boxed(|| move_command(b, &src, CommandId::MoveCancel)).await;
        assert!(cancel.is_err());
        intended(b, &src, State::Cancelled).await?;
        let pair = boxed(|| pair.restart()).await?;
        let _route = pair.connect_origin().await?;
        tick(&pair.peer).await?;
        finished(&pair.peer, &pair.origin, &src, State::Cancelled).await
    })
    .await
}

#[tokio::test]
async fn interrupted_freeze_refusal_preserves_the_running_launch() -> TestResult {
    scenario(EXPIRED, async |mut pair, _| {
        let mut child = process()?;
        let src = boxed(|| running(&mut pair, child.id())).await?;
        let b = &pair.peer;
        let route = pair.connect_origin().await?;
        tick(b).await?;
        let invalid = history::Settled {
            base: vec!["invalid".into()],
            problem: None,
        };
        history::settle(&b.home.join("moves").join(&src.binding.id), &invalid)?;
        interrupt(b, Cut::Source(Phase::Freeze))?;
        tick(b).await?;
        intended(b, &src, State::Frozen).await?;
        drop(route);
        let pair = boxed(|| pair.restart()).await?;
        tick(&pair.origin).await?;
        let _route = pair.connect_origin().await?;
        let b = &pair.peer;
        tick(b).await?;
        assert!(child.try_wait()?.is_none());
        child.wait()?;
        questions(b, false).await?;
        finished(b, &pair.origin, &src, State::Cancelled).await
    })
    .await
}

#[tokio::test]
async fn freeze_finishes_the_recorded_child_after_its_root_exits() -> TestResult {
    use std::io::{BufRead, BufReader};
    scenario(EXPIRED, async |mut pair, _| {
        let program = r#"import os, select, subprocess
os.setsid()
child = subprocess.Popen(['/bin/cat'], start_new_session=True)
print(child.pid, flush=True)
select.select([0], [], [])
"#;
        let mut root = Command::new("python3")
            .args(["-I", "-c", program])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut line = String::new();
        BufReader::new(root.stdout.take().ok_or("stdout")?).read_line(&mut line)?;
        let pid = line.trim().parse()?;
        let src = boxed(|| running(&mut pair, root.id())).await?;
        let b = &pair.peer;
        let route = pair.connect_origin().await?;
        tick(b).await?;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        b.writer.on_submission(Box::new(move |r| {
            if let DbRequest::Units(stop @ Request::StopEvidence { .. }) = r
                && tx.try_send(stop.clone()).is_ok()
            {
                return Err(storage::Error::StoreBusy);
            }
            Ok(())
        }))?;
        tick(b).await?;
        let stop = rx.try_recv()?;
        drop(rx);
        units::request(&b.writer, stop).await?;
        let launch = &src.binding.source_launch;
        let _pipe = root.stdin.take();
        root.kill()?;
        root.wait()?;
        std::fs::remove_file(b.home.join(format!("pid-{launch}")))?;
        drop(route);
        let pair = boxed(|| pair.restart()).await?;
        tick(&pair.origin).await?;
        let _route = pair.connect_origin().await?;
        NativeProcessInspector.inspect(pid)?;
        boxed(|| restored(&pair, &src)).await?;
        assert!(NativeProcessInspector.inspect(pid).is_err());
        Ok(())
    })
    .await
}
