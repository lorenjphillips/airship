use crate::support::Fixture;
use serde_json::Value;
use std::{
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn synthetic(label: &str, runtime: &str) -> Outcome<Option<Fixture>> {
    let fixture = Fixture::start_with(label, "250", |root| {
        let root = root.canonicalize()?;
        std::fs::create_dir_all(root.join("bin"))?;
        std::fs::create_dir_all(root.join("user"))?;
        let shim = root.join("bin/claude");
        let script = format!(
            r#"#!/bin/sh
root='{}'
case "$*" in
  *--version*) echo "9.9.9 (Synthetic)"; exit ;;
  *--help*) echo "  --effort <level>  (low, high)"; exit ;;
  *stream-json*)
    echo '{{"type":"control_response","response":{{"subtype":"success","response":{{"models":[]}}}}}}'; exit ;;
  "auth status"*)
    test ! -e "$root/slow" || sleep "$(cat "$root/slow")"
    case "$CLAUDE_CONFIG_DIR" in
      *spare*) echo '{{"loggedIn": false}}'; exit 1 ;;
      *vague*) exit 3 ;;
      *work*) echo '{{"loggedIn":true}}'; exit ;;
    esac
    test ! -e "$root/signed-out" || {{ echo '{{"loggedIn": false}}'; exit "$(cat "$root/signed-out")"; }}
    echo '{{"loggedIn":true}}'; exit ;;
esac
login=
case "$PWD" in */moves/*) test ! -e "$root/sign-in-screen" || login=--startup-login ;; esac
exec '{}' _stub-tui --emulate claude $login "$@"
"#,
            root.display(),
            env!("CARGO_BIN_EXE_airship")
        );
        std::fs::write(&shim, script)?;
        let other = root.join("bin/codex");
        let script = format!(
            r#"#!/bin/sh
case "$*" in
  *--version*) echo "codex-cli 9.9.9"; exit ;;
  *--help*) echo "  -c, --config <key=value>"; exit ;;
  "login status"*) echo "Logged in using a synthetic account"; exit ;;
  *app-server*|"debug "*|"features "*) exit 1 ;;
esac
exec '{}' _stub-tui --emulate codex --session-on-input "$@"
"#,
            env!("CARGO_BIN_EXE_airship")
        );
        std::fs::write(&other, script)?;
        for shim in [shim, other] {
            std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o755))?;
        }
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
        return Ok(None);
    }
    let work = fixture.root.join("work");
    for arguments in ["init -q -b main", "commit -q --allow-empty -m Synthetic"] {
        let status = Command::new("git")
            .args(["-c", "user.name=Fixture"])
            .args(["-c", "user.email=fixture@example.invalid"])
            .args(arguments.split(' '))
            .current_dir(&work)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()?;
        assert!(status.success());
    }
    let work = work.to_str().ok_or("path")?;
    let start = [
        "start",
        "probe",
        "--runtime",
        runtime,
        "--cwd",
        work,
        "--idle",
    ];
    let started = fixture.run(&start).ok_or("start")?;
    assert_eq!(started["ok"], true, "{started}");
    let sent = fixture
        .run(&["send", "probe", "--text", "Review notes", "--queue"])
        .ok_or("send")?;
    assert_eq!(sent["ok"], true, "{sent}");
    settled(&fixture)?;
    Ok(Some(fixture))
}

fn settled(fixture: &Fixture) -> Outcome<Value> {
    let begun = Instant::now();
    loop {
        let queue = fixture.run(&["queue", "ls", "probe"]).unwrap_or_default();
        let row = fixture.run(&["show", "probe"]).unwrap_or_default()["data"]["unit"].clone();
        if row["activity"] == "idle"
            && row["observation_complete"] == true
            && queue["data"]["messages"][0]["status"] == "delivered"
        {
            return Ok(row);
        }
        if begun.elapsed() > Duration::from_secs(30) {
            return Err(format!("unit did not settle: {row}").into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn travel(fixture: &Fixture) -> Outcome<PathBuf> {
    let begun = Instant::now();
    loop {
        settled(fixture)?;
        let moved = fixture
            .run(&["move", "probe", "--to", "local"])
            .ok_or("move")?;
        if moved["ok"] == true {
            break;
        }
        let waits = moved["error"]["kind"] == "not_ready";
        assert!(waits && begun.elapsed().as_secs() < 30, "{moved}");
    }
    let page = fixture
        .run(&["transcript", "probe", "--tail", "200"])
        .ok_or("destination transcript")?;
    assert_eq!(page["ok"], true, "{page}");
    assert!(
        page["data"]["events"].to_string().contains("Review notes"),
        "{page}"
    );
    settled(fixture)?;
    let shown = fixture.run(&["show", "probe"]).ok_or("show")?;
    Ok(shown["data"]["spec"]["cwd"].as_str().ok_or("cwd")?.into())
}

fn check<'a>(report: &'a Value, id: &str) -> Outcome<&'a Value> {
    report["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|check| check["id"] == id)
        .ok_or_else(|| format!("{id} missing: {report}").into())
}

fn runtime_check(report: &Value) -> Outcome<&Value> {
    check(report, "session.dest_cli")
}

#[test]
fn a_move_to_a_signed_out_runtime_is_refused_before_the_session_stops() -> Outcome {
    let Some(fixture) = synthetic("smr", "claude")? else {
        return Ok(());
    };
    let before = settled(&fixture)?;
    let models = fixture
        .run(&["models", "ls", "--runtime", "claude"])
        .ok_or("models")?;
    let saved = &models["data"]["hosts"][0]["runtimes"]["claude"]["logged_in"];
    assert_eq!(*saved, true, "{models}");

    std::fs::write(fixture.root.join("signed-out"), "1")?;
    let refused = fixture
        .run(&["move", "probe", "--to", "local"])
        .ok_or("move")?;
    assert_eq!(refused["error"]["code"], "preflight_failed", "{refused}");
    let check = runtime_check(&refused["error"]["details"])?;
    assert_eq!(check["level"], "fail");
    assert_eq!(refused["error"]["hint"], check["remedy"]);
    let remedy = check["remedy"].as_str().ok_or("remedy")?;
    assert!(
        remedy.contains("runtimes sign-in claude --host local --account default"),
        "{remedy}"
    );
    let after = settled(&fixture)?;
    assert_eq!(after["launch_id"], before["launch_id"]);
    assert_eq!(after["session_id"], before["session_id"]);
    Ok(())
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn a_slow_sign_in_check_never_uses_the_saved_answer() -> Outcome {
    let Some(fixture) = synthetic("smw", "claude")? else {
        return Ok(());
    };
    for args in [
        &["accounts", "add", "claude", "work"][..],
        &["accounts", "default", "claude:work"],
    ] {
        let reply = fixture.run(args).ok_or("account")?;
        assert_eq!(reply["ok"], true, "{reply}");
    }
    for (seconds, marker, level) in [("6", "signed-out", "fail"), ("30", "unused", "warn")] {
        let _ = std::fs::remove_file(fixture.root.join("slow"));
        let _ = std::fs::remove_file(fixture.root.join("signed-out"));
        let models = fixture
            .run(&["models", "ls", "--runtime", "claude", "--refresh"])
            .ok_or("models")?;
        let saved = &models["data"]["hosts"][0]["runtimes"]["claude"]["logged_in"];
        assert_eq!(*saved, true, "{models}");
        std::fs::write(fixture.root.join(marker), "1")?;
        std::fs::write(fixture.root.join("slow"), seconds)?;
        let checked = fixture
            .run(&["move", "check", "probe", "--to", "local"])
            .ok_or("check")?;
        assert_eq!(
            runtime_check(&checked["data"])?["level"],
            level,
            "{checked}"
        );
    }
    Ok(())
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn an_unknown_sign_in_only_warns_and_a_named_account_is_judged_on_its_own() -> Outcome {
    let Some(fixture) = synthetic("sma", "claude")? else {
        return Ok(());
    };
    let marker = fixture.root.join("signed-out");
    std::fs::write(&marker, "3")?;
    let unknown = fixture
        .run(&["move", "check", "probe", "--to", "local"])
        .ok_or("check")?;
    let size = &unknown["data"]["plan"]["workspace"]["history_mb"];
    assert_eq!(*size, 0.0, "{unknown}");
    assert_eq!(check(&unknown["data"], "dest.repo")?["level"], "info");
    assert_eq!(
        runtime_check(&unknown["data"])?["level"],
        "warn",
        "{unknown}"
    );

    std::fs::write(&marker, "1")?;
    let mut finished = "probe";
    for (account, level, remedy) in [
        ("spare", "fail", "accounts sign-in claude:spare"),
        ("work", "pass", ""),
        ("vague", "warn", "accounts sign-in claude:vague"),
    ] {
        if account == "vague" {
            std::fs::remove_file(&marker)?;
        }
        let added = fixture
            .run(&["accounts", "add", "claude", account])
            .ok_or("add")?;
        assert_eq!(added["ok"], true, "{added}");
        let closed = fixture.run(&["close", finished]).ok_or("close")?;
        assert_eq!(closed["ok"], true, "{closed}");
        finished = account;
        let selector = format!("claude:{account}");
        let work = fixture.root.join("work");
        let cwd = work.to_str().ok_or("path")?;
        let started = fixture
            .run(&[
                "start",
                account,
                "--runtime",
                "claude",
                "--account",
                &selector,
                "--cwd",
                cwd,
                "--idle",
            ])
            .ok_or("start")?;
        assert_eq!(started["ok"], true, "{started}");
        let checked = fixture
            .run(&["move", "check", account, "--to", "local"])
            .ok_or("check")?;
        let check = runtime_check(&checked["data"])?;
        assert_eq!(check["level"], level, "{checked}");
        let shown = check["remedy"].as_str().ok_or("remedy")?;
        assert!(shown.contains(remedy), "{shown}");
    }
    Ok(())
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn a_sign_in_screen_after_a_move_rolls_back_at_once_and_keeps_the_source() -> Outcome {
    let Some(fixture) = synthetic("sms", "claude")? else {
        return Ok(());
    };
    let before = settled(&fixture)?;
    std::fs::write(fixture.root.join("sign-in-screen"), "")?;
    let begun = Instant::now();
    let moved = fixture
        .run(&["move", "probe", "--to", "local"])
        .ok_or("move")?;
    assert_eq!(moved["error"]["code"], "move_rolled_back", "{moved}");
    assert!(begun.elapsed() < Duration::from_secs(40), "{moved}");
    let message = moved["error"]["message"].as_str().ok_or("message")?;
    assert!(message.contains("sign-in claude --host local"), "{message}");
    let after = settled(&fixture)?;
    for field in ["session_id", "cwd", "name"] {
        assert_eq!(after[field], before[field], "{after}");
    }
    let transcript = fixture
        .run(&["transcript", "probe", "--tail", "20"])
        .ok_or("transcript")?;
    assert!(
        transcript.to_string().contains("Review notes"),
        "{transcript}"
    );
    Ok(())
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn a_session_that_returns_lands_in_its_original_folder() -> Outcome {
    let Some(fixture) = synthetic("smo", "claude")? else {
        return Ok(());
    };
    let work = fixture.root.join("work").canonicalize()?;
    let home = work.to_str().ok_or("path")?;
    let trust = serde_json::json!({"projects":{home:{"hasTrustDialogAccepted":true}}});
    let settings = fixture.root.join("user/.claude.json");
    std::fs::write(&settings, trust.to_string())?;
    std::fs::write(work.join(".git/info/exclude"), "local\n")?;
    std::fs::write(work.join("local"), "stays")?;
    let away = travel(&fixture)?;
    assert_ne!(away, work);
    std::fs::write(away.join("written"), "away")?;
    let checked = fixture
        .run(&["move", "check", "probe", "--to", "local"])
        .ok_or("check")?;
    let place = check(&checked["data"], "dest.path")?;
    let title = place["title"].as_str().ok_or("title")?;
    assert!(title.ends_with(home), "{place}");

    assert_eq!(travel(&fixture)?, work);
    assert_eq!(std::fs::read(work.join("written"))?, b"away");
    assert_eq!(std::fs::read(work.join("local"))?, b"stays");
    let head = std::fs::read_to_string(work.join(".git/HEAD"))?;
    assert_eq!(head.trim(), "ref: refs/heads/main");

    let away = travel(&fixture)?;
    std::fs::write(work.join("written"), "edited here")?;
    std::fs::write(away.join("written"), "edited away")?;
    let elsewhere = travel(&fixture)?;
    assert!(elsewhere != work && elsewhere != away, "{elsewhere:?}");
    assert_eq!(std::fs::read(work.join("written"))?, b"edited here");
    assert_eq!(std::fs::read(elsewhere.join("written"))?, b"edited away");
    Ok(())
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn a_codex_session_returns_to_a_folder_it_already_trusts() -> Outcome {
    let Some(fixture) = synthetic("smx", "codex")? else {
        return Ok(());
    };
    let work = fixture.root.join("work").canonicalize()?;
    let settings = fixture.root.join("user/.codex");
    std::fs::create_dir_all(&settings)?;
    let trust = format!("[projects.{work:?}]\ntrust_level = \"trusted\"\n");
    std::fs::write(settings.join("config.toml"), trust)?;
    assert_ne!(travel(&fixture)?, work);
    assert_eq!(travel(&fixture)?, work);
    Ok(())
}
