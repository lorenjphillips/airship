use super::*;
use airship_engine::{delivery as outbox, observations as obs};

pub(super) async fn move_questions(service: &Service, src: &Record, restore: bool) -> TestResult {
    request(
        &service.writer,
        moves::Request::Decisions {
            id: src.binding.id.clone(),
            driver: src.driver.clone(),
            restore,
        },
    )
    .await?;
    Ok(())
}

pub(super) async fn ask(service: &Service, id: &str) -> TestResult<String> {
    let owner = live_owner(service, id).await?;
    let caller =
        super::super::start_tests::local(service.uid, &service.host, id, &owner.launch_id)?;
    let ask = CreateDecision {
        authorization: Authorization::for_caller(&caller, false, None)?,
        generation: service.generation.clone(),
        key: RequestKey::generate(now())?,
        expected_policy_revision: 0,
        input: DecisionInput {
            asker: Asker::Unit { unit: id.into() },
            question: "Which port?".into(),
            recommendation: "8080".into(),
            options: vec![],
            context: String::new(),
            action: None,
        },
    };
    let DbReply::Committed(receipt) = service
        .writer
        .submit(DbRequest::CreateDecision(ask))
        .await?
    else {
        return Err("missing question".into());
    };
    Ok(receipt.result.id)
}

pub(super) async fn answer(service: &Service, id: &str) -> TestResult {
    use outbox::{Reply, Request, request};
    let writer = &service.writer;
    let caller = session_cmds::service_caller(service).map_err(failure)?;
    let answer = Request::Mutate(Box::new(outbox::Mutation {
        authorization: Authorization::for_caller(&caller, true, None)?,
        generation: service.generation.clone(),
        key: RequestKey::generate(now())?,
        action: outbox::Action::Answer {
            id: id.into(),
            text: None,
            accept: true,
            choose: None,
        },
        dry_run: false,
        answered_by: None,
    }));
    let Reply::Accepted { operation, .. } = request(writer, answer).await? else {
        return Err("answer refused".into());
    };
    request(writer, Request::Arm(operation)).await?;
    Ok(())
}

pub(super) async fn intent(service: &Service, owner: Unit) -> TestResult<outbox::Intent> {
    let writer = &service.writer;
    let mut fence = obs::Fence {
        unit: owner.id.clone(),
        launch: owner.launch_id.clone(),
        session: owner.session_id.clone(),
        unit_revision: owner.revision,
        revision: 0,
    };
    let commit = obs::Request::Commit {
        projection: Box::new(obs::Projection {
            fence: fence.clone(),
            runtime: owner.spec.runtime.clone(),
            data: json!({"complete":true}),
        }),
        events: vec![],
        retain: None,
        reset: false,
    };
    let obs::Reply::Committed { revision, .. } = obs::request(writer, commit).await? else {
        return Err("missing observation".into());
    };
    fence.revision = revision;
    let record = launch_record(service, &owner.id, &owner.launch_id)
        .await
        .map_err(failure)?;
    let intent = outbox::Intent {
        fence,
        channel: "Stop".into(),
        source: Some(outbox::Source {
            path: "/fixture/session.jsonl".into(),
            device: 1,
            inode: 2,
            offset: 0,
        }),
        process: record.launch.and_then(|l| l.root).ok_or("missing root")?,
        pane: owner.pane.ok_or("missing pane")?,
        socket: String::new(),
        runtime: owner.spec.runtime,
        receipt_rule: outbox::ReceiptRule::Exact,
        attachments: vec![],
        native_text: None,
        message: None,
        control: None,
        turn: None,
    };
    Ok(intent)
}

async fn answer_and_deliver(service: &Service, owner: Unit, id: &str) -> TestResult {
    use outbox::{Reply, Request, request};
    let writer = &service.writer;
    answer(service, id).await?;
    let intent = intent(service, owner.clone()).await?;
    let Reply::Attempt(Some(attempt)) = request(writer, Request::Intent(Box::new(intent))).await?
    else {
        return Err("no pending answer".into());
    };
    let receipt = outbox::Evidence {
        attempt: attempt.id,
        unit: owner.id,
        launch: owner.launch_id,
        session: owner.session_id.ok_or("session missing")?,
        source: attempt.source,
        native_id: "fixture-ack".into(),
        ts: attempt.created_at as f64,
        text: attempt.text,
        native_body: None,
        user: true,
        token: None,
    };
    let confirmed = request(writer, Request::Confirm(Box::new(receipt))).await?;
    assert!(matches!(confirmed, Reply::Updated(true)));
    Ok(())
}

#[tokio::test]
async fn restarted_abort_does_not_reopen_an_answer_on_the_next_return() -> TestResult {
    use crate::service::delivery::decisions;
    let fixture = Fixture::new()?;
    let mut pair = pair(&fixture.0).await?;
    with_frozen_time(boxed(|| async {
        let a = &pair.origin;
        let b = &pair.peer;
        let owner = launch(a, "planner", None, 73).await?;
        let id = &owner.id;
        let prior = ask(a, id).await?;
        boxed(|| transfer(a, b, id)).await?;
        let before = decisions(a).await.map_err(failure)?;
        assert_eq!(before[0].id, prior);
        terminals(&mut pair, id, Some(&owner.launch_id)).await?;
        let a = &pair.origin;
        let b = &pair.peer;
        let incoming = ask(b, id).await?;
        let (src, dst) = boxed(|| prepare(b, a, id)).await?;
        assert!(
            decisions(a)
                .await
                .map_err(failure)?
                .iter()
                .any(|q| q.id == incoming)
        );
        pair = boxed(|| pair.restart()).await?;
        let a = &pair.origin;
        let b = &pair.peer;
        boxed(|| rollback(&pair, src, dst)).await?;
        assert_eq!(decisions(a).await.map_err(failure)?, before);
        let resumed = live_owner(b, id).await?;
        boxed(|| answer_and_deliver(b, resumed, &incoming)).await?;
        assert!(
            decisions(b)
                .await
                .map_err(failure)?
                .iter()
                .any(|q| q.id == incoming && q.delivered)
        );
        let pending = ask(b, id).await?;
        boxed(|| transfer(b, a, id)).await?;
        live_owner(a, id).await?;
        let questions = decisions(a).await.map_err(failure)?;
        assert!(questions.iter().all(|q| q.id != incoming));
        assert!(questions.iter().any(|q| q.id == prior));
        assert!(
            questions
                .iter()
                .any(|q| q.id == pending && q.status == "open")
        );
        Ok(())
    }))
    .await?
}

#[tokio::test]
async fn aborted_first_import_forwards_and_protects_unsaved_work() -> TestResult {
    use super::super::super::settle_tests::dirty;
    for stage in [LaunchStage::Prepared, LaunchStage::Spawned] {
        let fixture = Fixture::new()?;
        let mut hosts = Hosts::new(&fixture.0).await?;
        with_frozen_time(boxed(|| async {
            let id = hosts.owner.id.clone();
            let parent = format!("{}:{id}", hosts.pair.peer.host);
            let lane = dirty(&hosts.pair.origin, "build", &parent, 71).await?;
            terminals(&mut hosts.pair, &id, None).await?;
            let a = &hosts.pair.origin;
            let b = &hosts.pair.peer;
            let (mut src, mut dst) = boxed(|| prepare(b, a, &id)).await?;
            if stage == LaunchStage::Spawned {
                boxed(|| start(b, a, &mut src, &mut dst, stage)).await?;
            } else {
                hosts.pair = boxed(|| hosts.pair.restart()).await?;
            }
            let a = &hosts.pair.origin;
            let b = &hosts.pair.peer;
            boxed(|| rollback(&hosts.pair, src, dst)).await?;
            live_owner(b, &id).await?;
            finish(a, &lane, json!({"status":"done","summary":"built"})).await?;
            transition(a, &lane, "stopped").await?;
            assert!(matches!(
                units::request(&a.writer, Request::Capacity).await?,
                Reply::Capacity {
                    used: 0,
                    reserved: 0
                }
            ));
            for reopened in [false, true] {
                if reopened {
                    hosts.pair = boxed(|| hosts.pair.restart()).await?;
                    hosts.forwarding = Forwarding::default();
                }
                hosts.pair.connect().await?;
                let a = &hosts.pair.origin;
                let saved = by_id(a, &id)
                    .await
                    .map_err(failure)?
                    .ok_or("missing import")?;
                assert!(saved.closed.is_some());
                let closed = session_cmds::sweep(a, now() + 3700)
                    .await
                    .map_err(failure)?;
                assert!(closed.is_empty());
                if reopened {
                    completions::pass(a, &mut hosts.forwarding).await;
                    assert!(hosts.reported(&lane).await?);
                } else {
                    hosts.lose_ack(&lane).await?;
                }
                let b = &hosts.pair.peer;
                let owner = session_cmds::state(b, &id).await.map_err(failure)?;
                assert!(owner.has_receipt(&lane.id, &lane.launch_id));
                assert_eq!(queue(b, &hosts.owner).await?.messages.len(), 1);
            }
            hosts.stop().await;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        }))
        .await??;
    }
    Ok(())
}
