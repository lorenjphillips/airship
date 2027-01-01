use super::{terminal::ScreenEvidence, *};
use airship_engine::host::{
    process::{NativeStartIdentity, ProcessIdentity},
    tmux::Pane,
};
use units::{
    completion_tests::{begin, launch_with},
    start_tests::{Fixture, TestResult, failure, local, request_key, service},
};

const SESSION: &str = "12345678-1234-4234-8234-123456789abc";

async fn runtime(fixture: &Fixture) -> TestResult<Service> {
    use airship_engine::host::tmux::{Client, Hosting, Socket};
    let mut service = service(&fixture.0).await?;
    let tmux = fixture.0.join("tmux");
    let context = service.units.as_mut().ok_or("context")?;
    context.launcher.server = Client::new(
        tmux.clone(),
        Socket::Path(fixture.0.join("private.sock")),
        Default::default(),
    )?
    .managed(Hosting::Unregistered);
    context
        .read_adapters
        .insert("stub".into(), airship_engine::runtimes::ReadAdapter::Claude);
    std::fs::write(
        &tmux,
        r#"#!/bin/sh
echo "$*" >> "$0.calls"
case "$*" in *show-environment*) echo AIRSHIP_LAUNCH=replaced; exit;; esac
read -r pane < "$0.pane"
echo "$pane"
case "$*" in *capture-pane*) echo airship-screen; echo '❯ draft';; esac
"#,
    )?;
    std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o700))?;
    Ok(service)
}

fn write_pane(fixture: &Fixture, unit: &Unit, id: u32, exit: Option<i32>) -> TestResult {
    let name = &unit.name;
    let launch = &unit.launch_id;
    let dead = u8::from(exit.is_some());
    let status = exit.map(|code| code.to_string()).unwrap_or_default();
    std::fs::write(
        fixture.0.join("tmux.pane"),
        format!("%{id}|900001|fixture|{dead}|{status}|{name}|main|{name}|{launch}|1|80|24\n"),
    )?;
    Ok(())
}

fn write_transcript(home: &Path) -> TestResult<PathBuf> {
    let projects = home.join(".claude/projects/fixture");
    std::fs::create_dir_all(&projects)?;
    let transcript = projects.join(format!("{SESSION}.jsonl"));
    let record = json!({"type":"assistant","sessionId":SESSION,"uuid":"first",
        "timestamp":"2026-01-01T00:00:00Z","message":{"content":[{"type":"text","text":"done"}],"stop_reason":"end_turn"}});
    std::fs::write(&transcript, format!("{record}\n"))?;
    Ok(transcript)
}

#[tokio::test(start_paused = true)]
async fn runner_hooks_and_files_wake_followers_without_screen_capture() -> TestResult {
    let fixture = Fixture::new()?;
    let service = runtime(&fixture).await?;
    let calls = fixture.0.join("tmux.calls");
    let home = fixture.0.canonicalize()?;
    let transcript = write_transcript(&home)?;
    let runner = begin(&service, "build", Some("owner"), |spec| {
        spec["launch"]["session_id"] = json!(SESSION);
        spec["launch"]["env"]["HOME"] = json!(home);
    })
    .await?;
    let process = NativeProcessInspector.inspect(std::process::id())?;
    let managed = ManagedRoot {
        process: process.identity.clone(),
        unit_id: runner.id.clone(),
        launch_id: runner.launch_id.clone(),
        restrictions: Default::default(),
        known_descendants: Vec::new(),
    };
    airship_engine::units::request(
        &service.writer,
        airship_engine::units::Request::Receipt {
            launch: runner.launch_id.clone(),
            pane: "%41".into(),
            root: storage::LaunchRoot::from_managed(&managed, process.gid, now()),
        },
    )
    .await?;
    let mut caller = identity::verify_local(
        PeerCredentials {
            uid: service.uid,
            gid: process.gid,
            pid: Some(process.identity.pid),
        },
        &NativeProcessInspector,
        &scope(&service.host, service.uid, &[managed]),
    )?;
    let observers = &service.units.as_ref().ok_or("context")?.observers;
    write_pane(&fixture, &runner, 41, None)?;
    let snapshot = units::snapshot(&service).await.map_err(failure)?;
    let live = snapshot.units.first().ok_or("unit")?;
    let mut notifications = observers.transcripts.subscribe();
    let invocation = Invocation {
        command: CommandId::Hook,
        arguments: serde_json::from_value(json!({"runtime":"stub","event":"UserPromptSubmit"}))?,
        options: serde_json::from_value(json!({"stdin":{"session_id":SESSION,"prompt":"run"}}))?,
    };
    hook(&service, &mut caller, &invocation)
        .await
        .map_err(failure)?;
    assert_eq!(notifications.try_recv()?, live.id);
    assert!(!calls.exists());
    poll(&service).await.map_err(failure)?;
    assert_eq!(notifications.try_recv()?, live.id);
    poll(&service).await.map_err(failure)?;
    let shown = observed_unit(&service, live).await.map_err(failure)?;
    assert_eq!(shown["activity"], "working");
    assert_eq!(shown["turn_active"], false);
    assert_eq!(shown["transcript"], json!(transcript));
    assert_eq!(shown["observation_complete"], true);
    assert_eq!(shown["last_message"], "done");
    assert_eq!(shown["since"], live.started);
    assert!(shown["blocked"].is_null());
    let changed = observers.transcript_change(&runner.launch_id);
    tokio::time::resume();
    let mut appended = std::fs::read(&transcript)?;
    appended.extend_from_slice(b"{}\n");
    std::fs::write(&transcript, appended)?;
    tokio::time::timeout(crate::service::tests::HANG_GUARD, changed).await?;
    tokio::time::pause();
    write_pane(&fixture, &runner, 41, Some(17))?;

    airship_engine::units::request(
        &service.writer,
        airship_engine::units::Request::Transition {
            unit: runner.id,
            operation: runner.operation_id,
            phase: "stopped".into(),
            diagnostic: None,
        },
    )
    .await?;
    tokio::time::advance(Duration::from_secs(2)).await;
    poll(&service).await.map_err(failure)?;
    let snapshot = units::snapshot(&service).await.map_err(failure)?;
    let stopped = snapshot.units.first().ok_or("unit")?;
    let shown = observed_unit(&service, stopped).await.map_err(failure)?;
    assert_eq!(shown["activity"], "stopped");
    assert_eq!(shown["exit"], 17);
    assert!(shown["finished"].is_number());
    poll(&service).await.map_err(failure)?;
    let before = std::fs::read_to_string(&calls)?;
    tokio::time::advance(Duration::from_secs(60)).await;
    poll(&service).await.map_err(failure)?;
    let log = std::fs::read_to_string(&calls)?;
    assert_eq!(log, before);
    assert!(!log.contains("capture-pane"));

    let chat = launch_with(&service, "chat", Some("owner"), 42, |spec| {
        spec["runner"] = Value::Null;
        spec["launch"]["env"]["HOME"] = json!(fixture.0);
    })
    .await?;
    write_pane(&fixture, &chat, 42, Some(0))?;
    poll(&service).await.map_err(failure)?;
    let snapshot = units::snapshot(&service).await.map_err(failure)?;
    let interactive = snapshot
        .units
        .iter()
        .find(|unit| unit.id == chat.id)
        .ok_or("chat")?;
    let shown = observed_unit(&service, interactive)
        .await
        .map_err(failure)?;
    assert_eq!(shown["exit"], 0);
    assert!(std::fs::read_to_string(&calls)?.contains("capture-pane"));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn runner_restart_needs_a_transcript_and_only_idle_waits_for_step_completion() -> TestResult {
    use airship_engine::{observations::policy::Request::Arm, units::steps};
    for mode in ["idle", "now"] {
        let fixture = Fixture::new()?;
        let service = runtime(&fixture).await?;
        let runner = launch_with(&service, "build", Some("owner"), 41, |spec| {
            spec["launch"]["session_id"] = json!(SESSION);
            spec["launch"]["env"]["HOME"] = json!(fixture.0);
        })
        .await?;
        write_pane(&fixture, &runner, 41, None)?;
        let caller = local(service.uid, &service.host, &runner.id, &runner.launch_id)?;
        let authorization = Authorization::for_caller(&caller, false, None)?;
        let intent = steps::Request::Begin {
            authorization: authorization.clone(),
            step: Box::new(serde_json::from_value(
                json!({"key":"agent","revision":0,"unit_id":runner.id,
                "launch_id":runner.launch_id,"runtime":"stub","session_id":SESSION,"phase":"intent"}),
            )?),
            again: false,
        };
        let step = steps::request(&service.writer, intent)
            .await?
            .ok_or("missing step")?;
        let transition = async |phase: &str, revision| {
            steps::request(
                &service.writer,
                steps::Request::Transition {
                    authorization: authorization.clone(),
                    unit: runner.id.clone(),
                    launch: runner.launch_id.clone(),
                    key: step.key.clone(),
                    revision,
                    phase: phase.into(),
                    result: (phase == "finished").then(|| json!({})),
                },
            )
            .await
        };
        let running = transition("running", step.revision)
            .await?
            .ok_or("missing step")?;
        let mut operator = session_cmds::service_caller(&service).map_err(failure)?;
        let set = Invocation {
            command: CommandId::Set,
            arguments: serde_json::from_value(
                json!({"target":"build","model":"fixture-model","apply":mode}),
            )?,
            options: Default::default(),
        };
        let key = request_key()?;
        policy::queue(&service, &mut operator, &set, Some(key.clone()))
            .await
            .map_err(failure)?;
        observations::request(
            &service.writer,
            Request::Policy(Arm {
                unit: runner.id.clone(),
                key: key.random,
            }),
        )
        .await?;
        poll(&service).await.map_err(failure)?;
        let admitted = async || {
            policy::pending(&service, &runner.id)
                .await
                .map(|pending| pending.and_then(|change| change.operation))
        };
        assert!(admitted().await.map_err(failure)?.is_none());
        write_transcript(&fixture.0)?;
        if mode == "idle" {
            request_input_observation(&service, &runner).map_err(failure)?;
            poll(&service).await.map_err(failure)?;
            assert!(admitted().await.map_err(failure)?.is_none());
            transition("finished", running.revision).await?;
        } else {
            let other = launch_with(&service, "other", None, 42, |spec| {
                spec["launch"]["env"]["AIRSHIP_ACCOUNT"] = json!("stub:other");
            })
            .await?;
            let blocked = &service.units.as_ref().ok_or("context")?.signing_out;
            blocked
                .lock()
                .map_err(|_| "account lock")?
                .insert("stub:default".into());
            request_input_observation(&service, &runner).map_err(failure)?;
            session_cmds::health(&service, true, false)
                .await
                .map_err(failure)?;
            assert!(admitted().await.map_err(failure)?.is_none());
            let state = session_cmds::state(&service, &other.id)
                .await
                .map_err(failure)?;
            assert!(state.exited_seen.is_some());
            blocked
                .lock()
                .map_err(|_| "account lock")?
                .remove("stub:default");
        }
        request_input_observation(&service, &runner).map_err(failure)?;
        let refused = poll(&service).await.err().map(|failure| failure.code);
        assert_eq!(refused.as_deref(), Some("busy"));
        let operation = admitted().await.map_err(failure)?.ok_or("no restart")?;
        let snapshot = units::snapshot(&service).await.map_err(failure)?;
        assert!(snapshot.jobs.iter().any(|job| job.operation == operation
            && job.command == "restart"
            && job.spec.model.as_deref() == Some("fixture-model")
            && job.spec.launch.resume_id.as_deref() == Some(SESSION)));
    }
    Ok(())
}

#[test]
fn native_binding_proof_requires_the_completed_revision_and_socket() {
    use airship_engine::host::tmux::Socket;
    let socket = Socket::Name("fixture".into());
    let mut panes = PaneEvidence {
        checked: std::time::Instant::now(),
        socket: socket.clone(),
        rows: Arc::new(vec![]),
        default_revision: Some(7),
    };
    assert!(panes.default_binding(&socket, Some(7)));
    assert!(!panes.default_binding(&socket, Some(8)));
    assert!(!panes.default_binding(&socket, None));
    assert!(!panes.default_binding(&Socket::Name("replacement".into()), Some(7)));
    panes.default_revision = None;
    assert!(!panes.default_binding(&socket, Some(7)));
}

#[test]
fn screen_reuse_requires_quiet_native_identity_and_geometry() {
    let pane = Pane {
        id: "%1".into(),
        pid: 42,
        command: "fixture".into(),
        dead: false,
        exit_status: None,
        session: "fixture".into(),
        window: "fixture".into(),
        unit: "fixture".into(),
        launch: "launch".into(),
        activity_at: Some(1000),
        width: 80,
        height: 24,
    };
    let process = ProcessIdentity {
        boot_id: "fixture-boot".into(),
        pid: 42,
        uid: 1000,
        start: NativeStartIdentity::LinuxTicks(1),
    };
    let mut evidence = ScreenEvidence {
        pane: pane.clone(),
        process: process.clone(),
        frame: "fixture".into(),
        captured: 1000,
    };
    assert!(!evidence.unchanged(&pane, &process, 1001));
    evidence.captured = 1001;
    assert!(evidence.unchanged(&pane, &process, 1031));
    assert!(!evidence.unchanged(&pane, &process, 999));
    let mut changed = pane.clone();
    changed.activity_at = Some(1001);
    assert!(!evidence.unchanged(&changed, &process, 1002));
    changed = pane.clone();
    changed.width = 120;
    assert!(!evidence.unchanged(&changed, &process, 1002));
    changed = pane.clone();
    changed.dead = true;
    assert!(!evidence.unchanged(&changed, &process, 1002));
    changed = pane.clone();
    changed.launch = "replacement".into();
    assert!(!evidence.unchanged(&changed, &process, 1002));
    let mut reused = process.clone();
    reused.start = NativeStartIdentity::LinuxTicks(2);
    assert!(!evidence.unchanged(&pane, &reused, 1002));
}
