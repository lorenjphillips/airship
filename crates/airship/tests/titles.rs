use crate::support::Fixture;
use serde_json::Value;
use std::{
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant},
};

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn unit(fixture: &Fixture) -> Value {
    let queue = fixture.run(&["queue", "ls", "probe"]).unwrap_or_default();
    let mut row = fixture.run(&["show", "probe"]).unwrap_or_default()["data"]["unit"].clone();
    row["queue"]["messages"] = queue["data"]["messages"].clone();
    row
}

fn wait(fixture: &Fixture, what: &str, done: impl Fn(&Value) -> bool) -> Outcome<Value> {
    let start = Instant::now();
    loop {
        let row = unit(fixture);
        if done(&row) {
            return Ok(row);
        }
        if start.elapsed() > crate::support::HANG_GUARD {
            return Err(format!("{what}: {row}").into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn start(fixture: &Fixture, runtime: &str, first: &[&str]) -> Outcome {
    let work = fixture.root.join("work");
    let mut arguments = vec!["start", "probe", "--host", "local", "--runtime", runtime];
    arguments.extend(["--cwd", work.to_str().ok_or("path")?]);
    arguments.extend(first);
    let started = fixture.run(&arguments).ok_or("start")?;
    assert_eq!(started["ok"], true, "{started}");
    Ok(())
}

fn title(fixture: &Fixture, row: &Value, text: &[&str], session: &str) -> Outcome<Value> {
    let revision = row["conversation_revision"].to_string();
    let mut arguments = vec!["title", "probe"];
    arguments.extend(text);
    arguments.extend(["--launch-id", row["launch_id"].as_str().ok_or("launch")?]);
    arguments.extend(["--conversation-revision", &revision]);
    arguments.extend(["--expected-session", session]);
    Ok(fixture.run(&arguments).ok_or("title")?)
}

#[test]
fn a_turn_in_flight_never_blocks_a_rename() -> Outcome {
    let fixture = Fixture::start("title-turn", "250")?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    start(&fixture, "stub", &["--idle"])?;
    let idle = wait(&fixture, "ready", |row| {
        row["activity"] == "idle" && row["observation_complete"] == true
    })?;
    let session = idle["session_id"].as_str().ok_or("session")?;
    let turn = "@busy 3\n@reply Synthetic completion";
    let sent = fixture
        .run(&["send", "probe", "--text", turn, "--queue"])
        .ok_or("send")?;
    assert_eq!(sent["ok"], true, "{sent}");
    let renamed = title(&fixture, &idle, &["Named while delivering"], session)?;
    assert_eq!(renamed["ok"], true, "{renamed}");
    let working = wait(&fixture, "working", |row| row["activity"] == "working")?;
    assert_eq!(working["title"], "Named while delivering");
    let listed = || -> Outcome<Value> {
        let reply = fixture.run(&["ls"]).ok_or("ls")?;
        Ok(reply["data"]["units"][0]["title"].clone())
    };
    assert_eq!(listed()?, working["title"]);
    let renamed = title(&fixture, &working, &["Named mid turn"], session)?;
    assert_eq!(renamed["data"]["unit"]["title_edit_supported"], true);
    assert_eq!(
        renamed["data"]["unit"]["title_source"], "manual",
        "{renamed}"
    );
    let row = unit(&fixture);
    assert_eq!(row["title"], "Named mid turn");
    assert_eq!(listed()?, row["title"]);
    let cleared = title(&fixture, &row, &["--clear"], session)?;
    assert_eq!(cleared["data"]["unit"]["title_edit_supported"], true);
    assert_eq!(
        cleared["data"]["unit"]["title_source"], "runtime",
        "{cleared}"
    );
    assert_eq!(listed()?, cleared["data"]["unit"]["title"]);
    let delivered = wait(&fixture, "turn end", |row| row["activity"] == "idle")?;
    assert_eq!(delivered["queue"]["messages"][0]["status"], "delivered");
    Ok(())
}

#[test]
fn first_prompt_titles_a_thread_before_its_session_binds() -> Outcome {
    let fixture = Fixture::start_with("title-prompt", "250", |root| {
        let root = root.canonicalize()?;
        std::fs::create_dir_all(root.join("bin"))?;
        std::fs::create_dir_all(root.join("user"))?;
        let shim = root.join("bin/codex");
        let binary = env!("CARGO_BIN_EXE_airship");
        let script = format!(
            "#!/bin/sh\nexec '{binary}' _stub-tui --emulate codex --session-on-input \"$@\"\n"
        );
        std::fs::write(&shim, script)?;
        std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o755))?;
        let path = std::env::var("PATH").unwrap_or_default();
        Ok(vec![
            (
                "PATH".into(),
                format!("{}:{path}", root.join("bin").display()),
            ),
            ("HOME".into(), root.join("user").display().to_string()),
        ])
    })?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let prompt = "Please improve the search ranking\n@busy 3\n@reply Synthetic completion";
    start(&fixture, "codex", &["--prompt", prompt])?;
    let unbound = unit(&fixture);
    assert_eq!(unbound["title"], "Improve the search ranking");
    assert_eq!(unbound["title_source"], "local");
    let bound = wait(&fixture, "binding", |row| row["session_id"].is_string())?;
    assert_eq!(bound["title"], "Improve the search ranking");
    let renamed = title(&fixture, &unbound, &["Named before binding"], "")?;
    assert_eq!(renamed["data"]["unit"]["title"], "Named before binding");
    let mut earlier = bound.clone();
    earlier["launch_id"] = "earlier-launch".into();
    let stale = title(&fixture, &earlier, &["Stale title"], "")?;
    assert_eq!(stale["error"]["code"], "busy", "{stale}");
    let finished = wait(&fixture, "turn end", |row| row["activity"] == "idle")?;
    assert_eq!(finished["title"], "Named before binding");
    let session = finished["session_id"].as_str().ok_or("session")?;
    let cleared = title(&fixture, &finished, &["--clear"], session)?;
    assert_eq!(
        cleared["data"]["unit"]["title"],
        "Improve the search ranking"
    );
    Ok(())
}

#[test]
fn claude_titles_a_thread_whose_unit_name_was_generated() -> Outcome {
    let fixture = Fixture::start_with("title-claude", "250", |root| {
        let root = root.canonicalize()?;
        std::fs::create_dir_all(root.join("bin"))?;
        std::fs::create_dir_all(root.join("user"))?;
        let shim = root.join("bin/claude");
        let binary = env!("CARGO_BIN_EXE_airship");
        let script = format!("#!/bin/sh\nexec '{binary}' _stub-tui --emulate claude \"$@\"\n");
        std::fs::write(&shim, script)?;
        std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o755))?;
        let path = std::env::var("PATH").unwrap_or_default();
        Ok(vec![
            (
                "PATH".into(),
                format!("{}:{path}", root.join("bin").display()),
            ),
            ("HOME".into(), root.join("user").display().to_string()),
        ])
    })?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let work = fixture.root.join("work");
    let work = work.to_str().ok_or("path")?;
    for (name, expected) in [
        ("sample-1a2b3c", "Synthetic generated title"),
        ("release-lead", "release-lead"),
    ] {
        let started = fixture
            .run(&[
                "start",
                name,
                "--host",
                "local",
                "--runtime",
                "claude",
                "--cwd",
                work,
                "--idle",
            ])
            .ok_or("start")?;
        assert_eq!(started["ok"], true, "{started}");
        let begun = Instant::now();
        loop {
            let shown = fixture.run(&["show", name]).unwrap_or_default();
            let row = &shown["data"]["unit"];
            if row["title"] == expected && row["title_source"] == "runtime" {
                break;
            }
            if begun.elapsed() > crate::support::HANG_GUARD {
                return Err(format!("{name}: {row}").into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(())
}
