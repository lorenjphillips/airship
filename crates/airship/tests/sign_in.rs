use crate::support::Fixture;
use airship_engine::{
    decisions::DecisionLimits,
    paths::Paths,
    storage::{SystemClock, Writer},
    transport::inventory::{self, Reply, Request},
};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc, time::Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const AGY: &str = r#"#!/bin/sh
root="$(dirname "$0")/.."
case "$*" in
  --help) echo "Usage: agy"; exit ;;
  "login --help")
    test ! -f "$root/legacy" || exit 2
    test ! -f "$root/old" || { echo "--statusline --no-browser-other" >&2; exit; }
    echo "--status --no-browser" >&2; exit ;;
esac
name=default
case "$1" in
  --gemini_dir=*)
    test "$1" = "--gemini_dir=$GEMINI_HOME" || exit 3
    name="$(basename "$GEMINI_HOME")"
    shift ;;
esac
case "$*" in
  "login --status")
    test ! -f "$root/$name.slow" || exec sleep 60
    test ! -f "$root/$name.ok" || { echo "Signed in as $name@example.invalid (Google OAuth)."; exit; }
    echo "Error: not signed in; run 'agy login' to sign in" >&2; exit 1 ;;
  "login --no-browser")
    test ! -t 0 || exit 3
    echo "$name" >> "$root/starts"
    echo "Open this URL in a browser to sign in with Google:"
    echo "  https://accounts.google.com/o/oauth2/auth?redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=$name"
    echo "Paste the authorization code (or full callback URL) and press Enter:"
    read -r code || { touch "$root/cancelled"; echo "Error: login cancelled: no authorization code was entered" >&2; exit 1; }
    test "$code" != "$name-code" || touch "$root/$name.ok"
    exit 0 ;;
  *) exit 3 ;;
esac
"#;

fn prepare(root: &Path) -> std::io::Result<Vec<(String, String)>> {
    let bin = root.canonicalize()?.join("bin");
    fs::create_dir(&bin)?;
    fs::create_dir(root.join("user"))?;
    for (name, body) in [
        ("agy", AGY),
        ("codex", "#!/bin/sh\nexit 1"),
        ("claude", "#!/bin/sh\nexit 127"),
    ] {
        let path = bin.join(name);
        fs::write(&path, body)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    let path = std::env::var("PATH").unwrap_or_default();
    let mut env = vec![("PATH".into(), format!("{}:{path}", bin.display()))];
    for var in ["HOME", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "GEMINI_HOME"] {
        env.push((var.into(), root.join("user").display().to_string()));
    }
    Ok(env)
}

#[test]
#[ignore]
fn manual_sign_in_is_scoped_and_verified() -> Result<()> {
    let fixture = Fixture::start_with("si", "60000", prepare)?;
    let run = |args: &[&str]| -> Result<Value> {
        let reply = fixture.run(args).ok_or("missing reply")?;
        if reply["ok"] != true {
            return Err(format!("{args:?} {reply}").into());
        }
        Ok(reply["data"].clone())
    };
    run(&["server", "ensure"])?;
    let start = ["runtimes", "sign-in", "antigravity"];
    let status = ["runtimes", "sign-in-status", "antigravity"];
    fs::write(fixture.root.join("old"), "")?;
    assert_eq!(run(&status)?["state"], "unknown");
    assert_eq!(
        fixture.run(&start).ok_or("old")?["error"]["code"],
        "sign_in_unsupported"
    );
    fs::remove_file(fixture.root.join("old"))?;
    fs::write(fixture.root.join("legacy"), "")?;
    let tier = r#"{"options":[{"runtime":"antigravity","model":"synthetic"}]}"#;
    run(&["tiers", "set", "legacy", tier])?;
    run(&[
        "start",
        "probe",
        "--tier",
        "legacy",
        "--runtime",
        "antigravity",
        "--idle",
        "--dry-run",
    ])?;
    fs::remove_file(fixture.root.join("legacy"))?;
    let tools = run(&["runtimes", "ls"])?;
    let agy = tools["runtimes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["name"] == "antigravity")
        .ok_or("agy")?;
    assert_eq!(agy["logged_in"], false, "{agy}");
    run(&["accounts", "add", "antigravity", "work"])?;
    run(&["accounts", "default", "antigravity:work"])?;
    let command = |args: &[&str], name: &str, extra: &[&str]| {
        fixture
            .run(&[args, &["--account", name], extra].concat())
            .unwrap_or_default()
    };
    assert_eq!(
        command(&status, "missing", &[])["error"]["code"],
        "unknown_account"
    );
    let wait = |name: &str, state: &str| -> Result<Value> {
        let now = Instant::now();
        loop {
            let reply = command(&status, name, &[]);
            if reply["data"]["state"] == state {
                return Ok(reply["data"].clone());
            }
            if now.elapsed().as_secs() > 15 {
                return Err(format!("{name} {state} {reply}").into());
            }
        }
    };
    let first = run(&start)?;
    assert_eq!(first["account"], "antigravity:work");
    assert_eq!(first["state"], "starting");
    let remedy = agy["remedy"].as_str().ok_or("remedy")?;
    let second = run(&remedy.split_whitespace().skip(1).collect::<Vec<_>>())?;
    assert_eq!(second["account"], "antigravity:default");
    let id = first["attempt"].as_str().ok_or("work")?;
    let other = second["attempt"].as_str().ok_or("default")?;
    assert_ne!(id, other);
    let waiting = wait("work", "waiting")?;
    assert_eq!(waiting["manual_code"], true);
    assert!(
        waiting["url"]
            .as_str()
            .is_some_and(|url| url.ends_with("state=work"))
    );
    wait("default", "waiting")?;
    run(&["_sign-in", "antigravity", other, "--account", "default"])?;
    let code = ["--attempt", id, "--code", "work-code"];
    assert_eq!(
        command(&start, "default", &code)["error"]["code"],
        "sign_in_changed"
    );
    assert_eq!(command(&start, "work", &code)["ok"], true);
    assert_eq!(
        command(&start, "work", &code)["error"]["code"],
        "sign_in_changed"
    );
    assert_eq!(wait("work", "signed_in")?["email"], "work@example.invalid");
    assert_eq!(run(&status)?["logged_in"], true);
    let rows = run(&["accounts", "ls", "--refresh"])?;
    let rows = rows["accounts"].as_array().ok_or("accounts")?;
    assert!(rows.iter().any(|row| row["id"] == "antigravity:work"
        && row["signed_in"] == true
        && row["email"] == "work@example.invalid"));
    let cancel = ["--attempt", other, "--cancel"];
    assert_eq!(command(&start, "default", &cancel)["ok"], true);
    wait("default", "cancelled")?;
    assert!(fixture.root.join("cancelled").exists());
    let retry = command(&start, "default", &[]);
    let id = retry["data"]["attempt"].as_str().ok_or("retry")?;
    wait("default", "waiting")?;
    let invalid = ["--attempt", id, "--code", "invalid"];
    assert_eq!(command(&start, "default", &invalid)["ok"], true);
    wait("default", "failed")?;
    Ok(())
}

async fn enroll(a: &Path, b: &Path) -> Result<()> {
    let open = async |root: &Path, host: &str| -> Result<_> {
        let home = root.join("home");
        let paths = Paths::resolve(&home, nix::unistd::getuid().as_raw())?;
        fs::write(
            home.join("config.json"),
            json!({
                "self":host,"controller":"box-a","framework":"none",
                "hosts":{"box-a":{},"box-b":{"ssh":"box-b"}}
            })
            .to_string(),
        )?;
        let writer = Writer::open(
            paths,
            host.into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )?;
        let Reply::Identity(identity) =
            inventory::request(&writer, Request::InitializeIdentity).await?
        else {
            return Err("missing fixture identity".into());
        };
        Ok((writer, identity))
    };
    let (origin, first) = open(a, "box-a").await?;
    let (peer, second) = open(b, "box-b").await?;
    let (_offline, third) = open(&a.join("offline"), "box-c").await?;
    inventory::request(&origin, Request::Enroll(second)).await?;
    inventory::request(&peer, Request::Enroll(first)).await?;
    inventory::request(&origin, Request::Enroll(third)).await?;
    Ok(())
}

#[test]
#[ignore]
fn account_fanout_keeps_attempts_and_failures_on_their_hosts() -> Result<()> {
    let mut peer = None;
    let origin = Fixture::start_with("sia", "60000", |a| {
        let env = prepare(a)?;
        peer = Some(
            Fixture::start_with("sib", "60000", |b| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(enroll(a, b))
                    .map_err(|e| std::io::Error::other(e.to_string()))?;
                let ssh = a.join("bin/ssh");
                fs::write(
                    &ssh,
                    format!(
                        r#"#!/bin/sh
case "$*" in
  *" box-b "*) AIRSHIP_HOME='{}' exec '{}' _service-bridge ;;
  *) exec cat >/dev/null ;;
esac
"#,
                        b.join("home").display(),
                        env!("CARGO_BIN_EXE_airship")
                    ),
                )?;
                fs::set_permissions(ssh, fs::Permissions::from_mode(0o755))?;
                prepare(b)
            })
            .map_err(|e| std::io::Error::other(e.to_string()))?,
        );
        Ok(env)
    })?;
    let peer = peer.ok_or("peer")?;
    let claims = "eyJlbWFpbCI6IndvcmtAZXhhbXBsZS5pbnZhbGlkIiwiaHR0cHM6Ly9hcGkub3BlbmFpLmNvbS9hdXRoIjp7ImNoYXRncHRfcGxhbl90eXBlIjoicHJvIn19";
    let auth =
        json!({"tokens":{"id_token":format!("test.{claims}.test"),"access_token":"synthetic"}});
    for host in [&origin, &peer] {
        fs::write(host.root.join("user/auth.json"), auth.to_string())?;
        assert_eq!(host.run(&["server", "ensure"]).ok_or("server")?["ok"], true);
    }
    let all = |args: &[&str]| -> Result<Value> {
        origin
            .run(&[args, &["--host", "all"]].concat())
            .ok_or_else(|| "missing reply".into())
    };
    let start = ["runtimes", "sign-in", "antigravity", "--account", "work"];
    let status = [
        "runtimes",
        "sign-in-status",
        "antigravity",
        "--account",
        "work",
    ];
    for control in [
        &["--attempt", "id"][..],
        &["--code", "sample"],
        &["--cancel"],
    ] {
        assert_eq!(
            all(&[&start[..], control].concat())?["error"]["code"],
            "bad_args"
        );
    }
    assert_eq!(
        all(&start)?["error"]["details"]["hosts"]["box-b"]["code"],
        "unknown_account"
    );
    for _ in 0..2 {
        let added = all(&["accounts", "add", "antigravity", "work"])?;
        assert_eq!(
            added["data"]["hosts"],
            json!([
                {"host":"box-a","account":"antigravity:work"},
                {"host":"box-b","account":"antigravity:work"}
            ]),
            "{added}"
        );
    }
    let absent = all(&["runtimes", "sign-in", "claude"])?;
    assert_eq!(absent["data"]["hosts"][1]["state"], "not_installed");
    fs::write(origin.root.join("work.ok"), "")?;
    let first = all(&start)?;
    let hosts = &first["data"]["hosts"];
    assert_eq!(hosts[0]["state"], "signed_in", "{first}");
    assert_eq!(hosts[0]["email"], "work@example.invalid");
    assert_eq!(hosts[0].get("attempt_state"), Some(&Value::Null));
    assert_eq!(hosts[1]["attempt_state"], "starting");
    let id = hosts[1]["attempt"].as_str().ok_or("no attempt")?;
    let second = all(&start)?;
    assert_eq!(second["data"]["hosts"][1]["attempt"], id);
    assert!(!origin.root.join("starts").exists());
    let both = all(&start[..3])?;
    let attempts = &both["data"]["hosts"];
    let local = attempts[0]["attempt"].as_str().ok_or("box-a")?;
    let remote = attempts[1]["attempt"].as_str().ok_or("box-b")?;
    assert_ne!(local, remote);
    let list = ["accounts", "ls", "--refresh"];
    let slow = origin.root.join("work.slow");
    fs::write(&slow, "")?;
    let timed_out = all(&list)?;
    fs::remove_file(slow)?;
    for reply in [timed_out, all(&list[..2])?] {
        assert_eq!(reply["ok"], true, "{reply}");
        let hosts = &reply["data"]["hosts"];
        let work = account_row(&hosts[0], "antigravity:work")?;
        assert_eq!(work.get("signed_in"), Some(&Value::Null));
        for host in [&hosts[0], &hosts[1]] {
            let codex = account_row(host, "codex:default")?;
            assert_eq!(codex["signed_in"], true);
            assert_eq!(codex["email"], "work@example.invalid");
            assert_eq!(codex["plan"], "pro");
            assert_eq!(codex.get("home"), Some(&Value::Null));
        }
    }
    let config = origin.root.join("home/config.json");
    let original = fs::read(&config)?;
    let mut hosts: Value = serde_json::from_slice(&original)?;
    hosts["hosts"]["box-c"] = json!({"ssh":"box-c"});
    fs::write(&config, hosts.to_string())?;
    for args in [&status[..], &list] {
        let now = Instant::now();
        let reply = all(args)?;
        assert!(now.elapsed().as_secs_f64() < 9.0);
        assert_eq!(reply["error"]["code"], "partial", "{reply}");
        assert_eq!(
            reply["error"]["details"]["hosts"]["box-c"]["code"], "unreachable",
            "{reply}"
        );
        let text = airship::cli::render(&serde_json::from_value(reply.clone())?, false, false);
        for name in ["box-a", "box-b", "box-c", "antigravity:work", "unreachable"] {
            assert!(text.contains(name), "{text}");
        }
        let hosts = &reply["data"]["hosts"];
        assert_eq!(hosts[0]["host"], "box-a");
        assert_eq!(hosts[1]["host"], "box-b");
        if args == status {
            assert_eq!(hosts[0]["state"], "signed_in");
            assert_eq!(hosts[1]["attempt"], id);
        } else {
            for (index, signed_in) in [(0, true), (1, false)] {
                let row = account_row(&hosts[index], "antigravity:work")?;
                assert_eq!(row["signed_in"], signed_in);
                assert_eq!(row.get("home"), Some(&Value::Null));
            }
        }
    }
    fs::write(config, original)?;
    for (host, account, attempt) in [
        ("box-b", "work", id),
        ("box-a", "default", local),
        ("box-b", "default", remote),
    ] {
        let options = ["--host", host, "--account", account];
        let cancel = [&start[..3], &options, &["--attempt", attempt, "--cancel"]].concat();
        let reply = origin.run(&cancel).ok_or("cancel")?;
        assert_eq!(reply["ok"], true, "{reply}");
        let check = [&status[..3], &options].concat();
        let now = Instant::now();
        loop {
            let reply = origin.run(&check).ok_or("status")?;
            if reply["data"]["attempt_state"] == "cancelled" {
                break;
            }
            assert!(now.elapsed().as_secs() < 15, "{reply}");
        }
    }
    fs::write(origin.root.join("old"), "")?;
    fs::write(peer.root.join("old"), "")?;
    let unknown = all(&start)?;
    assert_eq!(unknown["data"]["hosts"][0]["state"], "unknown");
    let skipped = &unknown["data"]["hosts"][1];
    assert_eq!(skipped["state"], "unknown", "{unknown}");
    assert_eq!(skipped["attempt_state"], "cancelled");
    assert!(skipped["logged_in"].is_null());
    for (fixture, count) in [(&origin, 0), (&peer, 1)] {
        let starts = fs::read_to_string(fixture.root.join("starts"))?;
        assert_eq!(starts.lines().filter(|line| *line == "work").count(), count);
    }
    Ok(())
}

fn account_row<'a>(host: &'a Value, id: &str) -> Result<&'a Value> {
    host["accounts"]
        .as_array()
        .ok_or("accounts")?
        .iter()
        .find(|row| row["id"] == id)
        .ok_or_else(|| format!("missing {id} in {host}").into())
}
