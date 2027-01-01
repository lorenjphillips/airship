use crate::support::Fixture;
use serde_json::Value;
use std::{
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant},
};

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

const RUNTIME: &str = r#"#!/bin/sh
root="$(dirname "$0")/.."
version="$(cat "$root/version")"
case "$*" in
  update)
    test ! -e "$root/broken" || { echo "synthetic update refused" >&2; exit 3; }
    touch "$root/updating"
    while test -e "$root/hold"; do sleep 0.05; done
    head -c 100000 /dev/zero | tr '\0' x
    echo 1.10.0 > "$root/version" ;;
  *--version*) echo "$version (Synthetic)" ;;
  *--help*) echo "  --effort <level>  (low, high)" ;;
  *stream-json*)
    printf '{"type":"control_response","response":{"subtype":"success","response":{"models":[{"value":"latest","resolvedModel":"synthetic-%s","displayName":"Latest"}]}}}\n' "$version" ;;
  *) test ! -t 0 || exec sleep 600
    test -z "$CLAUDE_CONFIG_DIR" || echo probe >> "$root/probes"
    test ! -e "$root/slow" || exec sleep 60
    test ! -e "$root/signed-out" || { echo '{"loggedIn": false}'; exit "$(cat "$root/signed-out")"; }
    echo '{"loggedIn":true}' ;;
esac
"#;

const CODEX: &str = r#"#!/bin/sh
case "$*" in
  *--version*) echo "codex-cli 1.9.0" ;;
  "login status")
    test ! -e "$CODEX_HOME/auth.json" || { echo "Logged in using ChatGPT"; exit 0; }
    echo "Not logged in"; exit 1 ;;
  *) echo "Usage: codex" ;;
esac
"#;

fn synthetic(label: &str) -> Outcome<Fixture> {
    Fixture::start_with(label, "60000", |root| {
        let root = root.canonicalize()?;
        std::fs::create_dir_all(root.join("bin"))?;
        let codex = root.join("user/.codex");
        std::fs::create_dir_all(&codex)?;
        std::fs::write(root.join("version"), "1.9.0\n")?;
        for (name, body) in [("claude", RUNTIME), ("codex", CODEX)] {
            let shim = root.join("bin").join(name);
            std::fs::write(&shim, body)?;
            std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o755))?;
        }
        let path = std::env::var("PATH").unwrap_or_default();
        Ok(vec![
            (
                "PATH".into(),
                format!("{}:{path}", root.join("bin").display()),
            ),
            ("HOME".into(), root.join("user").display().to_string()),
            ("CODEX_HOME".into(), codex.display().to_string()),
        ])
    })
}

fn row(reply: &Value) -> &Value {
    &reply["data"]["updates"][0]
}

#[test]
fn update_reports_versions_and_refreshes_the_launch_catalog() -> Outcome {
    let fixture = synthetic("upd")?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let ensured = fixture.run(&["server", "ensure"]).ok_or("server")?;
    assert_eq!(ensured["ok"], true, "{ensured}");
    let update = ["runtimes", "update", "claude", "--host", "all"];
    let mut preview = update.to_vec();
    preview.push("--dry-run");
    let planned = fixture.run(&preview).ok_or("preview")?;
    assert_eq!(row(&planned)["state"], "would_update", "{planned}");
    assert_eq!(row(&planned)["version"], "1.9.0");

    let updated = fixture.run(&update).ok_or("update")?;
    assert_eq!(updated["ok"], true, "{updated}");
    assert_eq!(row(&updated)["host"], "local");
    assert_eq!(row(&updated)["state"], "updated");
    assert_eq!(row(&updated)["previous"], "1.9.0");
    assert_eq!(row(&updated)["version"], "1.10.0");

    let options = fixture.run(&["launch-options"]).ok_or("options")?;
    let agent = options["data"]["hosts"][0]["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|agent| agent["runtime"] == "claude")
        .ok_or("agent")?;
    assert_eq!(agent["version"], "1.10.0");
    assert_eq!(agent["models"][0]["id"], "latest");
    assert_eq!(agent["models"][0]["label"], "Latest");
    assert_eq!(agent["models"][1]["id"], "synthetic-1.10.0");

    let current = fixture.run(&update).ok_or("repeat")?;
    assert_eq!(row(&current)["state"], "current", "{current}");

    std::fs::write(fixture.root.join("broken"), "")?;
    let failed = fixture.run(&update[..3]).ok_or("failure")?;
    assert_eq!(failed["ok"], false, "{failed}");
    assert_eq!(failed["error"]["code"], "partial");
    assert_eq!(row(&failed)["state"], "failed");
    assert_eq!(row(&failed)["version"], "1.10.0");
    assert_eq!(row(&failed)["error"], "synthetic update refused");
    Ok(())
}

#[test]
fn update_refuses_an_unknown_runtime_without_running_an_updater() -> Outcome {
    let fixture = Fixture::start("upx", "60000")?;
    let refused = fixture
        .run(&["runtimes", "update", "missing", "--dry-run"])
        .ok_or("reply")?;
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(refused["error"]["code"], "runtime_not_installed");
    Ok(())
}

#[test]
fn update_never_runs_under_a_live_unit_and_blocks_launches_while_it_runs() -> Outcome {
    let mut fixture = synthetic("upl")?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let root = fixture.root.clone();
    let work = root.join("work").display().to_string();
    let start = |name| {
        ["start", name, "--runtime", "claude", "--idle", "--cwd"]
            .into_iter()
            .chain([work.as_str()])
            .collect::<Vec<_>>()
    };
    let update = ["runtimes", "update", "claude"];
    let started = fixture.run(&start("probe")).ok_or("start")?;
    assert_eq!(started["ok"], true, "{started}");
    let planned = fixture
        .run(&["runtimes", "update", "claude", "--dry-run"])
        .ok_or("preview")?;
    assert_eq!(row(&planned)["state"], "in_use", "{planned}");
    let refused = fixture.run(&update).ok_or("update")?;
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(row(&refused)["state"], "in_use");
    assert_eq!(row(&refused)["units"], serde_json::json!(["probe"]));
    assert!(!root.join("updating").exists());

    let closed = fixture.run(&["close", "probe"]).ok_or("close")?;
    assert_eq!(closed["ok"], true, "{closed}");
    std::fs::write(root.join("hold"), "")?;
    let running = fixture.spawn(&update, std::process::Stdio::null())?;
    let deadline = Instant::now() + crate::support::HANG_GUARD;
    while !root.join("updating").exists() {
        assert!(Instant::now() < deadline, "updater did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let blocked = fixture.run(&start("early")).ok_or("blocked")?;
    assert_eq!(blocked["error"]["code"], "busy", "{blocked}");
    std::fs::remove_file(root.join("hold"))?;
    assert!(fixture.children[running].wait()?.success());

    std::fs::write(root.join("broken"), "")?;
    let failed = fixture.run(&update).ok_or("failure")?;
    assert_eq!(row(&failed)["state"], "failed", "{failed}");
    let resumed = fixture.run(&start("later")).ok_or("release")?;
    assert_eq!(resumed["ok"], true, "{resumed}");
    Ok(())
}

fn login(fixture: &Fixture, arguments: &[&str], account: &str) -> Outcome<Value> {
    let reply = fixture.run(arguments).ok_or("reply")?;
    let data = &reply["data"];
    let rows = [&data["accounts"], &data["hosts"][0]["agents"]]
        .into_iter()
        .find_map(Value::as_array)
        .ok_or_else(|| format!("rows missing: {reply}"))?;
    let row = rows
        .iter()
        .find(|row| row["id"] == account || row["account"] == account)
        .ok_or_else(|| format!("{account} missing: {reply}"))?;
    Ok(row["signed_in"].clone())
}

fn assert_default_login(fixture: &Fixture, expected: Value) -> Outcome {
    let refresh = ["accounts", "ls", "--refresh"];
    assert_eq!(login(fixture, &refresh, "claude:default")?, expected);
    assert_eq!(
        login(fixture, &["launch-options"], "claude:default")?,
        expected
    );
    let models = fixture
        .run(&["models", "ls", "--runtime", "claude"])
        .ok_or("models")?;
    let runtime = &models["data"]["hosts"][0]["runtimes"]["claude"];
    assert_eq!(runtime["logged_in"], expected, "{models}");
    Ok(())
}

#[test]
fn a_signed_out_runtime_is_shown_and_a_failed_reading_stays_unknown() -> Outcome {
    let fixture = synthetic("sgo")?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let ensured = fixture.run(&["server", "ensure"]).ok_or("server")?;
    assert_eq!(ensured["ok"], true, "{ensured}");
    let marker = fixture.root.join("signed-out");
    std::fs::write(&marker, "1")?;
    assert_default_login(&fixture, Value::Bool(false))?;
    std::fs::write(&marker, "3")?;
    assert_default_login(&fixture, Value::Null)?;
    std::fs::write(&marker, "1")?;
    assert_default_login(&fixture, Value::Bool(false))?;
    std::fs::remove_file(&marker)?;
    assert_default_login(&fixture, Value::Bool(true))
}

#[test]
fn a_new_codex_sign_in_reaches_launch_options_without_a_catalog_refresh() -> Outcome {
    let fixture = synthetic("sgc")?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let ensured = fixture.run(&["server", "ensure"]).ok_or("server")?;
    assert_eq!(ensured["ok"], true, "{ensured}");
    let auth = fixture.root.join("user/.codex/auth.json");
    let shown = |command: &[&str]| login(&fixture, command, "codex:default");
    for catalog in [true, false] {
        let listed = fixture
            .run(&["models", "ls", "--runtime", "codex", "--refresh"])
            .ok_or("models")?;
        assert_eq!(listed["ok"], true, "{listed}");
        assert_eq!(shown(&["accounts", "ls", "--refresh"])?, false);
        if !catalog {
            rusqlite::Connection::open(fixture.root.join("home/state/control.sqlite3"))?.execute(
                "UPDATE runtime_command_cache SET data='null' WHERE key='tools:codex'",
                [],
            )?;
        }
        assert_eq!(shown(&["launch-options"])?, false);
        std::fs::write(&auth, r#"{"OPENAI_API_KEY":"synthetic"}"#)?;
        assert_eq!(shown(&["accounts", "ls"])?, true);
        let expected = if catalog {
            Value::Bool(true)
        } else {
            Value::Null
        };
        assert_eq!(shown(&["launch-options"])?, expected);
        std::fs::remove_file(&auth)?;
    }
    Ok(())
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn a_slow_status_command_is_unknown_and_is_not_repeated_on_every_read() -> Outcome {
    let fixture = synthetic("sgs")?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let ensured = fixture.run(&["server", "ensure"]).ok_or("server")?;
    assert_eq!(ensured["ok"], true, "{ensured}");
    let marker = fixture.root.join("signed-out");
    std::fs::write(&marker, "1")?;
    let added = fixture
        .run(&["accounts", "add", "claude", "spare"])
        .ok_or("add")?;
    assert_eq!(added["ok"], true, "{added}");
    let list = ["accounts", "ls"];
    assert_eq!(login(&fixture, &list, "claude:spare")?, false);
    std::fs::write(fixture.root.join("slow"), "")?;
    let refresh = ["accounts", "ls", "--refresh"];
    assert_eq!(login(&fixture, &refresh, "claude:spare")?, Value::Null);
    let probes = std::fs::read_to_string(fixture.root.join("probes"))?;
    for _ in 0..3 {
        assert_eq!(login(&fixture, &list, "claude:spare")?, Value::Null);
    }
    assert_eq!(
        login(&fixture, &["launch-options"], "claude:spare")?,
        Value::Null
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("probes"))?,
        probes
    );
    Ok(())
}
