use super::*;
use crate::service::units::{
    completion_tests::launch_with,
    start_tests::{Fixture, TestResult, delegated, failure, local, request_key, service},
};
use airship_engine::{runtimes::ReadAdapter, transport::ForwardRequest};
use airship_protocol::ipc::TargetScope;
use std::io::Write;

#[tokio::test(start_paused = true)]
async fn file_wakes_require_a_changed_stamp_and_coalesce_bursts() -> TestResult {
    let fixture = Fixture::new()?;
    let path = fixture.0.join("active.jsonl");
    std::fs::write(&path, b"first")?;
    let observers = Observers::default();
    let followers = {
        let mut files = observers.files.lock().map_err(|_| "file lock")?;
        files.set_transcript("active".into(), path.clone());
        files.followers.clone()
    };
    let mut waiting = Box::pin(observers.transcript_change("active"));
    let pending = async |waiting: &mut std::pin::Pin<Box<_>>| {
        assert!(matches!(
            race(waiting, tokio::task::yield_now()).await,
            Right(())
        ));
    };
    followers.notify(std::slice::from_ref(&path));
    pending(&mut waiting).await;
    tokio::time::advance(FOLLOW_FLOOR).await;
    pending(&mut waiting).await;
    let start = Instant::now();
    std::fs::write(&path, b"changed")?;
    for _ in 0..100 {
        followers.notify(std::slice::from_ref(&path));
    }
    pending(&mut waiting).await;
    tokio::time::timeout(TRANSCRIPT_FLOOR, waiting).await?;
    assert_eq!(start.elapsed(), FOLLOW_FLOOR);

    let mut next = Box::pin(observers.transcript_change("active"));
    std::fs::write(&path, b"more changes")?;
    tokio::time::advance(FOLLOW_FLOOR).await;
    followers.notify(&[fixture.0.join("other.jsonl")]);
    pending(&mut next).await;
    followers.notify(std::slice::from_ref(&fixture.0));
    tokio::time::timeout(FOLLOW_FLOOR, next).await?;
    Ok(())
}

async fn during_wait(
    observers: &Observers,
    reply: impl Future<Output = ReplyResult>,
    change: impl FnOnce() -> TestResult,
) -> ReplyResult {
    let tx = &observers.transcripts;
    let waiting = async {
        while tx.receiver_count() == 0 {
            tokio::task::yield_now().await;
        }
        let _ = tx.send("another-unit".into());
        while !tx.is_empty() {
            tokio::task::yield_now().await;
        }
    };
    let mut reply = std::pin::pin!(reply);
    match race(&mut reply, waiting).await {
        Left(result) => result,
        Right(()) => {
            change().map_err(|e| error("internal", e.to_string()))?;
            reply.await
        }
    }
}

#[tokio::test]
async fn outstanding_bridge_reply_delivers_complete_lines_without_an_observation_pass() -> TestResult
{
    let fixture = Fixture::new()?;
    let mut service = service(&fixture.0).await?;
    let session = "12345678-1234-4234-8234-123456789abc";
    let path = fixture.0.join("session.jsonl");
    let record = |id: &str| {
        json!({"type":"user","sessionId":session,"uuid":id,
        "timestamp":"2026-01-01T00:00:00Z","message":{"content":[{"type":"text","text":id}]}})
    };
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(&path)?;
    writeln!(file, "{}", record("first"))?;
    service
        .units
        .as_mut()
        .ok_or("context")?
        .read_adapters
        .insert("stub".into(), ReadAdapter::Claude);
    launch_with(&service, "planner", None, 71, |spec| {
        spec["launch"]["session_id"] = json!(session);
        spec["launch"]["env"]["HOME"] = json!(fixture.0);
    })
    .await?;
    let saved = units::snapshot(&service).await.map_err(failure)?;
    let unit = saved.units.first().ok_or("unit")?;
    let mut projection = projection(&service, unit).await.map_err(failure)?;
    projection.data["transcript"] = json!(path);
    observations::request(
        &service.writer,
        Request::Commit {
            projection: Box::new(projection),
            events: vec![],
            retain: None,
            reset: false,
        },
    )
    .await?;
    let observers = &service.units.as_ref().ok_or("context")?.observers;
    {
        let mut files = observers.files.lock().map_err(|_| "file lock")?;
        files.set_transcript(unit.launch_id.clone(), path);
        files.working.insert(unit.launch_id.clone());
        files.select(&[unit], 0, None);
    }
    let (mut caller, mut origin, mut destination) =
        delegated(&fixture.0, true, Default::default()).await?;
    let mut invocation = Invocation {
        command: CommandId::Transcript,
        arguments: serde_json::from_value(json!({"target":unit.id}))?,
        options: Default::default(),
    };
    let tail = dispatch(&service, &mut caller, &invocation, None, None)
        .await
        .map_err(failure)?;
    assert_eq!(tail.data["events"][0]["text"], "first");
    invocation.arguments.insert("follow".into(), json!(true));
    invocation
        .arguments
        .insert("after".into(), tail.data["cursor"].clone());

    let partial = during_wait(
        observers,
        dispatch(&service, &mut caller, &invocation, None, None),
        || {
            write!(file, "{}", record("second"))?;
            Ok(())
        },
    )
    .await
    .map_err(failure)?;
    assert_eq!(partial.data["follow_waited"], true);
    assert_eq!(partial.data["events"], json!([]));
    assert_ne!(partial.data["reset"], true);
    invocation
        .arguments
        .insert("after".into(), partial.data["cursor"].clone());

    let sender = local(service.uid, "origin", "parent-unit", "parent-launch")?;
    let request = ForwardRequest {
        invocation: invocation.clone(),
        body: None,
        request_key: request_key()?,
        scope: TargetScope {
            host: service.host.clone(),
            unit: Some(unit.id.clone()),
        },
        remaining: Duration::from_secs(5),
        policy_revision: 0,
    };
    let receive = async {
        let accepted = destination.receive_request().await?;
        let mut client = identity::verify_delegate(&accepted, &Default::default())?;
        let request = accepted.request();
        let reply = during_wait(
            observers,
            dispatch(
                &service,
                &mut client,
                &request.invocation,
                Some(request.request_key.clone()),
                None,
            ),
            || {
                writeln!(file)?;
                Ok(())
            },
        )
        .await
        .map_err(failure)?;
        destination
            .respond(
                &accepted,
                Message::Reply {
                    id: request.request_key.random.clone(),
                    exit: 0,
                    envelope: Envelope::success("transcript", &service.host, reply.data),
                    operation_id: None,
                },
            )
            .await?;
        TestResult::Ok(())
    };
    let (result, ()) = tokio::try_join!(
        async { TestResult::<Message>::Ok(origin.forward(request, &sender).await?) },
        receive
    )?;
    let Message::Reply { envelope, .. } = result else {
        return Err("missing transcript reply".into());
    };
    assert_eq!(envelope.data["follow_waited"], true);
    assert_eq!(envelope.data["events"].as_array().map(Vec::len), Some(1));
    assert_eq!(envelope.data["events"][0]["text"], "second");
    assert_ne!(envelope.data["reset"], true);

    invocation
        .arguments
        .insert("after".into(), envelope.data["cursor"].clone());
    let replaced = during_wait(
        observers,
        dispatch(&service, &mut caller, &invocation, None, None),
        || {
            file.set_len(0)?;
            writeln!(file, "{}", record("replacement"))?;
            Ok(())
        },
    )
    .await
    .map_err(failure)?;
    assert_eq!(replaced.data["reset"], true);
    assert_eq!(replaced.data["events"][0]["text"], "replacement");

    invocation
        .arguments
        .insert("after".into(), replaced.data["cursor"].clone());
    let refused = during_wait(
        observers,
        dispatch(&service, &mut caller, &invocation, None, None),
        || {
            destination.close();
            observers.transcripts.send(unit.id.clone())?;
            Ok(())
        },
    )
    .await;
    assert_eq!(
        refused.err().map(|e| e.code).as_deref(),
        Some("caller_unverified")
    );
    Ok(())
}
