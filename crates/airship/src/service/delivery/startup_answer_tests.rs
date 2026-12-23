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
    let closed = closes_before(start + answer_wait(step), || {
        let seen = answered(step, sent, screen(start.elapsed()).as_ref());
        std::future::ready(Ok(seen))
    })
    .await
    .map_err(|failure| failure.message)?;
    Ok((closed, start.elapsed()))
}

#[tokio::test(start_paused = true)]
async fn a_second_startup_dialog_confirms_the_first_answer() -> TestResult {
    let next = |at: Duration| dialog(if at.as_secs() < 1 { "first" } else { "second" });
    let (closed, took) = watch(&answer(true)?, KeySent::Yes, next).await?;
    assert!(closed);
    assert_eq!(took, Duration::from_secs(1));
    assert!(!watch(&answer(true)?, KeySent::Unknown, next).await?.0);
    assert!(!watch(&answer(false)?, KeySent::Yes, next).await?.0);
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
    assert!(!may_answer_again(&step, SENT_AT + took.as_secs()));
    tokio::time::advance(Duration::from_secs(2)).await;
    let later = SENT_AT + took.as_secs() + 2;
    assert!(!step.holds_queue(later));
    assert!(may_answer_again(&step, later));
    assert!(!may_answer_again(&answer(false)?, later));
    Ok(())
}
