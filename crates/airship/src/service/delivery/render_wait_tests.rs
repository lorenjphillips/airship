use super::{ErrorRecord, RenderProbe, error, wait_for_paste_render, wait_for_paste_render_paced};
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

fn wait(
    clock: &Cell<Instant>,
    limit: Duration,
    check: impl FnMut() -> Result<RenderProbe, ErrorRecord>,
) -> Result<(), ErrorRecord> {
    wait_for_paste_render_paced(
        limit,
        || clock.get(),
        |pause| clock.set(clock.get() + pause),
        check,
    )
}

#[test]
fn system_pacing_accepts_a_ready_render_and_expires_without_one() {
    assert!(wait_for_paste_render(Duration::from_secs(1), || Ok(RenderProbe::Ready)).is_ok());
    assert!(
        wait_for_paste_render(Duration::from_millis(5), || {
            Ok(RenderProbe::Pending("busy".into()))
        })
        .is_err()
    );
}

#[test]
fn render_check_cannot_accept_after_its_deadline() {
    let clock = Cell::new(Instant::now());
    assert!(
        wait(&clock, Duration::from_millis(1), || {
            clock.set(clock.get() + Duration::from_millis(2));
            Ok(RenderProbe::Ready)
        })
        .is_err()
    );
}

#[test]
fn one_torn_capture_and_busy_gate_can_recover() {
    let clock = Cell::new(Instant::now());
    let polls = Cell::new(0);
    assert!(
        wait(&clock, Duration::from_secs(1), || {
            polls.set(polls.get() + 1);
            Ok(match polls.get() {
                1 => RenderProbe::Mismatch("torn text".into()),
                2 => RenderProbe::Pending("busy".into()),
                _ => RenderProbe::Ready,
            })
        })
        .is_ok()
    );
    assert_eq!(polls.get(), 3);
}

#[test]
fn stable_edit_refuses_and_changing_mismatches_keep_the_fixed_deadline() -> Result<(), String> {
    let started = Instant::now();
    let clock = Cell::new(started);
    let polls = Cell::new(0);
    let failure = wait(&clock, Duration::from_secs(1), || {
        polls.set(polls.get() + 1);
        Ok(RenderProbe::Mismatch("edited text".into()))
    })
    .err()
    .ok_or("persistent edit accepted")?;
    assert!(failure.message.contains("mismatch persisted"));
    assert_eq!(clock.get() - started, Duration::from_millis(300));
    assert_eq!(polls.get(), 4);
    let started = clock.get();
    polls.set(0);
    let failure = wait(&clock, Duration::from_millis(350), || {
        polls.set(polls.get() + 1);
        Ok(RenderProbe::Mismatch(polls.get().to_string()))
    })
    .err()
    .ok_or("changing mismatch accepted")?;
    assert!(failure.message.contains("deadline expired"));
    assert_eq!(clock.get() - started, Duration::from_millis(350));
    assert_eq!(polls.get(), 5);
    Ok(())
}

#[test]
fn pending_render_advances_once_and_refusal_never_retries() {
    let clock = Cell::new(Instant::now());
    let polls = Cell::new(0);
    assert!(
        wait(&clock, Duration::from_secs(1), || {
            polls.set(polls.get() + 1);
            Ok(if polls.get() == 2 {
                RenderProbe::Ready
            } else {
                RenderProbe::Pending("busy".into())
            })
        })
        .is_ok()
    );
    assert_eq!(polls.get(), 2);
    polls.set(0);
    assert!(
        wait(&clock, Duration::from_secs(1), || {
            polls.set(polls.get() + 1);
            if polls.get() == 1 {
                Ok(RenderProbe::Pending("busy".into()))
            } else {
                Err(error("not_submitted", "input ownership changed"))
            }
        })
        .is_err()
    );
    assert_eq!(polls.get(), 2);
    polls.set(0);
    assert!(
        wait(&clock, Duration::ZERO, || {
            polls.set(polls.get() + 1);
            Ok(RenderProbe::Pending("busy".into()))
        })
        .is_err()
    );
    assert_eq!(polls.get(), 1);
}

#[test]
fn inspection_wait_rechecks_refusals_and_keeps_its_deadline() -> Result<(), String> {
    for reason in [
        "input ownership changed",
        "native source conflict",
        "native history acquired",
    ] {
        let clock = Cell::new(Instant::now());
        let polls = Cell::new(0);
        let failure = wait(&clock, Duration::from_secs(1), || {
            polls.set(polls.get() + 1);
            if polls.get() == 1 {
                Ok(RenderProbe::ObservationPending)
            } else {
                Err(error("not_submitted", reason))
            }
        })
        .err()
        .ok_or("inspection wait ignored refusal")?;
        assert_eq!(failure.message, reason);
        assert_eq!(polls.get(), 2);
    }
    let clock = Cell::new(Instant::now());
    let polls = Cell::new(0);
    let failure = wait(&clock, Duration::from_millis(120), || {
        polls.set(polls.get() + 1);
        Ok(RenderProbe::ObservationPending)
    })
    .err()
    .ok_or("inspection wait accepted unavailable evidence")?;
    assert!(failure.message.contains("deadline expired"));
    assert_eq!(polls.get(), 3);
    Ok(())
}
