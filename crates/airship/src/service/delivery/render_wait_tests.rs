use super::{RenderProbe, error, wait_for_paste_render};
use std::{cell::Cell, time::Duration};

#[test]
fn render_check_cannot_accept_after_its_deadline() {
    assert!(
        wait_for_paste_render(Duration::from_millis(1), || {
            std::thread::sleep(Duration::from_millis(2));
            Ok(RenderProbe::Ready)
        })
        .is_err()
    );
}

#[test]
fn one_torn_capture_and_busy_gate_can_recover() {
    let polls = Cell::new(0);
    assert!(
        wait_for_paste_render(Duration::from_secs(1), || {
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
    let started = std::time::Instant::now();
    let failure = wait_for_paste_render(Duration::from_secs(1), || {
        Ok(RenderProbe::Mismatch("edited text".into()))
    })
    .err()
    .ok_or("persistent edit accepted")?;
    assert!(failure.message.contains("mismatch persisted"));
    assert!(started.elapsed() >= Duration::from_millis(300));
    let polls = Cell::new(0);
    let failure = wait_for_paste_render(Duration::from_millis(350), || {
        polls.set(polls.get() + 1);
        Ok(RenderProbe::Mismatch(polls.get().to_string()))
    })
    .err()
    .ok_or("changing mismatch accepted")?;
    assert!(failure.message.contains("deadline expired"));
    assert!(polls.get() >= 4);
    Ok(())
}

#[test]
fn pending_render_advances_once_and_refusal_never_retries() {
    let polls = Cell::new(0);
    assert!(
        wait_for_paste_render(Duration::from_secs(1), || {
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
        wait_for_paste_render(Duration::from_secs(1), || {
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
        wait_for_paste_render(Duration::ZERO, || {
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
        let polls = Cell::new(0);
        let failure = wait_for_paste_render(Duration::from_secs(1), || {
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
    let polls = Cell::new(0);
    let failure = wait_for_paste_render(Duration::from_millis(120), || {
        polls.set(polls.get() + 1);
        Ok(RenderProbe::ObservationPending)
    })
    .err()
    .ok_or("inspection wait accepted unavailable evidence")?;
    assert!(failure.message.contains("deadline expired"));
    assert!(polls.get() >= 2);
    Ok(())
}
