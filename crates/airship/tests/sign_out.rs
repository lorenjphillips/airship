use crate::support::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant},
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

const RUNTIME: &str = r#"#!/bin/sh
root="$(cd "$(dirname "$0")/.." && pwd)"
runtime="$(basename "$0")"
case "$runtime" in
  claude) runtime_home="${CLAUDE_CONFIG_DIR:-$HOME/.claude}" ;;
  codex) runtime_home="${CODEX_HOME:-$HOME/.codex}" ;;
  agy) runtime_home="${GEMINI_HOME:-$HOME/.gemini}" ;;
esac
case "$*" in
  *--version*) echo '9.9.9 (Synthetic)'; exit ;;
  *--help*) echo '--status --no-browser'; exit ;;
  *stream-json*) echo '{"type":"control_response","response":{"subtype":"success","response":{"models":[]}}}'; exit ;;
esac
airship_home="$root/home"
case "$runtime_home" in
  "$root/user"|"$root/user/"*) named=false ;;
  "$airship_home/accounts/"*) named=true ;;
  *) exit 3 ;;
esac
if test "$runtime" = codex && "$named"; then
  test "$1" = -c && test "$2" = 'cli_auth_credentials_store="file"' || exit 3
  shift 2
fi
if test "$runtime" = agy && "$named"; then
  test "$1" = "--gemini_dir=$runtime_home" || exit 3
  shift
fi
case "$runtime:$*" in
  'agy:login --no-browser')
    touch "$root/attempt"
    echo "https://accounts.google.com/o/oauth2/auth?redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=synthetic"
    read -r input || touch "$root/cancelled"
    exit 1 ;;
  'claude:auth login')
    test ! -t 0 || echo "https://claude.ai/oauth/authorize?code=true&state=synthetic"
    exec sleep 60 ;;
  'claude:auth logout'|'codex:logout'|'agy:logout')
    echo "$runtime:$runtime_home" >> "$root/logout-calls"
    while test -e "$root/hold"; do sleep 0.05; done
    if test -e "$root/attempt" && test ! -e "$root/cancelled"; then exit 3; fi
    echo 'synthetic-native-output-discard-me' >&2
    test ! -e "$root/missing" || exit 127
    test ! -e "$root/still-in" || exit 3
    test ! -e "$root/unchanged" || exit 0
    test ! -e "$runtime_home/synthetic-state" || exit 1
    mkdir -p "$runtime_home"
    echo signed_out > "$runtime_home/synthetic-state"
    exit 0 ;;
  'claude:auth status --json'|'codex:login status'|'agy:login --status')
    test ! -e "$root/missing" || exit 127
    test ! -e "$root/unknown" || exit 3
    if test -e "$runtime_home/synthetic-state" && test -e "$root/hold-status"; then
      touch "$root/verifying"
      while test -e "$root/hold-status"; do sleep 0.05; done
    fi
    state=false
    test -e "$runtime_home/synthetic-state" || state=true
    case "$runtime:$state" in
      claude:*) echo "{\"loggedIn\":$state}" ;;
      codex:true) echo 'Logged in using ChatGPT' ;;
      codex:false) echo 'Not logged in'; exit 1 ;;
      agy:true) echo 'Signed in as synthetic@example.invalid (Google OAuth).' ;;
      agy:false) echo "Error: not signed in; run 'agy login' to sign in" >&2; exit 1 ;;
    esac
    exit ;;
esac
exec "$AIRSHIP_BIN" _stub-tui --emulate claude "$@"
"#;

fn synthetic() -> Result<Fixture> {
    Fixture::start_with("so", "60000", |root| {
        let root = root.canonicalize()?;
        fs::create_dir(root.join("bin"))?;
        fs::create_dir(root.join("user"))?;
        for runtime in ["claude", "codex", "agy"] {
            let executable = root.join("bin").join(runtime);
            fs::write(&executable, RUNTIME)?;
            fs::set_permissions(executable, fs::Permissions::from_mode(0o755))?;
        }
        let mut environment = vec![(
            "PATH".into(),
            format!(
                "{}:{}",
                root.join("bin").display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )];
        for variable in ["HOME", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "GEMINI_HOME"] {
            environment.push((variable.into(), root.join("user").display().to_string()));
        }
        Ok(environment)
    })
}

fn run(fixture: &Fixture, args: &[&str]) -> Result<Value> {
    fixture
        .run(args)
        .ok_or_else(|| format!("missing reply for {args:?}").into())
}

#[test]
#[ignore = "managed native probes across three runtimes"]
fn sign_out_is_scoped_verified_idempotent_and_private() -> Result {
    let fixture = synthetic()?;
    assert_eq!(run(&fixture, &["server", "ensure"])?["ok"], true);
    let unknown = run(&fixture, &["accounts", "sign-out", "claude:absent"])?;
    assert_eq!(unknown["error"]["code"], "unknown_account");
    for (runtime, directory) in [
        ("claude", ".claude"),
        ("codex", ".codex"),
        ("antigravity", ".gemini"),
    ] {
        assert_eq!(
            run(&fixture, &["accounts", "add", runtime, "work"])?["ok"],
            true
        );
        for name in ["default", "work"] {
            let id = format!("{runtime}:{name}");
            let logout = ["accounts", "sign-out", id.as_str()];
            for extra in [&[][..], &["--host", "all"][..]] {
                let reply = run(&fixture, &[logout.as_slice(), extra].concat())?;
                assert_eq!(reply["ok"], true, "{reply}");
                let row = &reply["data"]["hosts"][0];
                assert_eq!(row["state"], "signed_out", "{reply}");
                if extra.is_empty() {
                    assert_eq!(row["native_exit"], "success");
                    assert_eq!(reply["warnings"], json!([]));
                } else {
                    assert_eq!(row["native_exit"], "failure");
                    assert_eq!(
                        reply["warnings"][0]["code"], "native_sign_out_failed",
                        "{reply}"
                    );
                    assert!(
                        !reply
                            .to_string()
                            .contains("synthetic-native-output-discard-me")
                    );
                }
            }
            let home = if name == "default" {
                fixture.root.join("user").join(directory)
            } else {
                fixture.root.join("home/accounts").join(runtime).join(name)
            };
            assert!(home.join("synthetic-state").is_file());
            fs::remove_file(home.join("synthetic-state"))?;
        }
    }
    for (marker, state, code, native_exit) in [
        ("still-in", "failed", "sign_out_failed", "failure"),
        ("unchanged", "failed", "sign_out_failed", "success"),
        ("unknown", "unknown", "sign_out_unconfirmed", "success"),
        (
            "missing",
            "not_installed",
            "runtime_not_installed",
            "not_installed",
        ),
    ] {
        fs::write(fixture.root.join(marker), "")?;
        let reply = run(&fixture, &["accounts", "sign-out", "claude:default"])?;
        assert_eq!(reply["ok"], false, "{reply}");
        assert_eq!(reply["error"]["code"], code, "{reply}");
        assert_eq!(reply["data"]["hosts"][0]["state"], state, "{reply}");
        assert_eq!(
            reply["data"]["hosts"][0]["native_exit"], native_exit,
            "{reply}"
        );
        assert!(
            !reply
                .to_string()
                .contains("synthetic-native-output-discard-me")
        );
        fs::remove_file(fixture.root.join(marker))?;
    }
    let connection = rusqlite::Connection::open(fixture.root.join("home/state/control.sqlite3"))?;
    let payloads = connection
        .prepare("SELECT payload FROM events WHERE kind='runtime.sign_out'")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    assert_eq!(payloads.len(), 16);
    for payload in payloads {
        let payload: Value = serde_json::from_str(&payload)?;
        assert_eq!(payload.as_object().map(|row| row.len()), Some(3));
        assert!(
            payload["runtime"].is_string()
                && payload["account"].is_string()
                && payload["state"].is_string()
        );
    }
    Ok(())
}

#[test]
#[ignore = "managed live unit and native verification"]
fn sign_out_refuses_a_live_account_unless_forced() -> Result {
    let mut fixture = synthetic()?;
    let work = fixture.root.join("work");
    let started = run(
        &fixture,
        &[
            "start",
            "worker",
            "--runtime",
            "claude",
            "--idle",
            "--cwd",
            work.to_str().ok_or("cwd")?,
        ],
    )?;
    assert_eq!(started["ok"], true, "{started}");
    let logout = ["accounts", "sign-out", "claude:default"];
    let refused = run(&fixture, &logout)?;
    assert_eq!(refused["error"]["code"], "busy", "{refused}");
    assert_eq!(refused["error"]["details"]["units"], json!(["worker"]));
    let partial = run(&fixture, &[logout.as_slice(), &["--host", "all"]].concat())?;
    let row = &partial["data"]["hosts"][0];
    let host = row["host"].as_str().ok_or("missing host")?;
    assert_eq!(partial["error"]["code"], "partial");
    assert_eq!(row["reachable"], true);
    assert_eq!(row["error"]["code"], "busy");
    assert_eq!(partial["error"]["details"]["hosts"][host], row["error"]);
    assert!(!fixture.root.join("logout-calls").exists());
    fs::write(fixture.root.join("hold-status"), "")?;
    let reply = fixture.root.join("forced.json");
    let running = fixture.spawn(
        &[logout.as_slice(), &["--force", "--json"]].concat(),
        fs::File::create(&reply)?.into(),
    )?;
    wait_for_probe(&mut fixture, running, "verifying")?;
    let restart = run(&fixture, &["restart", "worker"])?;
    assert_eq!(restart["error"]["code"], "busy", "{restart}");
    fs::remove_file(fixture.root.join("hold-status"))?;
    assert!(fixture.children[running].wait()?.success());
    let forced: Value = serde_json::from_slice(&fs::read(reply)?)?;
    assert_eq!(forced["ok"], true, "{forced}");
    assert_eq!(forced["data"]["hosts"][0]["state"], "signed_out");
    Ok(())
}

fn wait_for_probe(fixture: &mut Fixture, running: usize, marker: &str) -> Result {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !fixture.root.join(marker).exists() {
        assert!(Instant::now() < deadline, "missing probe marker {marker}");
        assert!(fixture.children[running].try_wait()?.is_none());
        let _ = fixture.gauges();
    }
    Ok(())
}

#[test]
#[ignore = "controlled native logout and concurrent unit admission"]
fn sign_out_blocks_only_the_selected_account() -> Result {
    let mut fixture = synthetic()?;
    let root = fixture.root.clone();
    let work = root.join("work");
    let cwd = work.to_str().ok_or("cwd")?;
    let start = |name, account| {
        [
            "start",
            name,
            "--runtime",
            "claude",
            "--idle",
            "--cwd",
            cwd,
            "--account",
            account,
        ]
    };
    assert_eq!(run(&fixture, &["server", "ensure"])?["ok"], true);
    assert_eq!(
        run(&fixture, &["accounts", "add", "claude", "work"])?["ok"],
        true
    );
    let started = run(&fixture, &start("worker", "default"))?;
    assert_eq!(started["ok"], true, "{started}");
    fs::write(root.join("hold"), "")?;
    let running = fixture.spawn(
        &["accounts", "sign-out", "claude:work"],
        std::process::Stdio::null(),
    )?;
    wait_for_probe(&mut fixture, running, "logout-calls")?;
    for args in [
        &start("blocked", "work")[..],
        &["restart", "worker", "--account", "work"],
        &["accounts", "sign-out", "claude:work", "--force"],
        &["runtimes", "sign-in", "claude", "--account", "work"],
    ] {
        let refused = run(&fixture, args)?;
        assert_eq!(refused["error"]["code"], "busy", "{args:?} {refused}");
    }
    let other = run(
        &fixture,
        &[&start("other", "default")[..], &["--dry-run"]].concat(),
    )?;
    assert_eq!(other["ok"], true, "{other}");
    assert!(fixture.children[running].try_wait()?.is_none());
    fs::remove_file(root.join("hold"))?;
    assert!(fixture.children[running].wait()?.success());
    let released = run(
        &fixture,
        &[&start("after", "work")[..], &["--dry-run"]].concat(),
    )?;
    assert_eq!(released["ok"], true, "{released}");
    Ok(())
}

fn force_pending_sign_in(fixture: &Fixture, runtime: &str) -> Result {
    assert_eq!(run(fixture, &["server", "ensure"])?["ok"], true);
    let start = run(fixture, &["runtimes", "sign-in", runtime])?;
    assert_eq!(start["ok"], true, "{start}");
    let status = ["runtimes", "sign-in-status", runtime];
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let current = run(fixture, &status)?;
        if current["data"]["attempt_state"] == "waiting" {
            break;
        }
        assert!(Instant::now() < deadline, "{current}");
    }
    let account = format!("{runtime}:default");
    let logout = ["accounts", "sign-out", &account];
    let busy = run(fixture, &logout)?;
    assert_eq!(busy["error"]["code"], "busy", "{busy}");
    assert!(!fixture.root.join("logout-calls").exists());
    assert!(!fixture.root.join("cancelled").exists());
    let forced = run(fixture, &[&logout[..], &["--force"]].concat())?;
    assert_eq!(
        forced["data"]["hosts"][0]["native_exit"], "success",
        "{forced}"
    );
    assert_eq!(forced["data"]["hosts"][0]["state"], "signed_out");
    let current = run(fixture, &status)?;
    assert_eq!(current["data"]["attempt"], start["data"]["attempt"]);
    assert_eq!(current["data"]["attempt_state"], "cancelled", "{current}");
    Ok(())
}

#[test]
#[ignore = "managed sign-in helpers and terminal units"]
fn sign_out_requires_force_and_stops_pending_sign_ins_first() -> Result {
    force_pending_sign_in(&synthetic()?, "claude")?;
    let fixture = synthetic()?;
    force_pending_sign_in(&fixture, "antigravity")?;
    let terminal = run(&fixture, &["accounts", "sign-in", "claude:default"])?;
    let unit = terminal["data"]["unit"]
        .as_str()
        .ok_or_else(|| format!("{terminal}"))?;
    let logout = ["accounts", "sign-out", "claude:default"];
    let busy = run(&fixture, &logout)?;
    assert_eq!(busy["error"]["code"], "busy", "{busy}");
    assert_eq!(busy["error"]["details"]["units"], json!([unit]));
    let forced = run(&fixture, &[&logout[..], &["--force"]].concat())?;
    assert_eq!(
        forced["data"]["hosts"][0]["state"], "signed_out",
        "{forced}"
    );
    let stopped = run(&fixture, &["ls", "--all"])?;
    assert!(
        stopped["data"]["units"].as_array().is_some_and(|rows| rows
            .iter()
            .any(|row| row["name"] == unit && row["activity"] == "stopped")),
        "{stopped}"
    );
    let repeated = run(&fixture, &logout)?;
    assert_eq!(
        repeated["data"]["hosts"][0]["state"], "signed_out",
        "{repeated}"
    );
    assert_eq!(repeated["warnings"][0]["code"], "native_sign_out_failed");
    Ok(())
}
