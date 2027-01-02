use super::super::super::super::{
    completion_tests::launch_receipt,
    lanes_tests::{complete_start, pair_with_clocks},
    start_tests::local,
};
use super::*;
use airship_engine::units::steps;
use moves::{Attempt, Outcome, workspace::history};
use std::process::{Command, Stdio};

async fn inspect(service: &Service, src: &Record) -> TestResult<Box<moves::View>> {
    let id = src.binding.id.clone();
    let read = moves::Request::Inspect { id };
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
    let source = inspect(b, src).await?.source.ok_or("source")?;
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
    let mut child = Command::new("/bin/cat").stdin(Stdio::piped()).spawn()?;
    register(b, src, child.id())?;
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

macro_rules! restart_case {
    ($name:ident, $age:expr, $run:expr) => {
        #[tokio::test]
        async fn $name() -> TestResult {
            scenario($age, $run).await
        }
    };
}

fn isolated(with_child: bool) -> TestResult<(std::process::Child, u32)> {
    use std::io::{BufRead, BufReader};
    let program = r#"import os, select, subprocess, sys
os.setsid()
pid = subprocess.Popen(['/bin/cat'], start_new_session=True).pid if sys.argv[1]=='true' else os.getpid()
print(pid, flush=True)
select.select([0], [], [])
"#;
    let mut root = Command::new("python3")
        .args(["-I", "-c", program, &with_child.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut line = String::new();
    BufReader::new(root.stdout.take().ok_or("stdout")?).read_line(&mut line)?;
    Ok((root, line.trim().parse()?))
}

fn root(owner: &Unit, pid: u32) -> TestResult<storage::LaunchRoot> {
    let process = NativeProcessInspector.inspect(pid)?;
    let managed = ManagedRoot {
        process: process.identity,
        unit_id: owner.id.clone(),
        launch_id: owner.launch_id.clone(),
        restrictions: Default::default(),
        known_descendants: vec![],
    };
    let gid = process.gid;
    Ok(storage::LaunchRoot::from_managed(&managed, gid, now()))
}

async fn started(pair: &mut Pair, pid: u32, runner: bool) -> TestResult<Unit> {
    let b = &pair.peer;
    let cwd = b.home.join("work");
    std::fs::create_dir(&cwd)?;
    std::fs::write(cwd.join("data"), "payload")?;
    let configure = |spec: &mut Value| {
        spec["cwd"] = json!(cwd);
        spec["launch"]["cwd"] = json!(cwd);
        spec["launch"]["env"]["CLAUDE_CONFIG_DIR"] = json!(b.home.join("units/planner/runtime"));
        if runner {
            spec["runner"] = json!({"argv":["fixture"],"directory":cwd,"specification":{}});
        }
    };
    let owner = launch_receipt(b, "planner", None, 73, configure, |u| root(u, pid)).await?;
    let marker = b.home.join(format!("pid-{}", owner.launch_id));
    std::fs::write(marker, pid.to_string())?;
    terminals(pair, &owner.id, None).await?;
    Ok(owner)
}

async fn quiesce(pair: &Pair, owner: &Unit, pid: u32) -> TestResult<(Record, impl Drop + use<>)> {
    let b = &pair.peer;
    imports::ask(b, &owner.id).await?;
    imports::answer(b, &imports::ask(b, &owner.id).await?).await?;
    let (src, dst) = stage(b, &pair.origin, &owner.id, Some("fresh")).await?;
    request(&b.writer, moves::Request::Peer(Box::new(dst))).await?;
    register(b, &src, pid)?;
    std::fs::remove_file(b.home.join("runtime-pid"))?;
    settle(b, &src)?;
    let route = pair.connect_origin().await?;
    tick(b).await?;
    Ok((src, route))
}

fn settle(b: &Service, src: &Record) -> TestResult {
    let moved = b.home.join("moves").join(&src.binding.id);
    std::fs::create_dir_all(&moved)?;
    history::settle(&moved, &Default::default())?;
    Ok(())
}

async fn drive(pair: &mut Pair, cut: State) -> TestResult<(Record, Record, impl Drop + use<>)> {
    let (mut child, pid) = isolated(false)?;
    let owner = boxed(|| started(pair, pid, false)).await?;
    let (src, route) = quiesce(pair, &owner, pid).await?;
    let b = &pair.peer;
    if cut == State::Frozen {
        interrupt(b, Cut::Source(Phase::Freeze))?;
    }
    tick(b).await?;
    questions(b, true).await?;
    assert!(child.try_wait()?.is_some());
    if cut == State::Committing {
        interrupt(b, Cut::Source(Phase::Fence))?;
    }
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

restart_case! { rollback_resumes_from_the_saved_destination_proof, STALE, async |mut pair, _| {
    let (src, dst, route) = boxed(|| drive(&mut pair, State::RollingBack)).await?;
    let b = &pair.peer;
    interrupt(b, Cut::Source(Phase::Freeze))?;
    boxed(|| abort_local(&pair.origin, &dst)).await.map_err(failure)?;
    tick(b).await?;
    intended(b, &src, State::RollingBack).await?;
    drop(route);
    let pair = boxed(|| pair.restart()).await?;
    boxed(|| restored(&pair, &src)).await
}}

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

async fn ending(
    pair: &mut Pair,
    clock: Arc<ReservationClock>,
) -> TestResult<(Record, Record, Attempt)> {
    let (src, dst, _route) = boxed(|| drive(pair, State::Expired)).await?;
    let a = &pair.origin;
    clock.0.store(now(), Ordering::Relaxed);
    interrupt(a, Cut::Finalize)?;
    tick(a).await?;
    let pending = intended(a, &src, State::Expired).await?;
    Ok((src, dst, pending))
}

restart_case! { takeover_reads_expiry_without_changing_the_destination, EXPIRED, async |mut pair, clock| {
    let (src, dst, Attempt { record: pending, .. }) = boxed(|| ending(&mut pair, clock)).await?;
    let pair = boxed(|| pair.restart()).await?;
    let (a, b) = (&pair.origin, &pair.peer);
    takeover(b, &src).await?;
    let peer = moves::Request::Peer(Box::new(pending.clone()));
    assert!(request(&b.writer, peer).await.is_err());
    let renew = moves::Request::Claim {
        id: src.binding.id.clone(), role: Role::Destination,
        expected_revision: pending.revision, driver: pending.driver.clone(), take_over: false,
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
}}

restart_case! { expiry_before_local_history_copy_recovers_even_if_cancel_is_interrupted, EXPIRED, async |pair, _| {
    let a = &pair.origin;
    let owner = launch(a, "planner", None, 73).await?;
    let (src, dst) = stage(a, a, &owner.id, Some("fresh")).await?;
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
}}

#[tokio::test]
async fn unconfirmed_expiry_stays_frozen_after_restart() -> TestResult {
    for outcome in [Outcome::Failed, Outcome::Unknown] {
        scenario(EXPIRED, async |mut pair, clock| {
            let (src, dst, pending) = boxed(|| ending(&mut pair, clock)).await?;
            let a = &pair.origin;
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
            let refusal = boxed(|| abort_local(a, &current)).await;
            let problem = refusal.err().ok_or("abort succeeded")?;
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

async fn expired<T>(pair: Pair, route: T) -> TestResult<(Pair, impl Drop)> {
    drop(route);
    let pair = boxed(|| pair.restart()).await?;
    tick(&pair.origin).await?;
    let route = pair.connect_origin().await?;
    Ok((pair, route))
}

restart_case! { stopped_freeze_is_reconciled_before_expiry_rollback, EXPIRED, async |mut pair, _| {
    let (src, dst, route) = boxed(|| drive(&mut pair, State::Frozen)).await?;
    let unit = by_id(&pair.peer, &src.binding.unit).await.map_err(failure)?;
    assert_eq!(unit.ok_or("owner")?.phase, "stopped");
    let (pair, route) = expired(pair, route).await?;
    assert_eq!(destination(&pair.origin, &dst).await?.state, State::Expired);
    tick(&pair.peer).await?;
    assert_eq!(inspect(&pair.peer, &src).await?.source.ok_or("source")?.state, State::Frozen);
    interrupt(&pair.peer, Cut::Source(Phase::Freeze))?;
    tick(&pair.peer).await?;
    intended(&pair.peer, &src, State::RollingBack).await?;
    drop(route);
    let pair = boxed(|| pair.restart()).await?;
    boxed(|| restored(&pair, &src)).await
}}

fn configure(b: &Service, moves: Value) -> TestResult {
    let path = b.home.join("config.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    config["moves"] = moves;
    Ok(std::fs::write(path, serde_json::to_vec(&config)?)?)
}

restart_case! { abandoned_fence_heals_without_the_destination, EXPIRED, async |mut pair, _| {
    let (src, _, route) = boxed(|| drive(&mut pair, State::Committing)).await?;
    let (pair, _route) = expired(pair, route).await?;
    configure(&pair.peer, json!({"self_heal_min":1}))?;
    pair.origin.jobs.abort().await;
    boxed(|| restored(&pair, &src)).await
}}

restart_case! { takeover_claims_before_resuming_quiescence, STALE, async |mut pair, _| {
    let (mut child, pid) = isolated(false)?;
    let owner = boxed(|| started(&mut pair, pid, false)).await?;
    interrupt(&pair.peer, Cut::Source(Phase::Quiesce))?;
    let (src, route) = quiesce(&pair, &owner, pid).await?;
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
}}

async fn pending_copy(pair: &Pair) -> TestResult<Record> {
    let b = &pair.peer;
    let owner = launch(b, "planner", None, 73).await?;
    let (src, dst) = stage(b, &pair.origin, &owner.id, Some("fresh")).await?;
    request(&b.writer, moves::Request::Peer(Box::new(dst))).await?;
    Ok(src)
}

restart_case! { pending_copy_stays_local, STALE, async |pair, _| {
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
    for _ in 0..3 { tick(&pair.peer).await?; }
    pair.origin.jobs.abort().await;
    assert!(calls.try_recv().is_err());
    Ok(())
}}

restart_case! { recovered_cancel_releases_the_reservation_in_one_pass, STALE, async |pair, _| {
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
}}

restart_case! { interrupted_freeze_refusal_preserves_the_running_launch, EXPIRED,
async |pair, _| refused(pair, false).await }
restart_case! { passive_stop_evidence_does_not_authorize_a_refused_freeze, EXPIRED,
async |pair, _| refused(pair, true).await }

async fn refused(mut pair: Pair, probe: bool) -> TestResult {
    let (mut child, pid) = isolated(false)?;
    let owner = boxed(|| started(&mut pair, pid, false)).await?;
    let b = &pair.peer;
    if probe {
        let launch = owner.launch_id.clone();
        units::request(&b.writer, Request::Released { launch }).await?;
        complete_start(b, &owner).await?;
        let pane = b.home.join("pane");
        let launcher = &b.units.as_ref().ok_or("context")?.launcher;
        let check = || {
            let launcher = launcher.clone();
            tokio::task::spawn_blocking(move || launcher.reconcile())
        };
        std::fs::remove_file(&pane)?;
        check().await??;
        let unknown = by_id(b, &owner.id).await.map_err(failure)?.ok_or("unit")?;
        assert_eq!(unknown.phase, "launch_unknown");
        std::fs::write(pane, &owner.launch_id)?;
        check().await??;
    }
    let (src, route) = quiesce(&pair, &owner, pid).await?;
    let mut invalid = history::Settled::default();
    invalid.base.push("invalid".into());
    history::settle(&b.home.join("moves").join(&src.binding.id), &invalid)?;
    interrupt(b, Cut::Source(Phase::Freeze))?;
    tick(b).await?;
    intended(b, &src, State::Frozen).await?;
    let (pair, _route) = expired(pair, route).await?;
    let b = &pair.peer;
    tick(b).await?;
    assert!(child.try_wait()?.is_none());
    child.wait()?;
    questions(b, false).await?;
    finished(b, &pair.origin, &src, State::Cancelled).await
}

restart_case! { freeze_finishes_the_recorded_child_after_its_root_exits, EXPIRED, async |mut pair, _| {
    let (mut root, pid) = isolated(true)?;
    let owner = boxed(|| started(&mut pair, root.id(), false)).await?;
    let (src, route) = quiesce(&pair, &owner, root.id()).await?;
    let b = &pair.peer;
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
    let _pipe = root.stdin.take();
    root.kill()?;
    root.wait()?;
    let (pair, _route) = expired(pair, route).await?;
    NativeProcessInspector.inspect(pid)?;
    boxed(|| restored(&pair, &src)).await?;
    assert!(NativeProcessInspector.inspect(pid).is_err());
    Ok(())
}}

restart_case! { stopped_runner_step_requires_one_relaunch_even_with_a_live_root, EXPIRED, async |mut pair, _| {
    let (mut child, pid) = isolated(false)?;
    let (mut step, runtime) = isolated(false)?;
    let owner = boxed(|| started(&mut pair, pid, true)).await?;
    let b = &pair.peer;
    let (unit, launch) = (&owner.id, &owner.launch_id);
    let caller = local(b.uid, &b.host, unit, launch)?;
    let begin = steps::Request::Begin {
        authorization: Authorization::for_caller(&caller, false, None)?,
        step: serde_json::from_value(json!({"key":"agent","revision":0,"unit_id":unit,
        "launch_id":launch,"runtime":"stub","session_id":"source-session","phase":"intent"}))?,
        again: false,
    };
    let saved = steps::request(&b.writer, begin).await?.ok_or("intent")?;
    let id = units::new_launch_id()?;
    let execution = steps::Request::Execution {
        unit: unit.clone(), launch: launch.clone(),
        key: saved.key, revision: saved.revision,
        runner: None, evidence_only: false,
        execution: serde_json::from_value(json!({"id":id,"directory":b.home,
        "window":format!("step-{id}"),"members":[],"dispatching":true,"stopped":false,
        "root":root(&owner,runtime)?,"pane":"%74"}))?,
    };
    steps::request(&b.writer, execution).await?;
    std::fs::write(b.home.join("step"), runtime.to_string())?;
    let (src, route) = quiesce(&pair, &owner, pid).await?;
    b.writer.on_submission(Box::new(|r| match r {
        DbRequest::Units(Request::ReadStopEvidence { .. })
        | DbRequest::Moves(moves::Request::Resolve { .. }) => Err(storage::Error::StoreBusy),
        _ => Ok(()),
    }))?;
    tick(b).await?;
    intended(b, &src, State::Frozen).await?;
    assert!(step.try_wait()?.is_some() && child.try_wait()?.is_none());
    std::fs::remove_file(b.home.join("step"))?;
    let (pair, _route) = expired(pair, route).await?;
    boxed(|| restored(&pair, &src)).await?;
    assert!(child.try_wait()?.is_some());
    let b = &pair.peer;
    let current = steps::Request::Current { unit: unit.clone() };
    let active = steps::request(&b.writer, current).await?.ok_or("lost step")?;
    assert_eq!(active.launch_id, live_owner(b, unit).await?.launch_id);
    assert_eq!(active.session_id, "source-session");
    assert!(active.execution.is_some_and(|e| e.stopped));
    Ok(())
}}

restart_case! { interrupted_freeze_refreshes_after_the_transport_window, EXPIRED, async |mut pair, _| {
    let (src, dst, _) = boxed(|| drive(&mut pair, State::Frozen)).await?;
    let clock = Arc::new(ReservationClock(AtomicU64::new(now() - STALE)));
    pair.restart_clock = Some(clock.clone());
    let pair = boxed(|| pair.restart()).await?;
    let (b, a) = (&pair.peer, &pair.origin);
    configure(b, json!({"transport_window_s":60}))?;
    interrupt(a, Cut::Finalize)?;
    tick(a).await?;
    intended(a, &src, State::Expired).await?;
    let _route = pair.connect_origin().await?;
    tick(b).await?;
    let waiting = inspect(b, &src).await?.source.ok_or("source")?;
    let since = waiting.report["transport"]["since"].as_u64().ok_or("no refusal")?;
    assert!(now() - since >= 60);
    advance(Duration::from_secs(STALE)).await;
    clock.0.store(now(), Ordering::Relaxed);
    tick(a).await?;
    assert_eq!(destination(a, &dst).await?.state, State::Expired);
    boxed(|| restored(&pair, &src)).await
}}

restart_case! { expired_handoff_after_paste_intent_allows_a_new_move, EXPIRED, async |mut pair, _| {
    use airship_engine::delivery::{Reply, Request, request};
    std::mem::swap(&mut pair.peer, &mut pair.origin);
    let (mut child, pid) = isolated(false)?;
    let owner = boxed(|| started(&mut pair, pid, false)).await?;
    reporting(Arc::get_mut(&mut pair.peer).ok_or("shared")?)?;
    let b = &pair.peer;
    let (mut src, _) = stage(b, b, &owner.id, Some("handoff")).await?;
    settle(b, &src)?;
    let mut intent = imports::intent(b, live_owner(b, &owner.id).await?).await?;
    intent.channel = "terminal".into();
    intent.native_text = Some("handoff".into());
    let evidence = Evidence::GoPrepared {
        launch: owner.launch_id, session: "source-session".into(),
        source: intent.source.clone().ok_or("source")?,
        text: "handoff".into(),
    };
    interrupt(b, Cut::Source(Phase::Quiesce))?;
    let cut = step(b, &mut src, Phase::Quiesce, State::Quiescing, evidence).await;
    assert!(cut.is_err());
    let step = intended(b, &src, State::Quiescing).await?.step;
    let delivery = Request::MoveIntent { step: Box::new(step), intent: Box::new(intent) };
    let Reply::Attempt(Some(input)) = request(&b.writer, delivery).await? else {
        return Err("input".into());
    };
    let paste = Request::PasteIntent(input.id.clone());
    assert!(matches!(request(&b.writer, paste).await?, Reply::Updated(true)));
    let pair = boxed(|| pair.restart()).await?;
    let b = &pair.peer;
    tokio::select! {
        outcome = tick(b) => outcome?,
        _ = async {loop { advance(Duration::from_secs(1)).await; }} => unreachable!()
    }
    assert_eq!(inspect(b, &src).await?.source.ok_or("source")?.state, State::Cancelled);
    let receipt = request(&b.writer, Request::Receipt(input.id)).await?;
    assert!(matches!(receipt, Reply::Receipt(None)));
    stage(b, b, &owner.id, Some("handoff")).await?;
    child.wait()?;
    Ok(())
}}
