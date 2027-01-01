use crate::support::Fixture;
use serde_json::Value;
use std::{fs, os::unix::fs::PermissionsExt, time::Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const AGY: &str = r#"#!/bin/sh
root="$(dirname "$0")/.."
case "$*" in
  --help) echo "Usage: agy"; exit ;;
  "login --help")
    test ! -f "$root/legacy" || exit 2
    test ! -f "$root/old" || { echo "--statusline --no-browser-other"; exit; }
    echo "--status --no-browser"; exit ;;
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
    test ! -f "$root/$name.ok" || { echo "Signed in as $name@example.invalid (Google OAuth)."; exit; }
    echo "Error: not signed in; run 'agy login' to sign in" >&2; exit 1 ;;
  "login --no-browser")
    test ! -t 0 || exit 3
    echo "Open this URL in a browser to sign in with Google:"
    echo "  https://accounts.google.com/o/oauth2/auth?redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=$name"
    echo "Paste the authorization code (or full callback URL) and press Enter:"
    read -r code || { touch "$root/cancelled"; echo "Error: login cancelled: no authorization code was entered" >&2; exit 1; }
    test "$code" != "$name-code" || touch "$root/$name.ok"
    exit 0 ;;
  *) exit 3 ;;
esac
"#;

#[test]
#[ignore]
fn manual_sign_in_is_scoped_and_verified() -> Result<()> {
    let fixture = Fixture::start_with("si", "60000", |root| {
        let bin = root.canonicalize()?.join("bin");
        fs::create_dir(&bin)?;
        fs::create_dir(root.join("user"))?;
        for (name, body) in [
            ("agy", AGY),
            ("codex", "#!/bin/sh\nexit 1"),
            ("claude", "#!/bin/sh\nexit 1"),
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
    })?;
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
