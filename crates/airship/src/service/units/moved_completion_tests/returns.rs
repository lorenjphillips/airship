use super::*;
use airship_engine::moves::{self, Evidence, Phase, Record, Role, State, request};

async fn step(
    service: &Service,
    record: &mut Record,
    phase: Phase,
    to: State,
    evidence: Evidence,
) -> TestResult {
    let key = moves::StepKey {
        move_id: record.binding.id.clone(),
        role: record.role,
        phase,
        phase_epoch: 1,
    };
    let step = moves::Step {
        key: key.clone(),
        driver: record.driver.clone(),
        expected_revision: record.revision,
        to,
        launch_id: (to == State::Starting)
            .then(units::new_launch_id)
            .transpose()?,
        evidence: evidence.clone(),
    };
    request(&service.writer, moves::Request::Intent(Box::new(step))).await?;
    let resolve = moves::Request::Resolve {
        key,
        driver: record.driver.clone(),
        outcome: moves::Outcome::Completed,
        failure: None,
        evidence: Box::new(evidence),
    };
    let moves::Reply::Attempt { attempt, .. } = request(&service.writer, resolve).await? else {
        return Err("missing move outcome".into());
    };
    *record = attempt.record;
    Ok(())
}

async fn prepare(from: &Service, to: &Service, id: &str) -> TestResult<(Record, Record)> {
    let owner = by_id(from, id)
        .await
        .map_err(failure)?
        .ok_or("owner missing")?;
    let binding = moves::Binding {
        id: format!("mv-{}", units::new_launch_id()?),
        unit: owner.id.clone(),
        source: from.host.clone(),
        destination: to.host.clone(),
        source_generation: from.generation.clone(),
        destination_generation: to.generation.clone(),
        source_launch: owner.launch_id.clone(),
    };
    let driver = moves::Driver {
        host: from.host.clone(),
        operation: binding.id.clone(),
        service_generation: from.generation.clone(),
        epoch: 1,
        beat: now(),
    };
    let create = |role| {
        moves::Request::Create(Box::new(moves::Create {
            binding: binding.clone(),
            role,
            driver: driver.clone(),
            spec: json!({"unit":owner,"strategy":"fresh"}),
            report: json!({}),
            expected_unit_revision: Some(owner.revision),
            destination_name: owner.name.clone(),
            slots: 20,
        }))
    };
    let moves::Reply::Record(mut src) = request(&from.writer, create(Role::Source)).await? else {
        return Err("missing source".into());
    };
    let moves::Reply::Record(mut dst) = request(&to.writer, create(Role::Destination)).await?
    else {
        return Err("missing destination".into());
    };
    let freeze = moves::FreezeProof {
        launch: owner.launch_id.clone(),
        process_identity: "fixture".into(),
        source_stopped_at: now(),
        session_quiescent_at: now(),
        stopped_processes: vec![],
    };
    let digest = "a".repeat(64);
    let manifest = Evidence::Manifest {
        sha256: digest.clone(),
        freeze: freeze.clone(),
    };
    step(
        from,
        &mut src,
        Phase::Quiesce,
        State::Quiescing,
        Evidence::None,
    )
    .await?;
    step(
        from,
        &mut src,
        Phase::Freeze,
        State::Frozen,
        Evidence::Frozen(freeze),
    )
    .await?;
    transition(from, &owner, "stopped").await?;
    let moves::Reply::Carry(carry) = request(
        &from.writer,
        moves::Request::Carry {
            id: binding.id.clone(),
        },
    )
    .await?
    else {
        return Err("missing carry".into());
    };
    let bytes = serde_json::to_vec(&carry)?;
    step(
        from,
        &mut src,
        Phase::Snapshot,
        State::Snapshotted,
        manifest.clone(),
    )
    .await?;
    request(&to.writer, moves::Request::Peer(src.clone())).await?;
    step(to, &mut dst, Phase::Transfer, State::Staged, manifest).await?;
    request(
        &to.writer,
        moves::Request::ImportCarry {
            id: binding.id.clone(),
            driver: driver.clone(),
            carry: serde_json::from_slice(&bytes)?,
        },
    )
    .await?;
    let prepared = Evidence::Prepared {
        workspace_digest: digest.clone(),
        created: vec![],
    };
    step(to, &mut dst, Phase::Prepare, State::Prepared, prepared).await?;
    Ok((*src, *dst))
}

async fn start(
    from: &Service,
    to: &Service,
    src: &mut Record,
    dst: &mut Record,
) -> TestResult<String> {
    step(from, src, Phase::Fence, State::Committing, Evidence::None).await?;
    request(&to.writer, moves::Request::Peer(Box::new(src.clone()))).await?;
    let fence = Evidence::Fence(src.fence.clone().ok_or("missing fence")?);
    step(to, dst, Phase::Start, State::Starting, fence).await?;
    let launch = dst
        .destination_launch
        .clone()
        .ok_or("missing destination launch")?;
    request(
        &to.writer,
        moves::Request::UnitLaunch {
            id: src.binding.id.clone(),
            driver: src.driver.clone(),
            launch: launch.clone(),
            rollback: false,
            spec: Box::new(serde_json::from_value::<Unit>(src.spec["unit"].clone())?.spec),
        },
    )
    .await?;
    receipt(to, &src.binding.unit, &launch).await?;
    Ok(launch)
}

async fn receipt(to: &Service, id: &str, launch: &str) -> TestResult {
    units::request(
        &to.writer,
        Request::Receipt {
            launch: launch.into(),
            pane: "%73".into(),
            root: serde_json::from_value(json!({
                "launch_id":launch,"unit_id":id,"pid":73,"native_start":"ticks:1",
                "boot_id":"fixture-boot","uid":to.uid,"gid":to.uid,
                "oneshot":false,"read_only":false,"created_at":now()
            }))?,
        },
    )
    .await?;
    Ok(())
}

async fn transfer(from: &Service, to: &Service, id: &str) -> TestResult {
    let (mut src, mut dst) = prepare(from, to, id).await?;
    let launch = start(from, to, &mut src, &mut dst).await?;
    let verified = Evidence::Verified {
        launch,
        session_id: None,
        receipt: "live".into(),
    };
    step(to, &mut dst, Phase::Verify, State::Verified, verified).await?;
    let delivered = Evidence::Delivered {
        attempt: "go".into(),
        receipt: "ok".into(),
    };
    step(to, &mut dst, Phase::Go, State::Live, delivered).await?;
    request(&from.writer, moves::Request::Peer(Box::new(dst.clone()))).await?;
    let proof = Evidence::Destination(moves::DestinationProof {
        binding: src.binding.clone(),
        manifest_sha256: src.manifest_sha256.clone().ok_or("missing manifest")?,
        destination_revision: dst.revision,
        state: dst.state,
        process_stopped: false,
    });
    step(from, &mut src, Phase::Release, State::Released, proof).await?;
    step(
        to,
        &mut dst,
        Phase::Finalize,
        State::Committed,
        Evidence::None,
    )
    .await
}

enum Retry {
    Local,
    Intermediate,
    Former,
}

#[tokio::test]
async fn qualified_lane_wakes_its_owner_once_between_moves() -> TestResult {
    let fixture = Fixture::new()?;
    let mut hosts = Hosts::new(&fixture.0).await?;
    with_frozen_time(boxed(|| async {
        let a = &hosts.pair.origin;
        let b = &hosts.pair.peer;
        let id = &hosts.owner.id;
        let parent = format!("{}:{id}", b.host);
        let lane = launch(a, "build", Some(&parent), 71).await?;
        hosts.pair.connect().await?;
        boxed(|| transfer(b, a, id)).await?;
        hosts.complete(&lane).await?;
        completions::pass(a, &mut hosts.forwarding).await;
        assert!(hosts.reported(&lane).await?);
        assert_eq!(queue(a, &hosts.owner).await?.messages.len(), 1);
        rusqlite::Connection::open(a.home.join("state/control.sqlite3"))?
            .execute("UPDATE delivery_queues SET payload=json_set(payload,'$.messages[0].status','delivered')", [])?;
        boxed(|| transfer(a, b, id)).await?;
        completions::pass(a, &mut hosts.forwarding).await;
        assert!(hosts.reported(&lane).await?);
        assert_eq!(queue(a, &hosts.owner).await?.messages.len(), 1);
        assert!(queue(b, &hosts.owner).await?.messages.is_empty());
        hosts.stop().await;
        Ok(())
    })).await?
}

#[tokio::test]
async fn remote_batch_evicts_only_the_oldest_receipts_even_after_a_full_move() -> TestResult {
    use super::super::completion_tests::rewrite;
    for (count, moved) in [(4095, false), (4096, false), (4096, true)] {
        let fixture = Fixture::new()?;
        let mut hosts = Hosts::start(&fixture.0, moved).await?;
        with_frozen_time(boxed(|| async {
            let id = &hosts.owner.id;
            let a = &hosts.pair.origin;
            let b = &hosts.pair.peer;
            let key = |n: usize| format!("u-old:{n:032x}");
            rewrite(if moved { a } else { b }, id, |state| {
                state.remote_reported = (0..count).map(key).collect()
            })
            .await?;
            if moved {
                boxed(|| transfer(a, b, id)).await?;
            }
            let parent = format!("{}:{id}", b.host);
            let first = launch(a, "first", Some(&parent), 71).await?;
            let second = launch(a, "second", Some(&parent), 72).await?;
            hosts.complete(&first).await?;
            hosts.complete(&second).await?;
            hosts.pair.connect().await?;
            completions::pass(a, &mut hosts.forwarding).await;
            let saved = session_cmds::state(b, id).await.map_err(failure)?;
            assert_eq!(saved.remote_reported.len(), 4096);
            assert_eq!(saved.remote_reported[0], key(count + 2 - 4096));
            for lane in [first, second] {
                assert!(hosts.reported(&lane).await?);
                assert!(saved.has_receipt(&lane.id, &lane.launch_id));
            }
            assert_eq!(queue(b, &hosts.owner).await?.messages.len(), 1);
            hosts.stop().await;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        }))
        .await??;
    }
    Ok(())
}

#[tokio::test]
async fn lost_ack_then_return_to_the_lane_host_wakes_once() -> TestResult {
    retry_after_loss(Retry::Local).await
}

#[tokio::test]
async fn lost_ack_then_return_to_the_intermediate_host_wakes_once() -> TestResult {
    retry_after_loss(Retry::Intermediate).await
}

#[tokio::test]
async fn former_owner_acknowledges_after_release_even_when_destination_is_offline() -> TestResult {
    retry_after_loss(Retry::Former).await
}

async fn retry_after_loss(retry: Retry) -> TestResult {
    let fixture = Fixture::new()?;
    let mut hosts = Hosts::start(&fixture.0, true).await?;
    with_frozen_time(boxed(|| async {
        let owner = &hosts.owner.id;
        let lane = launch(&hosts.pair.origin, "build", Some(owner), 71).await?;
        boxed(|| transfer(&hosts.pair.origin, &hosts.pair.peer, owner)).await?;
        if matches!(retry, Retry::Intermediate) {
            boxed(|| transfer(&hosts.pair.peer, &hosts.third, owner)).await?;
            serve(&hosts.third, UnixListener::bind(fixture.0.join("last"))?).await;
        }
        hosts.pair.connect().await?;
        hosts.complete(&lane).await?;
        hosts.lose_ack(&lane).await?;
        {
            let (from, to) = match retry {
                Retry::Local => (&hosts.pair.peer, &hosts.pair.origin),
                Retry::Intermediate => (&hosts.third, &hosts.pair.peer),
                Retry::Former => (&hosts.pair.peer, &hosts.third),
            };
            assert_eq!(queue(from, &hosts.owner).await?.messages.len(), 1);
            rusqlite::Connection::open(from.home.join("state/control.sqlite3"))?
                .execute("UPDATE delivery_queues SET payload=json_set(payload,'$.messages[0].status','delivered')", [])?;
            boxed(|| transfer(from, to, &hosts.owner.id)).await?;
        }
        hosts.pair = boxed(|| hosts.pair.restart()).await?;
        hosts.pair.connect().await?;
        let mut forwarding = Forwarding::default();
        completions::pass(&hosts.pair.origin, &mut forwarding).await;
        assert!(hosts.reported(&lane).await?);
        let mut wakes = 0;
        for service in [&hosts.pair.origin, &hosts.pair.peer, &hosts.third] {
            wakes += queue(service, &hosts.owner).await?.messages.len();
        }
        assert_eq!(wakes, 1);
        hosts.stop().await;
        Ok(())
    })).await?
}

#[tokio::test]
async fn repeated_moves_merge_overlapping_histories_and_keep_the_newest_launches() -> TestResult {
    use super::super::completion_tests::rewrite;
    let fixture = Fixture::new()?;
    let hosts = Hosts::start(&fixture.0, true).await?;
    with_frozen_time(boxed(|| async {
        let id = &hosts.owner.id;
        let a = &hosts.pair.origin;
        let b = &hosts.pair.peer;
        let key = |n: usize| format!("u-{:032x}:{n:032x}", 10000 - n);
        rewrite(a, id, |state| {
            state.remote_reported = (0..3).map(key).collect()
        })
        .await?;
        boxed(|| transfer(a, b, id)).await?;
        rewrite(b, id, |state| {
            state.remote_reported = (2..4097).map(key).collect()
        })
        .await?;
        for (from, to) in [(b, a), (a, b), (b, &hosts.third)] {
            boxed(|| transfer(from, to, id)).await?;
            let receipts = session_cmds::state(to, id)
                .await
                .map_err(failure)?
                .remote_reported;
            assert_eq!(receipts.len(), 4096);
            assert!(!receipts.contains(&key(0)));
            assert!(receipts.contains(&key(1)));
            assert!(receipts.contains(&key(4096)));
        }
        hosts.stop().await;
        Ok(())
    }))
    .await?
}

async fn rollback(a: &Service, b: &Service, mut src: Record, dst: Record) -> TestResult {
    crate::service::moves::abort_local(a, &dst)
        .await
        .map_err(failure)?;
    let moves::Reply::Record(dst) = request(
        &a.writer,
        moves::Request::Read {
            id: dst.binding.id,
            role: Role::Destination,
        },
    )
    .await?
    else {
        return Err("missing abort".into());
    };
    assert_eq!(dst.state, State::Aborted);
    request(&b.writer, moves::Request::Peer(dst.clone())).await?;
    let proof = if src.state == State::Committing {
        Evidence::Destination(moves::DestinationProof {
            binding: src.binding.clone(),
            manifest_sha256: src.manifest_sha256.clone().ok_or("missing manifest")?,
            destination_revision: dst.revision,
            state: dst.state,
            process_stopped: true,
        })
    } else {
        Evidence::None
    };
    step(b, &mut src, Phase::Release, State::RollingBack, proof).await?;
    let launch = src.binding.source_launch.clone();
    receipt(b, &src.binding.unit, &launch).await?;
    step(
        b,
        &mut src,
        Phase::Finalize,
        State::RolledBack,
        Evidence::Restored {
            launch,
            receipt: "live".into(),
        },
    )
    .await
}

#[tokio::test]
async fn aborted_return_before_launch_forwards_results_after_restart() -> TestResult {
    aborted_return(false).await
}

#[tokio::test]
async fn aborted_return_after_launch_forwards_results() -> TestResult {
    aborted_return(true).await
}

async fn aborted_return(started: bool) -> TestResult {
    use airship_engine::delivery as outbox;
    let fixture = Fixture::new()?;
    let mut hosts = Hosts::start(&fixture.0, true).await?;
    with_frozen_time(boxed(|| async {
        let owner = hosts.owner.clone();
        let id = &owner.id;
        let a = &hosts.pair.origin;
        let b = &hosts.pair.peer;
        let during = launch(a, "during", Some(id), 71).await?;
        let later = launch(a, "later", Some(id), 72).await?;
        boxed(|| transfer(a, b, id)).await?;
        let former = launch_record(a, id, &owner.launch_id)
            .await
            .map_err(failure)?;
        let (mut src, mut dst) = boxed(|| prepare(b, a, id)).await?;
        if started {
            boxed(|| start(b, a, &mut src, &mut dst)).await?;
        }
        hosts.complete(&during).await?;
        completions::pass(a, &mut hosts.forwarding).await;
        assert!(!hosts.reported(&during).await?);
        assert!(queue(a, &owner).await?.messages.is_empty());
        if let Some(launch) = &dst.destination_launch {
            use std::os::unix::fs::PermissionsExt;
            let terminal = fixture.0.join("terminal");
            std::fs::write(
                &terminal,
                format!(
                    r#"#!/bin/sh
case " $* " in
*" list-panes "*) echo '%73|73|fixture|1|0|planner|fixture|planner|{launch}||80|24' ;;
*" show-environment "*) echo 'AIRSHIP_LAUNCH={launch}' ;;
esac
"#
                ),
            )?;
            std::fs::set_permissions(&terminal, std::fs::Permissions::from_mode(0o700))?;
            let context = Arc::get_mut(&mut hosts.pair.origin)
                .and_then(|a| a.units.as_mut())
                .ok_or("missing launcher")?;
            context.launcher.server = Client::new(
                terminal,
                Socket::Path(fixture.0.join("private.sock")),
                Default::default(),
            )?
            .managed(Hosting::Unregistered);
        } else {
            hosts.pair = boxed(|| hosts.pair.restart()).await?;
        }
        let a = &hosts.pair.origin;
        let imported = src.binding.source_launch.clone();
        let destination = dst.destination_launch.clone();
        boxed(|| rollback(a, &hosts.pair.peer, src, dst)).await?;
        let restored = launch_record(a, id, &owner.launch_id)
            .await
            .map_err(failure)?;
        assert_eq!(json!(restored.unit), json!(former.unit));
        assert_eq!(json!(restored.launch), json!(former.launch));
        for launch in [Some(imported), destination].into_iter().flatten() {
            assert!(
                launch_record(a, id, &launch)
                    .await
                    .map_err(failure)?
                    .launch
                    .is_none()
            );
        }
        let other = launch(a, &owner.name, None, 74).await?;
        transition(a, &other, "closed").await?;
        hosts.complete(&later).await?;
        hosts.pair.connect().await?;
        hosts.lose_ack(&during).await?;
        let sent = queue(&hosts.pair.peer, &owner).await?;
        assert_eq!(sent.messages.len(), 1);
        hosts.pair = boxed(|| hosts.pair.restart()).await?;
        hosts.forwarding = Forwarding::default();
        hosts.pair.connect().await?;
        let a = &hosts.pair.origin;
        let b = &hosts.pair.peer;
        for _ in 0..2 {
            completions::pass(a, &mut hosts.forwarding).await;
        }
        let pending = queue(b, &owner).await?;
        assert_eq!(pending.messages.len(), 1);
        assert_eq!(pending.messages[0].id, sent.messages[0].id);
        let saved = session_cmds::state(b, id).await.map_err(failure)?;
        for lane in [&during, &later] {
            assert!(hosts.reported(lane).await?);
            assert!(saved.has_receipt(&lane.id, &lane.launch_id));
        }
        assert!(queue(a, &owner).await?.messages.is_empty());
        let caller = session_cmds::service_caller(b).map_err(failure)?;
        outbox::request(
            &b.writer,
            outbox::Request::Mutate(Box::new(outbox::Mutation {
                authorization: Authorization::for_caller(&caller, false, Some("fixture"))?,
                generation: b.generation.clone(),
                key: RequestKey::generate(now())?,
                action: outbox::Action::Cancel {
                    unit: id.clone(),
                    revision: pending.revision,
                    id: pending.messages[0].id.clone(),
                },
                dry_run: false,
                answered_by: None,
            })),
        )
        .await?;
        boxed(|| transfer(b, a, id)).await?;
        completions::pass(a, &mut hosts.forwarding).await;
        assert_eq!(
            by_id(a, id)
                .await
                .map_err(failure)?
                .ok_or("missing owner")?
                .phase,
            "live"
        );
        assert!(queue(a, &owner).await?.messages.is_empty());
        hosts.stop().await;
        Ok(())
    }))
    .await?
}
