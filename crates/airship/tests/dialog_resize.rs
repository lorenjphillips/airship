use crate::support::tmux::Tmux;
use airship_engine::{
    host::tmux::{Client, Socket},
    runtimes::claude::screen,
};
use airship_fake_runtime::{Runtime, Screen, render};
use std::time::{Duration, Instant};

fn tmux(server: &Tmux, arguments: &[&str]) -> Option<String> {
    let output = server.output(arguments).ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn settled(server: &Tmux, ready: impl Fn(&str) -> bool) -> Option<String> {
    let started = Instant::now();
    loop {
        let frame = tmux(server, &["capture-pane", "-p", "-t", "dialog"]).unwrap_or_default();
        if ready(&frame) {
            return Some(frame);
        }
        if started.elapsed() > crate::support::HANG_GUARD {
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_dialog_read_before_a_resize_is_still_answerable_after_it()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Tmux::new("dialog-resize")?;
    let rendered = fixture.root.join("frame");
    std::fs::write(
        &rendered,
        render(
            &Screen::Dialog {
                text: "Shell command\n  cargo test --workspace --all-targets --locked --no-fail-fast\nDo you want to proceed?".into(),
                options: vec![
                    "Yes, proceed".into(),
                    "No, and tell the agent what to do differently instead of running it".into(),
                ],
            },
            Runtime::Claude,
        ),
    )?;
    let script = format!("while :; do cat '{}'; sleep 0.1; done", rendered.display());
    if tmux(
        &fixture,
        &[
            "new-session",
            "-d",
            "-s",
            "dialog",
            "-x",
            "120",
            "-y",
            "30",
            &script,
        ],
    )
    .is_none()
    {
        return Ok(());
    }
    let wide =
        settled(&fixture, |frame| frame.contains("Esc to cancel")).ok_or("dialog was not drawn")?;
    let executable = std::env::split_paths(&std::env::var_os("PATH").ok_or("PATH")?)
        .map(|dir| dir.join("tmux"))
        .find(|path| path.is_file())
        .ok_or("tmux")?;
    let server = Client::new(
        executable,
        Socket::Path(fixture.socket()),
        Default::default(),
    )?
    .foreign();
    let pane = tmux(
        &fixture,
        &["display-message", "-p", "-t", "dialog", "#{pane_id}"],
    )
    .ok_or("pane")?;
    let capture = || server.capture_screen(pane.trim(), false);
    let seen = screen::detect(&capture()?, 1).ok_or("dialog was not detected")?;
    assert_eq!(seen.kind, "permission");
    assert_eq!(seen.options.len(), 2);
    tmux(
        &fixture,
        &["resize-window", "-t", "dialog", "-x", "46", "-y", "30"],
    )
    .ok_or("resize failed")?;
    let narrow = settled(&fixture, |frame| {
        frame.starts_with("dialog fingerprint")
            && frame.contains("Esc to cancel")
            && frame.lines().all(|line| line.chars().count() <= 46)
    })
    .ok_or("dialog was not redrawn")?;
    assert_ne!(narrow, wide);
    let ambiguous = screen::detect(&narrow, 2).ok_or("physical rows")?;
    assert!(ambiguous.options.is_empty());
    let narrow = capture()?;
    let redrawn = screen::detect(&narrow, 2).ok_or("redrawn dialog was not detected")?;
    assert_eq!(redrawn.text, seen.text);
    assert_eq!(redrawn.fingerprint, seen.fingerprint);
    assert_eq!(screen::dialog_key(&narrow, 1), Some("Enter"));
    assert_eq!(screen::dialog_key(&narrow, 2), Some("Down"));
    Ok(())
}
