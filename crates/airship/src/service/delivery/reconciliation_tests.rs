use super::*;
use crate::service::units::{
    completion_tests::begin,
    start_tests::{Fixture, TestResult, failure, service_at},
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
    case " $* " in
    *" capture-pane "*) echo airship-screen; cat screen ;;
    *" show-environment "*) printf 'AIRSHIP_LAUNCH=%s\n' "$launch" ;;
    esac ;;
*" capture-pane "*) cat screen ;;
*" load-buffer "*) cat > buffer ;;
*" paste-buffer "*) printf '❯ %s\n' "$(cat buffer)" > screen ;;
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
    service: Service,
    fixture: Fixture,
    unit: Unit,
    started: u64,
}

impl Conversation {
    async fn new() -> TestResult<Self> {
        let fixture = Fixture::new()?;
        let root = &fixture.0;
        let started = now();
        let mut service = service_at(root, "destination", Arc::new(Fixed(started))).await?;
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
            spec["launch"]["session_id"] = json!(SESSION);
        })
        .await?;
        fs::write(root.join("launch"), &unit.launch_id)?;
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
                launch: unit.launch_id,
                pane: "%1".into(),
                root: LaunchRoot::from_managed(&managed, service.uid, started),
            },
        )
        .await?;
        let unit = find_unit(&service, &unit.id).await.map_err(failure)?;
        Ok(Self {
            service,
            fixture,
            unit,
            started,
        })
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
                    unit: self.unit.id.clone(),
                    launch: Some(self.unit.launch_id.clone()),
                    conversation_revision: Some(self.unit.conversation_revision),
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
        poll_with_clock(&conversation.service, || at)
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
