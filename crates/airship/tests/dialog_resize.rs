use airship_engine::runtimes::claude::screen;
use airship_fake_runtime::{Runtime, Screen, render};
use std::{
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn tmux(socket: &Path, arguments: &[&str]) -> Option<String> {
    let output = Command::new("tmux")
        .arg("-S")
        .arg(socket)
        .args(["-f", "/dev/null"])
        .args(arguments)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn settled(socket: &Path, ready: impl Fn(&str) -> bool) -> Option<String> {
    let started = Instant::now();
    loop {
        let frame = tmux(socket, &["capture-pane", "-p", "-t", "dialog"]).unwrap_or_default();
        if ready(&frame) {
            return Some(frame);
        }
        if started.elapsed() > Duration::from_secs(10) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_dialog_read_before_a_resize_is_still_answerable_after_it()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("as-dialog-resize-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root)?;
    let socket = root.join("tmux.sock");
    let rendered = root.join("frame");
    std::fs::write(
        &rendered,
        render(
            &Screen::Dialog {
                text: "Allow the synthetic agent to run the fixture build command in this workspace right now?".into(),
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
        &socket,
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
        let _ = std::fs::remove_dir_all(&root);
        return Ok(());
    }
    let outcome = (|| {
        let wide = settled(&socket, |frame| frame.contains("Esc to cancel"))
            .ok_or("dialog was not drawn")?;
        let seen = screen::detect(&wide, 1).ok_or("dialog was not detected")?;
        assert_eq!(seen.options.len(), 2);
        tmux(
            &socket,
            &["resize-window", "-t", "dialog", "-x", "46", "-y", "30"],
        )
        .ok_or("resize failed")?;
        let narrow = settled(&socket, |frame| {
            frame.starts_with("dialog fingerprint")
                && frame.contains("Esc to cancel")
                && frame.lines().all(|line| line.chars().count() <= 46)
        })
        .ok_or("dialog was not redrawn")?;
        assert_ne!(narrow, wide);
        let redrawn = screen::detect(&narrow, 2).ok_or("redrawn dialog was not detected")?;
        assert_ne!(redrawn.text, seen.text);
        assert_eq!(redrawn.fingerprint, seen.fingerprint);
        assert_eq!(screen::dialog_key(&narrow, 1), Some("Enter"));
        assert_eq!(screen::dialog_key(&narrow, 2), Some("Down"));
        Ok::<_, Box<dyn std::error::Error>>(())
    })();
    let _ = tmux(&socket, &["kill-server"]);
    let _ = std::fs::remove_dir_all(&root);
    outcome
}
