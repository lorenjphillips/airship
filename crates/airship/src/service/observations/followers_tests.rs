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
    change: impl Future<Output = TestResult>,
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
            change.await.map_err(|e| error("internal", e.to_string()))?;
            reply.await
        }
    }
}

async fn publish_transcript(service: &Service, unit: &Unit, path: &Path) -> TestResult {
    let mut projection = projection(service, unit).await.map_err(failure)?;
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
    Ok(())
}

const SESSION: &str = "12345678-1234-4234-8234-123456789abc";

fn record(session: &str, id: &str) -> Value {
    json!({"type":"user","sessionId":session,"uuid":id,
    "timestamp":"2026-01-01T00:00:00Z","message":{"content":[{"type":"text","text":id}]}})
}

async fn open_chat(
    fixture: &Fixture,
    path: &Path,
    caller: &mut VerifiedCaller,
) -> TestResult<(Service, Invocation, std::fs::File)> {
    let mut service = service(&fixture.0).await?;
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(path)?;
    writeln!(file, "{}", record(SESSION, "first"))?;
    service
        .units
        .as_mut()
        .ok_or("context")?
        .read_adapters
        .insert("stub".into(), ReadAdapter::Claude);
    launch_with(&service, "planner", None, 71, |spec| {
        spec["launch"]["session_id"] = json!(SESSION);
        spec["launch"]["env"]["HOME"] = json!(fixture.0);
    })
    .await?;
    let saved = units::snapshot(&service).await.map_err(failure)?;
    let unit = saved.units.first().ok_or("unit")?;
    publish_transcript(&service, unit, path).await?;
    let observers = &service.units.as_ref().ok_or("context")?.observers;
    {
        let mut files = observers.files.lock().map_err(|_| "file lock")?;
        files.set_transcript(unit.launch_id.clone(), path.to_owned());
        files.working.insert(unit.launch_id.clone());
        files.select(&[unit], 0, None);
    }
    let mut invocation = Invocation {
        command: CommandId::Transcript,
        arguments: serde_json::from_value(json!({"target":unit.id}))?,
        options: Default::default(),
    };
    let tail = dispatch(&service, caller, &invocation, None, None)
        .await
        .map_err(failure)?;
    assert_eq!(tail.data["events"][0]["text"], "first");
    invocation.arguments.insert("follow".into(), json!(true));
    invocation
        .arguments
        .insert("after".into(), tail.data["cursor"].clone());
    Ok((service, invocation, file))
}

#[tokio::test]
async fn outstanding_bridge_reply_delivers_complete_lines_without_an_observation_pass() -> TestResult
{
    let fixture = Fixture::new()?;
    let (mut caller, mut origin, mut destination) =
        delegated(&fixture.0, true, Default::default()).await?;
    let path = fixture.0.join("session.jsonl");
    let (service, mut invocation, mut file) = open_chat(&fixture, &path, &mut caller).await?;
    let observers = &service.units.as_ref().ok_or("context")?.observers;
    let saved = units::snapshot(&service).await.map_err(failure)?;
    let unit = saved.units.first().ok_or("unit")?;
    let partial = during_wait(
        observers,
        dispatch(&service, &mut caller, &invocation, None, None),
        async {
            write!(file, "{}", record(SESSION, "second"))?;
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
            async {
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
        async {
            file.set_len(0)?;
            writeln!(file, "{}", record(SESSION, "replacement"))?;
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
        async {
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

#[tokio::test]
async fn outstanding_follow_resets_on_file_recreation_and_session_change() -> TestResult {
    let fixture = Fixture::new()?;
    let (mut caller, _origin, _destination) =
        delegated(&fixture.0, true, Default::default()).await?;
    let path = fixture.0.join("session.jsonl");
    let (service, mut invocation, _file) = open_chat(&fixture, &path, &mut caller).await?;
    let saved = units::snapshot(&service).await.map_err(failure)?;
    let unit = saved.units.first().ok_or("unit")?;
    let observers = &service.units.as_ref().ok_or("context")?.observers;
    let followers = observers
        .files
        .lock()
        .map_err(|_| "file lock")?
        .followers
        .clone();
    let missing = during_wait(
        observers,
        dispatch(&service, &mut caller, &invocation, None, None),
        async {
            std::fs::remove_file(&path)?;
            followers.notify(std::slice::from_ref(&path));
            Ok(())
        },
    )
    .await
    .map_err(failure)?;
    assert_eq!(missing.data["reason"], "transcript_missing");
    assert_eq!(missing.data["cursor"], invocation.arguments["after"]);
    assert_eq!(missing.data["events"], json!([]));

    invocation
        .arguments
        .insert("after".into(), missing.data["cursor"].clone());
    let recreated = during_wait(
        observers,
        dispatch(&service, &mut caller, &invocation, None, None),
        async {
            writeln!(
                std::fs::File::create(&path)?,
                "{}",
                record(SESSION, "recreated")
            )?;
            followers.notify(std::slice::from_ref(&path));
            Ok(())
        },
    )
    .await
    .map_err(failure)?;
    assert_eq!(recreated.data["follow_waited"], true);
    assert_eq!(recreated.data["reset"], true);
    assert_eq!(recreated.data["events"][0]["text"], "recreated");

    invocation
        .arguments
        .insert("after".into(), recreated.data["cursor"].clone());
    let next_session = "22345678-1234-4234-8234-123456789abc";
    let switched = during_wait(
        observers,
        dispatch(&service, &mut caller, &invocation, None, None),
        async {
            use airship_engine::units::{Request, SessionEvidence, request};
            let root = saved
                .launches
                .first()
                .and_then(|launch| launch.root.clone());
            let bind = Request::BindSession {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                revision: unit.revision,
                expected: unit.session_id.clone(),
                session: next_session.into(),
                runtime: unit.spec.runtime.clone(),
                pane: unit.pane.clone().ok_or("pane")?,
                root: root.ok_or("root")?,
                evidence: SessionEvidence::ClearingHook,
            };
            request(&service.writer, bind).await?;
            let current = units::snapshot(&service).await.map_err(failure)?;
            let path = fixture.0.join("next.jsonl");
            let event = record(next_session, "new session");
            writeln!(std::fs::File::create(&path)?, "{event}")?;
            publish_transcript(&service, current.units.first().ok_or("unit")?, &path).await?;
            observers.transcripts.send(unit.id.clone())?;
            Ok(())
        },
    )
    .await
    .map_err(failure)?;
    assert_eq!(switched.data["follow_waited"], true);
    assert_eq!(switched.data["launch_id"], unit.launch_id);
    assert_eq!(switched.data["session_id"], next_session);
    assert_eq!(
        switched.data["conversation_revision"],
        unit.conversation_revision + 1
    );
    assert_eq!(switched.data["reset"], true);
    assert_eq!(switched.data["events"].as_array().map(Vec::len), Some(1));
    assert_eq!(switched.data["events"][0]["text"], "new session");
    Ok(())
}

#[tokio::test]
async fn a_tool_start_reaches_a_waiting_follower_before_its_row_without_the_store() -> TestResult {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let fixture = Fixture::new()?;
    let (mut caller, _origin, _destination) =
        delegated(&fixture.0, true, Default::default()).await?;
    let path = fixture.0.join("session.jsonl");
    let (service, mut follow, mut file) = open_chat(&fixture, &path, &mut caller).await?;
    let observers = &service.units.as_ref().ok_or("context")?.observers;
    let saved = units::snapshot(&service).await.map_err(failure)?;
    let unit = saved.units.first().ok_or("unit")?;
    follow.options.insert("live".into(), json!(0));
    follow = crate::cli::validate_invocation(&follow).map_err(failure)?;
    let submitted = Arc::new(AtomicUsize::new(0));
    let count = submitted.clone();
    service.writer.on_submission(Box::new(move |_| {
        count.fetch_add(1, SeqCst);
        Ok(())
    }))?;
    let payload = |call: &str| json!({"session_id":SESSION,"tool_use_id":call,"tool_name":"Bash","tool_input":{"command":"printf fixture"}});
    let invocation = |runtime: &str, event: &str, call: &str| -> TestResult<Invocation> {
        Ok(Invocation {
            command: CommandId::Hook,
            arguments: serde_json::from_value(json!({"runtime":runtime,"event":event}))?,
            options: serde_json::from_value(json!({"stdin":payload(call)}))?,
        })
    };
    let send = async |mut caller: VerifiedCaller, invocation: Invocation| {
        let reply = dispatch(&service, &mut caller, &invocation, None, None).await;
        TestResult::Ok(reply.map_err(failure)?.data)
    };
    let own = || local(service.uid, &service.host, &unit.id, &unit.launch_id);
    let uid = service.uid;
    let refused = [
        (local(uid, "elsewhere", &unit.id, &unit.launch_id)?, "stub"),
        (
            local(uid, &service.host, "another", &unit.launch_id)?,
            "stub",
        ),
        (local(uid, &service.host, &unit.id, "another")?, "stub"),
        (own()?, "claude"),
    ];
    for (caller, runtime) in refused {
        let call = invocation(runtime, "PreToolUse", "refused")?;
        assert_eq!(send(caller, call).await?, Value::Null);
        assert_eq!(
            observers.live.view(&unit.launch_id, SESSION),
            json!({"tools":[],"revision":0})
        );
    }
    let start = async |call: &str| send(own()?, invocation("stub", "PreToolUse", call)?).await;
    let waiting = during_wait(
        observers,
        dispatch(&service, &mut caller, &follow, None, None),
        async {
            let before = submitted.load(SeqCst);
            assert_eq!(start("call-a").await?, Value::Null);
            assert_eq!(submitted.load(SeqCst), before);
            Ok(())
        },
    );
    let woken = crate::service::tests::with_frozen_time(waiting)
        .await?
        .map_err(failure)?;
    let live = &woken.data["live"];
    assert_eq!(woken.data["events"], json!([]));
    assert_eq!(woken.data["cursor"], follow.arguments["after"]);
    assert_eq!(live["tools"].as_array().map(Vec::len), Some(1));
    assert_eq!(live["tools"][0]["tool"]["title"], "printf fixture");

    let row = json!({"type":"assistant","sessionId":SESSION,"uuid":"row","message":{"content":[{"type":"tool_use","id":"call-a","name":"Bash","input":{}}]}});
    writeln!(file, "{row}")?;
    let revision = live["revision"].clone();
    follow.options.insert("live".into(), revision.clone());
    let landed = dispatch(&service, &mut caller, &follow, None, None)
        .await
        .map_err(failure)?;
    assert_eq!(landed.data["events"][0]["id"], live["tools"][0]["id"]);
    assert_eq!(landed.data["live"]["tools"], json!([]));
    assert_ne!(landed.data["live"]["revision"], revision);

    start("call-b").await?;
    follow.options.clear();
    follow.arguments = serde_json::from_value(json!({"target":unit.id,"tail":"1"}))?;
    let tail = dispatch(&service, &mut caller, &follow, None, None)
        .await
        .map_err(failure)?;
    assert_eq!(tail.data["live"]["tools"].as_array().map(Vec::len), Some(1));
    let before = tail.data["before"].clone();
    follow.arguments.insert("before".into(), before);
    let earlier = dispatch(&service, &mut caller, &follow, None, None)
        .await
        .map_err(failure)?;
    assert!(earlier.data.get("live").is_none());

    let open = || {
        let live = observers.live.view(&unit.launch_id, SESSION);
        live["tools"].as_array().map(Vec::len)
    };
    let compact = invocation("stub", "PreCompact", "")?;
    for (launch, left) in [("another", 1), (unit.launch_id.as_str(), 0)] {
        let mut caller = local(uid, &service.host, &unit.id, launch)?;
        hook(&service, &mut caller, &compact).await.ok();
        assert_eq!(open(), Some(left));
    }
    start("call-c").await?;
    observers.live.retain(&[unit.launch_id.as_str()].into());
    assert_eq!(open(), Some(1));
    let closed = airship_engine::units::Request::Transition {
        unit: unit.id.clone(),
        operation: unit.operation_id.clone(),
        phase: "closed".into(),
        diagnostic: None,
    };
    airship_engine::units::request(&service.writer, closed).await?;
    poll(&service).await.map_err(failure)?;
    assert_eq!(open(), Some(0));
    Ok(())
}
