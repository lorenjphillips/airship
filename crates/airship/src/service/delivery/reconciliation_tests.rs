use super::*;
use crate::service::units::{
    completion_tests::begin,
    start_tests::{Fixture, TestResult, failure, request_key, service_at},
};
use airship_engine::{
    host::tmux::{Client, Hosting, Socket},
    operations::{Authorization, RequestKey},
    storage::{Clock, LaunchRoot},
    units as engine_units,
};
use std::{fs, os::unix::fs::PermissionsExt};

const SESSION: &str = "11111111-2222-4333-8444-555555555555";
const TEXT: &str = "Review the notes";
const DIALOG: &str = "Which option should I use?\n❯ 1. First plan\n  2. Second plan\nEnter to select · Esc to cancel\n";
const TERMINAL: &str = r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo call >> terminal-calls
case " $* " in
*" list-panes "*)
    launch=$(cat launch)
    printf '%%1|%s|fixture|0||probe|fixture|probe|%s|1000|80|24\n' "$(cat pid)" "$launch"
    if [ -f second ]; then
        printf '%%2|%s|fixture|0||second|fixture|second|%s|1000|80|24\n' "$(cat pid)" "$(cat second)"
    fi
    case " $* " in
    *" capture-pane "*) echo airship-screen; cat screen ;;
    *" show-environment "*) printf 'AIRSHIP_LAUNCH=%s\n' "$launch" ;;
    esac ;;
*" capture-pane "*) cat screen ;;
*" load-buffer "*) cat > buffer ;;
*" paste-buffer "*) echo paste >> pastes; printf '❯ %s\n' "$(cat buffer)" > screen ;;
*" send-keys "*)
    for key; do :; done
    [ "$key" = Enter ] && cmp -s buffer expected || exit 1
    cat buffer >> received
    printf '\n' >> received
    cat receipt >> history.jsonl
    printf '❯ \n' > screen ;;
*) exit 1 ;;
esac
"#;

struct Fixed(u64);

impl Clock for Fixed {
    fn now(&self) -> u64 {
        self.0
    }
}

struct Conversation {
    service: Arc<Service>,
    fixture: Fixture,
    unit: Unit,
    started: u64,
}

impl Conversation {
    async fn new() -> TestResult<Self> {
        Self::with_history(false).await
    }
    async fn with_history(history: bool) -> TestResult<Self> {
        let root = std::env::temp_dir().join(airship_engine::operations::random_hex(8)?);
        fs::create_dir(&root)?;
        let fixture = Fixture(root);
        let root = &fixture.0;
        let started = now();
        let mut service = service_at(root, "destination", Arc::new(Fixed(started))).await?;
        if history {
            service = launch_history::seed(service, started, root).await?;
        }
        let client = root.join("tmux");
        fs::write(&client, TERMINAL)?;
        fs::set_permissions(&client, fs::Permissions::from_mode(0o755))?;
        fs::write(root.join("pid"), std::process::id().to_string())?;
        fs::write(root.join("expected"), TEXT)?;
        fs::write(root.join("terminal-calls"), "")?;
        let transcript = root.join("history.jsonl");
        fs::write(&transcript, "")?;
        fs::write(
            root.join("receipt"),
            format!(
                "{}\n",
                json!({
                    "type":"user","sessionId":SESSION,"timestamp":started,"uuid":"synthetic-input",
                    "message":{"role":"user","content":TEXT}
                })
            ),
        )?;
        let context = service.units.as_mut().ok_or("units")?;
        context.launcher.server = Client::new(
            client,
            Socket::Path(root.join("tmux.sock")),
            Default::default(),
        )?
        .managed(Hosting::Unregistered);
        context
            .read_adapters
            .insert("stub".into(), ReadAdapter::Claude);
        let unit = begin(&service, "probe", None, |spec| {
            spec["launch"]["session_id"] = json!((!history).then_some(SESSION));
        })
        .await?;
        fs::write(root.join("launch"), &unit.launch_id)?;
        let managed = Self::receipt(&service, &unit, started).await?;
        let unit = find_unit(&service, &unit.id).await.map_err(failure)?;
        let unit = if history {
            let evidence = engine_units::SessionEvidence::StartingTranscript {
                path: transcript.display().to_string(),
                device: 1,
                inode: 2,
            };
            let root = LaunchRoot::from_managed(&managed, service.uid, started);
            observations::bind_session(&service, &unit, SESSION, root, evidence)
                .await
                .map_err(failure)?;
            find_unit(&service, &unit.id).await.map_err(failure)?
        } else {
            unit
        };
        Ok(Self {
            service: Arc::new(service),
            fixture,
            unit,
            started,
        })
    }

    async fn receipt(service: &Service, unit: &Unit, started: u64) -> TestResult<ManagedRoot> {
        let managed = ManagedRoot {
            process: NativeProcessInspector
                .inspect_metadata(std::process::id())?
                .identity,
            unit_id: unit.id.clone(),
            launch_id: unit.launch_id.clone(),
            restrictions: Default::default(),
            known_descendants: Vec::new(),
        };
        engine_units::request(
            &service.writer,
            engine_units::Request::Receipt {
                launch: unit.launch_id.clone(),
                pane: if unit.name == "second" { "%2" } else { "%1" }.into(),
                root: LaunchRoot::from_managed(&managed, service.uid, started),
            },
        )
        .await?;
        Ok(managed)
    }

    async fn observe(&self, screen: &str, complete: bool) -> TestResult {
        let root = &self.fixture.0;
        fs::write(root.join("screen"), screen)?;
        let mut projection = observations::projection(&self.service, &self.unit)
            .await
            .map_err(failure)?;
        let blocked = airship_engine::runtimes::claude::screen::detect(screen, self.started as i64);
        projection.data = json!({
            "complete":complete,
            "observation":{"activity":"idle","since":self.started,"blocked":blocked,
                "session_id":SESSION,"transcript":root.join("history.jsonl"),"reason":"",
                "draft":"","last_message":"","turn_active":false}
        });
        airship_engine::observations::request(
            &self.service.writer,
            airship_engine::observations::Request::Commit {
                projection: Box::new(projection),
                events: Vec::new(),
                reset: false,
                retain: None,
            },
        )
        .await?;
        Ok(())
    }

    async fn enqueue(&self) -> TestResult {
        self.enqueue_for(&self.unit).await
    }

    async fn enqueue_for(&self, unit: &Unit) -> TestResult {
        let service = &self.service;
        let caller = identity::verify_local(
            PeerCredentials {
                uid: service.uid,
                gid: service.uid,
                pid: Some(42),
            },
            &crate::service::status_tests::Inspector(service.uid),
            &scope(&service.host, service.uid, &[]),
        )?;
        let reply = request(
            service,
            Request::Mutate(Box::new(Mutation {
                authorization: Authorization::for_caller(&caller, true, None)?,
                generation: service.generation.clone(),
                key: RequestKey::generate(self.started)?,
                dry_run: false,
                answered_by: None,
                action: Action::Send {
                    unit: unit.id.clone(),
                    launch: Some(unit.launch_id.clone()),
                    conversation_revision: Some(unit.conversation_revision),
                    text: TEXT.into(),
                    draft: false,
                    attachments: vec![],
                },
            })),
        )
        .await
        .map_err(failure)?;
        let Reply::Accepted { operation, .. } = reply else {
            return Err("message was not admitted".into());
        };
        request(service, Request::Arm(operation))
            .await
            .map_err(failure)?;
        Ok(())
    }

    async fn tick(&self) -> TestResult {
        poll(&self.service).await.map_err(failure)?;
        Ok(())
    }

    async fn shown_at(&self, at: u64) -> TestResult<Value> {
        Ok(
            observations::unit_with_queue_at(&self.service, &self.unit, at)
                .await
                .map_err(failure)?,
        )
    }

    fn terminal_calls(&self) -> TestResult<usize> {
        Ok(fs::read_to_string(self.fixture.0.join("terminal-calls"))?
            .lines()
            .count())
    }

    async fn delivered_once(&self) -> TestResult {
        self.tick().await?;
        self.tick().await?;
        let shown = self.shown_at(self.started + 60).await?;
        let message = &shown["queue"]["messages"][0];
        assert_eq!(message["status"], "delivered", "{shown}");
        assert!(message["native_event_id"].is_string(), "{shown}");
        assert!(message["error"].is_null(), "{shown}");
        assert!(shown["queue"]["waiting"].is_null(), "{shown}");
        let operation = message["operation"].as_str().ok_or("missing operation")?;
        let receipt = run_job(&self.service, operation).await.map_err(failure)?;
        assert_eq!(receipt["delivery"], "confirmed");
        assert_eq!(receipt["message_id"], message["id"]);
        assert_eq!(receipt["native_event_id"], message["native_event_id"]);
        assert_eq!(receipt["submitted_at"], self.started);
        assert_eq!(
            fs::read_to_string(self.fixture.0.join("received"))?,
            format!("{TEXT}\n")
        );
        Ok(())
    }
}

#[path = "launch_history_tests.rs"]
mod launch_history;

#[tokio::test(start_paused = true)]
async fn disconnected_send_recovers_only_after_the_same_request_is_acknowledged() -> TestResult {
    for draft in [false, true] {
        let conversation = Conversation::new().await?;
        conversation.observe("❯ \n", true).await?;
        let service = &conversation.service;
        let root = &conversation.fixture.0;
        let process = NativeProcessInspector.inspect(std::process::id())?;
        let invocation = Invocation {
            command: CommandId::Send,
            arguments: serde_json::Map::from_iter([
                ("target".into(), json!(conversation.unit.name)),
                ("text".into(), json!(TEXT)),
                ("draft".into(), json!(draft)),
            ]),
            options: Default::default(),
        };
        let key = request_key()?;
        let send = async |invocation: &Invocation| {
            let mut caller = identity::verify_local(
                PeerCredentials {
                    uid: service.uid,
                    gid: process.gid,
                    pid: Some(process.identity.pid),
                },
                &NativeProcessInspector,
                &scope(
                    &service.host,
                    service.uid,
                    &service.current_roots(&[process.identity.pid]).await?,
                ),
            )
            .map_err(|failure| error(failure.code(), failure.to_string()))?;
            crate::service::dispatch(service, &mut caller, invocation, Some(key.clone()), None)
                .await
        };
        let first = send(&invocation).await.map_err(failure)?;
        let operation = first.data["operation_id"].clone();
        let message = first.data["message_id"].clone();
        let (mut server, client) = std::os::unix::net::UnixStream::pair()?;
        server.set_nonblocking(true)?;
        drop(client);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            match std::io::Read::read(&mut server, &mut [0]) {
                Ok(count) => {
                    assert_eq!(count, 0, "expected EOF from disconnected client");
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "expected EOF within 3 seconds of disconnecting the client"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(e.into()),
            }
        }
        let mut server = UnixStream::from_std(server)?;
        assert!(
            finish(
                service,
                Ok(first),
                "lost".into(),
                "send",
                &mut ReplySink::Local(&mut server)
            )
            .await
            .is_err()
        );
        conversation.tick().await?;
        assert!(!root.join("buffer").exists());
        let mut changed = invocation.clone();
        changed.arguments.insert("text".into(), json!("different"));
        let conflict = send(&changed).await.err().ok_or("changed send accepted")?;
        assert_eq!(conflict.code, "idempotency_conflict", "{conflict:?}");
        for retry in 0..2 {
            let reply = send(&invocation).await.map_err(failure)?;
            if retry == 0 {
                assert!(!root.join("buffer").exists());
            }
            let (mut server, mut client) = UnixStream::pair()?;
            finish(
                service,
                Ok(reply),
                "retry".into(),
                "send",
                &mut ReplySink::Local(&mut server),
            )
            .await?;
            let Message::Accepted { operation_id, .. } = wire::receive(&mut client).await? else {
                return Err("missing acceptance".into());
            };
            assert_eq!(operation_id.as_str(), operation);
            let Message::Reply { envelope, .. } = wire::receive(&mut client).await? else {
                return Err("missing receipt".into());
            };
            assert!(envelope.ok, "{envelope:?}");
            assert_eq!(envelope.data["message_id"], message);
            assert_eq!(
                envelope.data["delivery"],
                if draft { "drafted" } else { "confirmed" }
            );
        }
        assert_eq!(fs::read_to_string(root.join("pastes"))?.lines().count(), 1);
        if draft {
            assert!(!root.join("received").exists());
        } else {
            conversation.delivered_once().await?;
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_idle_pending_message_reports_a_stall_at_sixty_seconds_then_recovers() -> TestResult {
    let conversation = Conversation::new().await?;
    conversation.observe("❯ \n", false).await?;
    conversation.enqueue().await?;
    conversation.tick().await?;
    let mut at = conversation.started;
    let mut after = async |seconds| -> TestResult<Value> {
        tokio::time::advance(Duration::from_secs(seconds)).await;
        at += seconds;
        let pending = work_units(&conversation.service).await.map_err(failure)?;
        poll_units(&conversation.service, &pending, || at)
            .await
            .map_err(failure)?;
        let mut shown = conversation.shown_at(at).await?;
        let queue = shown["queue"].take();
        assert_eq!(queue["messages"][0]["status"], "pending");
        assert!(!conversation.fixture.0.join("buffer").exists());
        Ok(queue)
    };
    let ready = after(59).await?;
    assert_eq!(ready["waiting"]["code"], "ready");
    assert_eq!(ready["waiting"]["fault"], false);
    assert!(ready["messages"][0]["error"].is_null());

    let stalled = after(1).await?;
    assert_eq!(stalled["waiting"]["code"], "stalled");
    assert_eq!(stalled["waiting"]["fault"], true);
    let error = &stalled["messages"][0]["error"];
    assert_eq!(error["code"], "delivery_stalled");
    let cause = error["message"].as_str().ok_or("missing cause")?;
    assert!(cause.contains("incomplete"));

    conversation
        .observe("private screen contents\n", true)
        .await?;
    let changed = after(1).await?;
    let error = &changed["messages"][0]["error"];
    assert_eq!(error["code"], "delivery_stalled");
    assert_eq!(changed["waiting"]["text"], error["message"]);
    let cause = error["message"].as_str().ok_or("missing cause")?;
    assert!(cause.contains("input box"));
    let hint = error["hint"].as_str().ok_or("missing hint")?;
    assert!(hint.contains("airship peek"));
    assert!(!error.to_string().contains("private"));
    assert!(!error.to_string().contains(TEXT));
    assert_eq!(after(1).await?["revision"], changed["revision"]);
    conversation.observe("❯ \n", true).await?;
    tokio::time::advance(RETRY_FLOOR).await;
    conversation.delivered_once().await
}

#[tokio::test(start_paused = true)]
async fn an_unchanged_dialog_bounds_retries_and_a_closed_dialog_releases_the_message() -> TestResult
{
    let conversation = Conversation::new().await?;
    conversation.observe(DIALOG, true).await?;
    conversation.tick().await?;
    assert_eq!(conversation.terminal_calls()?, 0);
    conversation.enqueue().await?;
    conversation.tick().await?;
    assert_eq!(conversation.terminal_calls()?, 1);
    for ticks in 1..=14 {
        tokio::time::advance(Duration::from_millis(250)).await;
        conversation.tick().await?;
        let shown = conversation.shown_at(conversation.started).await?;
        assert_eq!(shown["queue"]["waiting"]["code"], "dialog_open", "{shown}");
        assert_eq!(
            shown["queue"]["messages"][0]["status"], "pending",
            "{shown}"
        );
        assert_eq!(conversation.terminal_calls()?, 1 + ticks / 4);
        assert!(!conversation.fixture.0.join("received").exists());
    }
    conversation.observe("❯ \n", true).await?;
    conversation.delivered_once().await
}

#[tokio::test(start_paused = true)]
async fn closed_queue_allows_idle_ticks_without_rechecking_delivery() -> TestResult {
    let conversation = Conversation::new().await?;
    conversation.enqueue().await?;
    let service = &conversation.service;
    units::completion_tests::transition(service, &conversation.unit, "closed").await?;
    let saved = queue(service, &conversation.unit.id)
        .await
        .map_err(failure)?;
    assert_eq!(saved.messages[0].status, "pending");
    let reads = Arc::new(std::sync::Mutex::new(Vec::new()));
    let probe = reads.clone();
    let start = tokio::time::Instant::now();
    service.writer.on_submission(Box::new(move |request| {
        if matches!(request, DbRequest::Delivery(_)) {
            probe
                .lock()
                .map_err(|_| storage::Error::Closed)?
                .push(start.elapsed());
        }
        Ok(())
    }))?;
    let mut passes = Vec::new();
    let tick = Duration::from_millis(250);
    lifecycle::background_loop(service, service.stop.subscribe(), tick, || {
        passes.push(start.elapsed());
        if start.elapsed() >= Duration::from_secs(10) {
            service.stop.send_replace(true);
        }
        std::future::ready(Ok(false))
    })
    .await;
    service.jobs.drain().await;
    assert_eq!(
        passes.iter().filter(|at| at.as_secs() < 10).count(),
        10,
        "{passes:?}"
    );
    assert!(
        passes.windows(2).all(|pair| pair[1] - pair[0] == tick * 4),
        "{passes:?}"
    );
    let reads = reads.lock().map_err(|_| "missing read log")?;
    assert_eq!(*reads, [tick]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_launch_receipt_during_idle_releases_queued_input_within_one_tick() -> TestResult {
    release_queued_input(true).await
}

#[tokio::test(start_paused = true)]
async fn observation_readiness_releases_queued_input_within_one_tick() -> TestResult {
    release_queued_input(false).await
}

async fn release_queued_input(stopped: bool) -> TestResult {
    let conversation = Conversation::new().await?;
    conversation
        .observe(if stopped { "❯ \n" } else { DIALOG }, true)
        .await?;
    conversation.enqueue().await?;
    let service = &conversation.service;
    if stopped {
        units::completion_tests::transition(service, &conversation.unit, "stopped").await?;
    }
    let tick = Duration::from_millis(250);
    let start = tokio::time::Instant::now();
    let idle = tokio::sync::Notify::new();
    let mut passes = Vec::new();
    let worker = lifecycle::background_loop(service, service.stop.subscribe(), tick, || {
        passes.push(start.elapsed());
        if passes.len() == 2 {
            idle.notify_one();
        } else if passes.len() == 3 {
            service.stop.send_replace(true);
        }
        std::future::ready(Ok(false))
    });
    let restart = async {
        idle.notified().await;
        tokio::time::sleep(tick / 2).await;
        let live = start.elapsed();
        let mut changes = service.writer.work_changes();
        let mut publish = std::pin::pin!(async {
            if stopped {
                Conversation::receipt(service, &conversation.unit, conversation.started).await?;
            } else {
                conversation.observe("❯ \n", true).await?;
            }
            changes.changed().await?;
            TestResult::Ok(live)
        });
        for _ in 0..100_000 {
            if let Left(result) = race(&mut publish, tokio::task::yield_now()).await {
                return result;
            }
        }
        Err("readiness change was not published".into())
    };
    let ((), live) = tokio::join!(worker, restart);
    let delivered = start.elapsed();
    service.jobs.drain().await;
    let live = live?;
    assert!(
        passes[1] < live && passes[2] >= live && delivered - live <= tick,
        "{passes:?} {live:?} {delivered:?}"
    );
    assert_eq!(
        fs::read_to_string(conversation.fixture.0.join("received"))?,
        format!("{TEXT}\n")
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_held_dialog_retries_at_its_deadline_without_writes() -> TestResult {
    check_dialog_retries(Duration::from_millis(400), Duration::ZERO).await?;
    check_dialog_retries(Duration::from_millis(250), Duration::from_millis(50)).await
}

async fn check_dialog_retries(tick: Duration, work: Duration) -> TestResult {
    let conversation = Conversation::new().await?;
    conversation.observe(DIALOG, true).await?;
    conversation.enqueue().await?;
    let service = &conversation.service;
    let start = tokio::time::Instant::now();
    let mut passes = Vec::new();
    lifecycle::background_loop(service, service.stop.subscribe(), tick, || {
        assert_eq!(conversation.terminal_calls().ok(), Some(passes.len()));
        passes.push(start.elapsed());
        let first = passes.len() == 1;
        if passes.len() == 4 {
            assert!(fs::write(conversation.fixture.0.join("launch"), "gone").is_ok());
        } else if passes.len() == 5 {
            service.stop.send_replace(true);
        }
        async move {
            if first && !work.is_zero() {
                tokio::time::sleep(work).await;
            }
            Ok(false)
        }
    })
    .await;
    service.jobs.drain().await;
    let retry = tick + work + RETRY_FLOOR;
    let expired = retry + RETRY_FLOOR * 2;
    assert_eq!(
        passes,
        [
            tick,
            retry,
            retry + RETRY_FLOOR,
            expired,
            expired + tick * 4
        ]
    );
    assert_eq!(conversation.terminal_calls()?, passes.len());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_hold_that_expires_during_another_attempt_retries_at_the_floor() -> TestResult {
    let conversation = Conversation::new().await?;
    let service = &conversation.service;
    conversation.observe(DIALOG, true).await?;
    conversation.enqueue().await?;
    let second = begin(service, "second", None, |_| {}).await?;
    fs::write(conversation.fixture.0.join("second"), &second.launch_id)?;
    Conversation::receipt(service, &second, conversation.started).await?;
    conversation.enqueue_for(&second).await?;
    let saved = units::snapshot(service).await.map_err(failure)?;
    let [first, last] = saved.units.as_slice() else {
        return Err("missing pair".into());
    };
    let ms = Duration::from_millis;
    flush(service, last).await.map_err(failure)?;
    tokio::time::advance(ms(100)).await;
    flush(service, first).await.map_err(failure)?;
    assert_eq!(conversation.terminal_calls()?, 2);
    let start = tokio::time::Instant::now();
    tokio::time::advance(ms(650)).await;
    let checking = Arc::new(tokio::sync::Notify::new());
    let notify = checking.clone();
    let id = last.id.clone();
    service.writer.on_submission(Box::new(move |request| {
        if matches!(request, DbRequest::Delivery(Request::Queue(unit)) if unit == &id) {
            notify.notify_one();
        }
        Ok(())
    }))?;
    let gate = service.units.as_ref().ok_or("units")?.gate.lock().await;
    let slow = async {
        checking.notified().await;
        tokio::time::advance(ms(200)).await;
        drop(gate);
    };
    let mut passes = Vec::new();
    let worker = lifecycle::background_loop(service, service.stop.subscribe(), ms(250), || {
        passes.push((start.elapsed(), conversation.terminal_calls().ok()));
        if passes.len() == 3 {
            service.stop.send_replace(true);
        }
        std::future::ready(Ok(false))
    });
    tokio::join!(worker, slow);
    service.jobs.drain().await;
    assert_eq!(
        passes,
        [(ms(900), Some(2)), (ms(1350), Some(3)), (ms(2100), Some(4))]
    );
    assert_eq!(conversation.terminal_calls()?, 5);
    Ok(())
}

async fn working_update(conversation: &Conversation, index: u32) -> TestResult {
    use airship_engine::{observations as store, runtimes::TranscriptEvent};
    let service = &conversation.service;
    let mut projection = observations::projection(service, &conversation.unit)
        .await
        .map_err(failure)?;
    projection.data["observation"]["activity"] = json!("working");
    projection.data["observation"]["turn_active"] = json!(true);
    projection.data["observation"]["last_message"] = json!(format!("progress {index}"));
    projection.data["usage"] = json!({"observed_at":conversation.started + u64::from(index),"windows":[{"id":"hour","used":index}]});
    let event = TranscriptEvent {
        id: format!("event-{index}"),
        ts: f64::from(index),
        kind: "assistant".into(),
        text: format!("progress {index}"),
        truncated: false,
        model: None,
        tool: None,
        attachments: None,
    };
    store::request(
        &service.writer,
        store::Request::Commit {
            projection: Box::new(projection),
            events: vec![event],
            reset: false,
            retain: None,
        },
    )
    .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn unrelated_observations_leave_working_units_at_idle_cadence() -> TestResult {
    for queued in [false, true] {
        let conversation = Conversation::new().await?;
        conversation.observe("Working…", true).await?;
        working_update(&conversation, 0).await?;
        if queued {
            conversation.enqueue().await?;
        }
        let service = &conversation.service;
        let tick = Duration::from_millis(250);
        let start = tokio::time::Instant::now();
        let mut passes = Vec::new();
        let mut writes = 0;
        lifecycle::background_loop(service, service.stop.subscribe(), tick, || {
            let offset = writes;
            let measure = start.elapsed() < Duration::from_secs(10);
            if measure {
                passes.push(start.elapsed());
                if !queued {
                    writes += 4;
                }
            } else {
                service.stop.send_replace(true);
            }
            let conversation = &conversation;
            async move {
                if measure && !queued {
                    for index in 1..=4 {
                        if index > 1 {
                            tokio::time::advance(tick).await;
                        }
                        let update = working_update(conversation, offset + index).await;
                        assert!(update.is_ok(), "{update:?}");
                    }
                }
                Ok(false)
            }
        })
        .await;
        service.jobs.drain().await;
        eprintln!("working queued={queued} observations={writes} in 10 seconds: {passes:?}");
        if queued {
            assert_eq!(
                passes,
                (0..10).map(|n| tick * (1 + 4 * n)).collect::<Vec<_>>()
            );
        } else {
            assert_eq!(passes, [1, 8, 15, 21, 28, 35].map(|n| tick * n));
        }
        assert_eq!(
            conversation.terminal_calls()?,
            if queued { passes.len() + 1 } else { 0 }
        );
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn blocked_delivery_cost_is_independent_of_closed_queues() -> TestResult {
    let mut baseline = None;
    for closed in [0, 300] {
        let conversation = Conversation::new().await?;
        let service = &conversation.service;
        conversation.observe(DIALOG, true).await?;
        conversation.enqueue().await?;
        if closed > 0 {
            let mut db = rusqlite::Connection::open(service.home.join("state/control.sqlite3"))?;
            let tx = db.transaction()?;
            tx.execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
                 INSERT INTO units SELECT 'old-'||i,'old-'||i,host,spec,'launch-'||i,NULL,NULL,
                 'closed',NULL,1,started,started,operation_id FROM n CROSS JOIN units WHERE id=?2",
                (i64::try_from(closed)?, &conversation.unit.id),
            )?;
            let count = tx.execute(
                "INSERT INTO delivery_queues SELECT u.id,q.revision,
                 json_set(q.payload,'$.unit',u.id,'$.messages[0].text',?1)
                 FROM units u CROSS JOIN delivery_queues q WHERE u.closed IS NOT NULL AND q.unit=?2",
                ("x".repeat(16384), &conversation.unit.id),
            )?;
            assert_eq!(count, closed);
            tx.commit()?;
        }
        let reads = Arc::new(std::sync::Mutex::new((0, 0)));
        let probe = reads.clone();
        let live = conversation.unit.id.clone();
        service.writer.on_submission(Box::new(move |request| {
            let mut counts = probe.lock().map_err(|_| storage::Error::Closed)?;
            match request {
                DbRequest::Delivery(Request::WorkUnits) => counts.0 += 1,
                DbRequest::Delivery(Request::Queue(id)) => {
                    assert_eq!(id, &live);
                    counts.1 += 1;
                }
                _ => {}
            }
            Ok(())
        }))?;
        let mut background = audit::Background::default();
        let start = std::time::Instant::now();
        for _ in 0..8 {
            background.delivery(service).await.map_err(failure)?;
            tokio::time::advance(Duration::from_millis(250)).await;
        }
        let counts = *reads.lock().map_err(|_| "missing read log")?;
        eprintln!(
            "closed={closed} elapsed={:?} lists={} queues={}",
            start.elapsed(),
            counts.0,
            counts.1
        );
        assert_eq!(counts.0, 1);
        assert!(counts.1 >= 2);
        assert_eq!(*baseline.get_or_insert(counts), counts);
    }
    Ok(())
}
