use super::*;
use crate::service::{delivery::decisions, moves::poll};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub(super) fn connection(service: &Service) -> TestResult<rusqlite::Connection> {
    let context = service.units.as_ref().ok_or("missing context")?;
    Ok(context.launcher.paths.test_connection()?)
}

fn interrupt(a: &Service, cut: Cut) -> TestResult {
    use storage::DbRequest::{Moves, Units};
    if cut == Cut::Closed {
        std::fs::write(a.home.join("hold"), "")?;
    }
    let pane = a.home.join("pane");
    let refused = AtomicBool::new(false);
    a.writer.on_submission(Box::new(move |request| {
        let interrupt = match (cut, request) {
            (Cut::Missing | Cut::Stopped, Units(Request::Transition { phase, .. })) => {
                phase == "closed"
            }
            (Cut::PaneGone, Moves(moves::Request::Inspect { .. })) => true,
            (Cut::Source(phase), Moves(moves::Request::Resolve { key, .. })) => {
                key.role == Role::Source && key.phase == phase
            }
            (Cut::Finalize, Moves(moves::Request::Resolve { key, .. })) => {
                key.phase == Phase::Finalize
            }
            _ => false,
        };
        if interrupt && !refused.swap(true, Ordering::Relaxed) {
            if cut == Cut::Missing && pane.exists() {
                std::fs::rename(&pane, pane.with_file_name("closed"))?;
            }
            return Err(storage::Error::StoreBusy);
        }
        Ok(())
    }))?;
    Ok(())
}

pub(super) async fn interrupt_abort(
    mut pair: Pair,
    dst: &Record,
    launch: &str,
    db: &rusqlite::Connection,
    cut: Cut,
    restart: bool,
) -> TestResult<Pair> {
    let id = &dst.binding.unit;
    for _ in 0..=usize::from(restart) {
        let a = &pair.origin;
        interrupt(a, cut)?;
        let current = destination(a, dst).await?;
        assert!(boxed(|| abort_local(a, &current)).await.is_err());
        let record = launch_record(a, id, launch).await.map_err(failure)?;
        let saved = record.unit.ok_or("missing import")?;
        assert_eq!(
            saved.closed.is_some(),
            !matches!(cut, Cut::Stopped | Cut::Missing)
        );
        if saved.closed.is_some() {
            assert_eq!(
                saved.diagnostic.as_deref(),
                Some(units::move_hooks::DESTINATION_ABORTED)
            );
        }
        assert_eq!(
            a.home.join("pane").exists(),
            matches!(cut, Cut::Stopped | Cut::Closed)
        );
        assert!(units::move_hooks::moving(&a.writer, id).await?);
        assert_eq!(
            units::move_hooks::lease(db, id)?.as_ref(),
            Some(&dst.binding.id)
        );
        assert_eq!(a.home.join("refused").exists(), cut == Cut::Closed);
        if restart {
            pair = boxed(|| pair.restart()).await?;
        }
    }
    let a = &pair.origin;
    if restart && cut == Cut::Stopped {
        let pane = a.home.join("pane");
        std::fs::write(&pane, "other-launch")?;
        assert!(boxed(|| abort_local(a, dst)).await.is_err());
        assert_eq!(std::fs::read_to_string(&pane)?, "other-launch");
        let saved = by_id(a, id).await.map_err(failure)?.ok_or("missing unit")?;
        assert!(saved.closed.is_none() && saved.pane.is_some());
        std::fs::write(&pane, launch)?;
    }
    if restart && matches!(cut, Cut::Closed | Cut::PaneGone | Cut::Finalize) {
        a.writer.on_submission(Box::new(|req| {
            if matches!(req, DbRequest::Units(Request::ReadStopEvidence { .. })) {
                return Err(storage::Error::StoreBusy);
            }
            Ok(())
        }))?;
    }
    Ok(pair)
}

pub(super) async fn destination(a: &Service, dst: &Record) -> TestResult<Record> {
    let read = moves::Request::Read {
        id: dst.binding.id.clone(),
        role: Role::Destination,
    };
    let moves::Reply::Record(record) = request(&a.writer, read).await? else {
        return Err("missing destination".into());
    };
    Ok(*record)
}

pub(super) fn source_session(db: &rusqlite::Connection, dst: &Record) -> TestResult<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM retained_sessions WHERE unit=?1 AND session='source-session')",
        [&dst.binding.unit],
        |row| row.get(0),
    )?)
}

pub(super) fn released(db: &rusqlite::Connection, dst: &Record, returning: bool) -> TestResult {
    units::move_hooks::require_available(db, &dst.binding.unit)?;
    let reserved: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM move_reservations WHERE move_id=?1)",
        [&dst.binding.id],
        |row| row.get(0),
    )?;
    assert!(!reserved);
    assert!(!source_session(db, dst)?);
    if !returning {
        let closed: i64 = db.query_row(
            "SELECT count(*) FROM events WHERE kind='unit.changed' AND entity_id=?1 AND json_extract(payload,'$.phase')='closed'",
            [&dst.binding.unit], |row|row.get(0))?;
        assert_eq!(closed, 1);
    }
    Ok(())
}

struct ReservationClock(AtomicU64);

impl storage::Clock for ReservationClock {
    fn now(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

#[tokio::test]
async fn expiry_completes_before_and_after_repeated_restarts() -> TestResult {
    for returning in [false, true] {
        for restarts in [0, 2] {
            let fixture = Fixture::new()?;
            let clock = Arc::new(ReservationClock(AtomicU64::new(now() - 3 * 3600)));
            let mut pair =
                super::super::super::lanes_tests::pair_at(&fixture.0, clock.clone()).await?;
            with_frozen_time(boxed(|| async {
                let a = &pair.origin;
                let b = &pair.peer;
                let owner = launch(b, "planner", None, 73).await?;
                let id = &owner.id;
                if returning {
                    boxed(|| transfer(b, a, id)).await?;
                    boxed(|| transfer(a, b, id)).await?;
                }
                let former = by_id(a, id).await.map_err(failure)?;
                let prior = former.as_ref().map(|unit| unit.launch_id.as_str());
                terminals(&mut pair, id, prior).await?;
                let a = &pair.origin;
                let b = &pair.peer;
                let question = imports::ask(b, id).await?;
                let (mut src, dst) = boxed(|| prepare(b, a, id)).await?;
                assert!(
                    decisions(a)
                        .await
                        .map_err(failure)?
                        .iter()
                        .any(|q| q.id == question)
                );
                step(b, &mut src, Phase::Fence, State::Committing, Evidence::None).await?;
                request(&a.writer, moves::Request::Peer(Box::new(src.clone()))).await?;
                let db = connection(a)?;
                assert!(source_session(&db, &dst)?);
                clock.0.store(now(), Ordering::Relaxed);
                for _ in 0..restarts {
                    let a = &pair.origin;
                    interrupt(a, Cut::Finalize)?;
                    boxed(|| poll(a)).await.map_err(failure)?;
                    let current = destination(a, &dst).await?;
                    assert_eq!(
                        (current.state, current.phase, current.failed_phase),
                        (State::Prepared, Phase::Finalize, None)
                    );
                    assert!(units::move_hooks::moving(&a.writer, id).await?);
                    pair = boxed(|| pair.restart()).await?;
                }
                let a = &pair.origin;
                let b = &pair.peer;
                boxed(|| poll(a)).await.map_err(failure)?;
                let expired = destination(a, &dst).await?;
                assert_eq!(expired.state, State::Expired);
                boxed(|| poll(a)).await.map_err(failure)?;
                assert_eq!(destination(a, &dst).await?, expired);
                released(&db, &dst, returning)?;
                assert!(decisions(a).await.map_err(failure)?.is_empty());
                let saved = by_id(a, id)
                    .await
                    .map_err(failure)?
                    .ok_or("missing record")?;
                if returning {
                    assert_eq!(json!(saved), json!(former));
                    assert_eq!(
                        std::fs::read_to_string(a.home.join("pane"))?,
                        prior.ok_or("missing inherited pane")?
                    );
                } else {
                    assert!(saved.closed.is_some());
                    assert_eq!(units::move_hooks::moved_to(&saved), Some(b.host.as_str()));
                }
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
            }))
            .await??;
        }
    }
    Ok(())
}

#[tokio::test]
async fn leased_owner_keeps_unsaved_lanes_on_both_hosts_past_grace() -> TestResult {
    use super::super::super::settle_tests::{dirty, held};
    let fixture = Fixture::new()?;
    let mut hosts = Hosts::new(&fixture.0).await?;
    with_frozen_time(boxed(|| async {
        let id = &hosts.owner.id;
        let b = &hosts.pair.peer;
        let a = &hosts.pair.origin;
        let gone = launch(b, "other", None, 74).await?;
        let remote = |id: &str| format!("{}:{id}", b.host);
        for (host, parent, name, pid) in [
            (b, id.clone(), "nearby", 71),
            (a, remote(id), "remote", 72),
            (a, remote(&gone.id), "orphan", 75),
        ] {
            let lane = dirty(host, name, &parent, pid).await?;
            finish(host, &lane, json!({"status":"done","summary":"built"})).await?;
            transition(host, &lane, "stopped").await?;
        }
        transition(b, &gone, "closed").await?;
        boxed(|| transfer(b, &hosts.third, id)).await?;
        terminal(&mut hosts.pair.peer, Some(&hosts.owner.launch_id))?;
        let b = &hosts.pair.peer;
        let (mut src, mut dst) = boxed(|| prepare(&hosts.third, b, id)).await?;
        boxed(|| start(&hosts.third, b, &mut src, &mut dst, LaunchStage::Spawned)).await?;
        interrupt(b, Cut::Finalize)?;
        assert!(boxed(|| abort_local(b, &dst)).await.is_err());
        assert!(
            by_id(b, id)
                .await
                .map_err(failure)?
                .is_some_and(|u| u.closed.is_some())
        );
        assert!(units::move_hooks::moving(&b.writer, id).await?);
        hosts.pair.connect().await?;
        for (service, name, closed) in [(b, "nearby", vec![]), (a, "remote", vec!["orphan"])] {
            assert_eq!(
                session_cmds::sweep(service, now() + 3700)
                    .await
                    .map_err(failure)?,
                closed
            );
            let rows = held(service).await?;
            assert!(
                rows.iter()
                    .any(|row| row.0 == name && row.1 == "unsaved_work")
            );
        }
        boxed(|| poll(b)).await.map_err(failure)?;
        assert_eq!(destination(b, &dst).await?.state, State::Aborted);
        for (service, name) in [(b, "nearby"), (a, "remote")] {
            assert!(
                held(service)
                    .await?
                    .iter()
                    .any(|row| row.0 == name && row.1 == "unsaved_work")
            );
        }
        hosts.stop().await;
        Ok(())
    }))
    .await?
}

fn process() -> TestResult<std::process::Child> {
    use std::process::{Command, Stdio};
    Ok(Command::new("/bin/cat").stdin(Stdio::piped()).spawn()?)
}

fn runtime(b: &Service, src: &Record) -> TestResult<std::process::Child> {
    let cwd = Path::new(
        src.spec["unit"]["spec"]["cwd"]
            .as_str()
            .ok_or("missing cwd")?,
    );
    let runtime = process()?;
    register(b, cwd, runtime.id())?;
    Ok(runtime)
}

fn register(b: &Service, cwd: &Path, pid: u32) -> TestResult {
    use std::os::unix::fs::DirBuilderExt;
    let config = b.home.join("units/planner/runtime");
    let project = airship_engine::runtimes::claude::session::project_key(cwd).ok_or("project")?;
    let dir = config.join("projects").join(project);
    for path in [&dir, &config.join("sessions")] {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
    }
    std::fs::write(dir.join("source-session.jsonl"), "")?;
    std::fs::write(b.home.join("runtime-pid"), pid.to_string())?;
    std::fs::write(
        config.join(format!("sessions/{pid}.json")),
        serde_json::to_vec(
            &json!({"pid":pid,"sessionId":"source-session","status":"idle","tmux":"%73"}),
        )?,
    )?;
    Ok(())
}

async fn move_command(b: &Service, src: &Record, command: CommandId) -> TestResult {
    let mut caller = session_cmds::service_caller(b).map_err(failure)?;
    let invocation = Invocation {
        command,
        arguments: serde_json::Map::from_iter([("id".into(), json!(src.binding.id))]),
        options: Default::default(),
    };
    let result = crate::service::moves::dispatch(b, &mut caller, &invocation, None, None).await;
    result.map_err(failure)?;
    Ok(())
}

pub(super) async fn rollback_source(pair: &Pair, src: &Record) -> TestResult {
    let b = &pair.peer;
    let _route = pair.connect_origin().await?;
    let mut runtime = runtime(b, src)?;
    let result = move_command(b, src, CommandId::MoveRollback).await;
    runtime.wait()?;
    pair.origin.jobs.abort().await;
    result?;
    let read = moves::Request::Read {
        id: src.binding.id.clone(),
        role: Role::Source,
    };
    let moves::Reply::Record(source) = request(&b.writer, read).await? else {
        return Err("missing source".into());
    };
    assert_eq!(source.state, State::RolledBack);
    Ok(())
}

mod source;
