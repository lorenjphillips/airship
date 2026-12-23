use super::*;
use airship_engine::{delivery::controls::Step, runtimes::Blocked};
use tokio::time::Instant;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SENT_AT: u64 = 1000;

fn answer(startup: bool) -> Result<Step, serde_json::Error> {
    serde_json::from_value(json!({
        "id":"k-1","operation":"op-1","kind":"dialog","fingerprint":"first","choice":1,
        "key":"Enter","position":1,"pane":"%1","confirmed":false,"created_at":SENT_AT,
        "startup_trust":startup,
        "fence":{"unit":"unit","launch":"launch","session":null,"revision":0,"unit_revision":1},
        "process":{"launch_id":"launch","unit_id":"unit","pid":42,"native_start":"ticks:7",
            "boot_id":"fixture","uid":1000,"gid":1000,"capabilities":null,"oneshot":false,
            "read_only":false,"created_at":1000},
    }))
}

fn dialog(fingerprint: &str) -> Option<Blocked> {
    Some(Blocked {
        source: "screen".into(),
        kind: "question".into(),
        text: "Continue?".into(),
        options: vec!["One".into(), "Two".into()],
        fingerprint: fingerprint.into(),
        since: 0,
    })
}

async fn watch(
    step: &Step,
    sent: KeySent,
    screen: impl Fn(Duration) -> Option<Blocked>,
) -> Result<(bool, Duration), String> {
    let start = Instant::now();
    let mut seen = None;
    let closed = closes_before(
        start + answer_wait(step),
        || std::future::ready(Ok(screen(start.elapsed()))),
        |blocked| answered(step, sent, blocked.as_ref(), &mut seen),
    )
    .await
    .map_err(|failure| failure.message)?;
    Ok((closed, start.elapsed()))
}

#[tokio::test(start_paused = true)]
async fn a_second_startup_dialog_confirms_the_first_answer() -> TestResult {
    let next = |at: Duration| dialog(if at.as_secs() < 1 { "first" } else { "second" });
    let (closed, took) = watch(&answer(true)?, KeySent::Yes, next).await?;
    assert!(closed);
    assert_eq!(took, Duration::from_millis(1100));
    assert!(!watch(&answer(true)?, KeySent::Unknown, next).await?.0);
    assert!(!watch(&answer(false)?, KeySent::Yes, next).await?.0);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn one_changed_frame_does_not_confirm_an_answer() -> TestResult {
    for torn in [None, dialog("torn")] {
        let redraw = |at: Duration| match at.as_millis() {
            1000 => torn.clone(),
            _ => dialog("first"),
        };
        assert!(!watch(&answer(true)?, KeySent::Yes, redraw).await?.0);
    }
    let changing = |at: Duration| dialog(&at.as_millis().to_string());
    assert!(!watch(&answer(true)?, KeySent::Yes, changing).await?.0);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_slow_start_is_confirmed_while_the_answer_still_holds_the_queue() -> TestResult {
    let step = answer(true)?;
    let slow = |at: Duration| (at.as_secs() < 6).then(|| dialog("first")).flatten();
    let (closed, took) = watch(&step, KeySent::Yes, slow).await?;
    assert!(closed);
    assert!(step.holds_queue(SENT_AT + took.as_secs()));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_dialog_that_never_clears_can_be_answered_again_once_the_hold_ends() -> TestResult {
    let step = answer(true)?;
    let (closed, took) = watch(&step, KeySent::Yes, |_| dialog("first")).await?;
    assert!(!closed);
    assert!(!step.answerable_again(SENT_AT + took.as_secs()));
    tokio::time::advance(Duration::from_secs(2)).await;
    let later = SENT_AT + took.as_secs() + 2;
    assert!(!step.holds_queue(later));
    assert!(step.answerable_again(later));
    assert!(!answer(false)?.answerable_again(later));
    Ok(())
}

const TERMINAL: &str = r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
case " $* " in
*" list-panes "*)
    echo "%1|$(cat pid)|fixture|0||planner|fixture|planner|$(cat launch)|1000|80|24"
    case " $* " in *" show-environment "*) echo "AIRSHIP_LAUNCH=$(cat launch)" ;; esac ;;
*" capture-pane "*) if [ -f torn ]; then cat torn; rm torn; else cat screen; fi ;;
*" send-keys "*)
    for key; do :; done
    echo "$key" >> keys
    case "$(tr '\n' ' ' < keys)" in
    "Down Down ") cp second screen ;;
    "Down Down Enter Enter ") echo "Ready" > screen ;;
    esac ;;
esac
"#;

#[tokio::test(start_paused = true)]
async fn a_resumed_session_takes_new_answers_after_lost_keys_and_torn_frames()
-> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use super::super::super::units::{completion_tests, start_tests};
    use airship_engine::{
        host::tmux::{Client, Hosting, Socket},
        operations::RequestKey,
        storage::{Clock, LaunchRoot},
        units as engine_units,
    };
    struct Earlier;
    impl Clock for Earlier {
        fn now(&self) -> u64 {
            now() - delivery::controls::STARTUP_HOLD - 1
        }
    }
    let fixture = start_tests::Fixture::new()?;
    let root = &fixture.0;
    let mut service = start_tests::service_at(root, "destination", Arc::new(Earlier)).await?;
    let menu = |selected: usize| {
        let pointer = |row| if row == selected { "❯" } else { " " };
        format!(
            "Which option should I use?\n{} 1. First plan\n{} 2. Second plan\nEnter to select · Esc to cancel\n",
            pointer(1),
            pointer(2)
        )
    };
    let terminal = root.join("tmux");
    for (name, text) in [
        ("tmux", TERMINAL.to_owned()),
        ("screen", menu(1)),
        ("second", menu(2)),
        ("pid", std::process::id().to_string()),
    ] {
        std::fs::write(root.join(name), text)?;
    }
    std::fs::set_permissions(
        &terminal,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )?;
    let context = service.units.as_mut().ok_or("units")?;
    context.launcher.server = Client::new(
        terminal,
        Socket::Path(root.join("tmux.sock")),
        Default::default(),
    )?
    .managed(Hosting::Unregistered);
    context
        .read_adapters
        .insert("stub".into(), ReadAdapter::Claude);
    let begun = completion_tests::begin(&service, "planner", None, |spec| {
        spec["launch"]["session_id"] = json!("resumed-session");
    })
    .await?;
    std::fs::write(root.join("launch"), &begun.launch_id)?;
    let managed = ManagedRoot {
        process: NativeProcessInspector
            .inspect_metadata(std::process::id())?
            .identity,
        unit_id: begun.id.clone(),
        launch_id: begun.launch_id.clone(),
        restrictions: Default::default(),
        known_descendants: Vec::new(),
    };
    let receipt = engine_units::Request::Receipt {
        launch: begun.launch_id.clone(),
        pane: "%1".into(),
        root: LaunchRoot::from_managed(&managed, service.uid, now()),
    };
    engine_units::request(&service.writer, receipt).await?;
    let unit = find_unit(&service, &begun.id)
        .await
        .map_err(start_tests::failure)?;
    assert_eq!(unit.session_id.as_deref(), Some("resumed-session"));
    let screen = std::fs::read_to_string(root.join("screen"))?;
    let fingerprint = airship_engine::runtimes::claude::screen::detect(&screen, 0)
        .ok_or("dialog")?
        .fingerprint;
    let caller = identity::verify_local(
        PeerCredentials {
            uid: service.uid,
            gid: service.uid,
            pid: Some(42),
        },
        &super::super::super::status_tests::Inspector(service.uid),
        &scope(&service.host, service.uid, &[]),
    )?;
    let authorization = airship_engine::operations::Authorization::for_caller(&caller, true, None)?;
    let mut projection = observations::projection(&service, &unit)
        .await
        .map_err(start_tests::failure)?;
    projection.data =
        json!({"observation":{"activity":"waiting","reason":"","draft":"","last_message":""}});
    airship_engine::observations::request(
        &service.writer,
        airship_engine::observations::Request::Commit {
            projection: Box::new(projection),
            events: Vec::new(),
            reset: false,
            retain: None,
        },
    )
    .await?;
    for (expected, keys) in [
        (Err("dialog_unconfirmed"), "Down\n"),
        (Err("dialog_unconfirmed"), "Down\nDown\nEnter\n"),
        (Ok("chosen"), "Down\nDown\nEnter\nEnter\n"),
        (Ok("chosen"), "Down\nDown\nEnter\nEnter\n"),
    ] {
        let answer = Request::Mutate(Box::new(Mutation {
            authorization: authorization.clone(),
            generation: service.generation.clone(),
            key: RequestKey::generate(now())?,
            dry_run: false,
            answered_by: None,
            action: Action::Control {
                conversation_revision: None,
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                session: unit.session_id.clone(),
                kind: "dialog".into(),
                choice: Some(2),
                fingerprint: Some(fingerprint.clone()),
            },
        }));
        let Reply::Accepted { operation, .. } = delivery::request(&service.writer, answer).await?
        else {
            return Err("answer was not admitted".into());
        };
        delivery::request(&service.writer, Request::Arm(operation.clone())).await?;
        if root.join("keys").exists() {
            std::fs::write(root.join("torn"), "Which option should I use?\n")?;
        }
        let result =
            run_control(&service, &operation, &unit, "dialog", Some(2), &fingerprint).await;
        let result = result.as_ref().map(|value| value["result"].as_str());
        assert_eq!(
            result.map_err(|failure| failure.code.as_str()),
            expected.map(Some),
            "{keys}"
        );
        assert_eq!(std::fs::read_to_string(root.join("keys"))?, keys);
    }
    Ok(())
}
