use crate::safety::Fixture;
use airship_engine::host::{
    process::{NativeProcessInspector, ProcessInspector},
    tmux::{Client, Error, Socket},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

fn require(value: bool, message: &str) -> io::Result<()> {
    if value {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}
fn error(value: impl std::fmt::Display) -> io::Error {
    io::Error::other(value.to_string())
}
fn binary() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?
        .parent()
        .ok_or_else(|| error("missing executable parent"))?
        .join("airship-fake-runtime"))
}
pub fn run_suite() -> io::Result<()> {
    let tmux = PathBuf::from("/opt/homebrew/bin/tmux");
    require(tmux.is_file(), "PENDING: tmux unavailable")?;
    let fake = binary()?;
    require(
        fake.is_file(),
        "build airship-fake-runtime before test-tmux",
    )?;
    let fixture = Fixture::new(&[
        tmux.clone(),
        fake.clone(),
        PathBuf::from("/bin/sh"),
        PathBuf::from("/bin/bash"),
    ])?;
    let exe = std::env::current_exe()?;
    let result = fixture.run_measured(
        exe.as_os_str(),
        &[
            "tmux-scenario".into(),
            tmux.into_os_string(),
            fake.into_os_string(),
        ],
        Duration::from_secs(35),
    )?;
    if !result.status.success() {
        return Err(error(format!(
            "contained tmux scenario failed: {}; {}; evidence {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr),
            fixture.root().display()
        )));
    }
    fixture.cleanup()?;
    println!("tmux macOS acceptance passed; Linux PENDING");
    Ok(())
}
fn wait<T>(mut check: impl FnMut() -> io::Result<Option<T>>) -> io::Result<T> {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(value) = check()? {
            return Ok(value);
        }
        require(Instant::now() < until, "tmux observation timeout")?;
        thread::sleep(Duration::from_millis(20));
    }
}
pub fn scenario(args: &[String]) -> io::Result<()> {
    require(args.len() == 2, "invalid tmux scenario args")?;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| error("missing HOME"))?)
        .canonicalize()?;
    let root = home.parent().ok_or_else(|| error("missing fixture root"))?;
    require(
        root.file_name()
            .is_some_and(|v| v.to_string_lossy().starts_with("as-safe-")),
        "invalid fixture root",
    )?;
    require(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "missing service guard",
    )?;
    let socket = PathBuf::from(
        std::env::var_os("AIRSHIP_TMUX_SOCKET").ok_or_else(|| error("missing explicit socket"))?,
    );
    require(
        socket == root.join("run/tmux.sock") && !socket.exists(),
        "socket outside disposable fixture",
    )?;
    require(std::env::var_os("TMUX").is_none(), "inherited caller TMUX")?;
    let keys = [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "TMPDIR",
        "TMUX_TMPDIR",
        "AIRSHIP_HOME",
        "AIRSHIP_TEST_NO_SERVICES",
    ];
    let environment: BTreeMap<OsString, OsString> = keys
        .iter()
        .filter_map(|key| std::env::var_os(key).map(|value| ((*key).into(), value)))
        .collect();
    let config = root.join("tmux.conf");
    fs::write(
        &config,
        "set -g default-shell /bin/sh\nset -g exit-empty off\n",
    )?;
    let mut server_command = std::process::Command::new(&args[0]);
    server_command
        .args([
            "-S",
            socket.to_str().ok_or_else(|| error("non UTF-8 socket"))?,
            "-D",
            "-f",
            config.to_str().ok_or_else(|| error("non UTF-8 config"))?,
        ])
        .env_clear()
        .envs(&environment)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    let _server = crate::safety::OwnedChild::spawn(&mut server_command)?;
    wait(|| Ok(socket.exists().then_some(())))?;
    let managed = Client::new(PathBuf::from(&args[0]), Socket::Path(socket), environment)
        .map_err(error)?
        .managed();
    let scenario = json!({"fixture_root":root,"runtime":"claude","session_id":"session-fixture","receipt":"receipt.json","transcript":"sessions/session.jsonl","clock":["2026-01-01T00:00:00.000Z","2026-01-01T00:00:01.000Z"],"deadline_ms":10000,"steps":[{"action":"screen","screen":{"kind":"ready"}},{"action":"input"},{"action":"assistant","text":"received"},{"action":"exit","code":0,"delay_ms":100}]});
    let path = root.join("scenario.json");
    fs::write(&path, serde_json::to_vec(&scenario)?)?;
    let argv = vec![
        args[1].clone(),
        "--scenario".into(),
        path.display().to_string(),
    ];
    managed
        .new_session("fixture", "launch-fixture", &argv)
        .map_err(error)?;
    require(
        managed.launch_receipt("fixture").map_err(error)? == "launch-fixture",
        "launch receipt mismatch",
    )?;
    let duplicate = managed.new_session("fixture", "launch-fixture", &argv);
    if !matches!(duplicate, Err(Error::DuplicateSession)) {
        let panes = managed.read().panes();
        let capture = panes
            .as_ref()
            .ok()
            .and_then(|rows| rows.first())
            .map(|p| managed.read().capture(&p.id, 40, false));
        return Err(error(format!(
            "duplicate session not refused: {duplicate:?}; panes {panes:?}; capture {capture:?}"
        )));
    }
    let pane = managed
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .next()
        .ok_or_else(|| error("no pane"))?;
    let owned = managed
        .own(
            &pane.id,
            "fixture",
            "launch-fixture",
            NativeProcessInspector.inspect(pane.pid)?.identity,
        )
        .map_err(error)?;
    wait(|| {
        Ok(managed
            .read()
            .capture(&pane.id, 40, false)
            .map_err(error)?
            .contains("synthetic session")
            .then_some(()))
    })?;
    require(
        matches!(
            managed.send_literal(&owned, "forbidden", || Err(Error::GateClosed)),
            Err(Error::GateClosed)
        ),
        "closed gate sent text",
    )?;
    let text = "  exact λ ; $ literal\tfinal;";
    managed
        .send_literal(&owned, text, || Ok(()))
        .map_err(error)?;
    managed
        .send_key(&owned, "Enter", || Ok(()))
        .map_err(error)?;
    wait(|| {
        Ok(managed
            .read()
            .panes()
            .map_err(error)?
            .iter()
            .any(|p| p.id == pane.id && p.dead)
            .then_some(()))
    })?;
    let rows: Vec<Value> = fs::read_to_string(home.join("sessions/session.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?;
    require(
        rows.len() == 2 && rows[0]["message"]["content"][0]["text"] == text,
        "literal input was changed or duplicated",
    )?;
    let receipt: Value = serde_json::from_slice(&fs::read(root.join("receipt.json"))?)?;
    require(
        receipt["env"]["AIRSHIP_LAUNCH"] == "launch-fixture"
            && receipt["env"]["AIRSHIP_TEST_NO_SERVICES"] == "1"
            && receipt["env"]["HOME"] == home.display().to_string(),
        "pane birth environment mismatch",
    )?;
    require(
        managed.kill(&owned).is_err(),
        "dead identity authorized kill",
    )?;
    let mut active = scenario.clone();
    active["receipt"] = json!("active-receipt.json");
    active["transcript"] = json!("sessions/active.jsonl");
    active["steps"] = json!([{"action":"screen","screen":{"kind":"ready"}}, {"action":"hang"}]);
    let active_path = root.join("active.json");
    fs::write(&active_path, serde_json::to_vec(&active)?)?;
    let active_argv = vec![
        args[1].clone(),
        "--scenario".into(),
        active_path.display().to_string(),
    ];
    let mut client_recorded = false;
    managed
        .new_session_recorded("active", "launch-active", &active_argv, |identity| {
            client_recorded = identity.pid > 0 && !identity.boot_id.is_empty();
            Ok(())
        })
        .map_err(error)?;
    require(client_recorded, "launch client identity was not recorded")?;
    let active_pane = managed
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|p| p.session == "active")
        .ok_or_else(|| error("active pane missing"))?;
    let active_owned = managed
        .own(
            &active_pane.id,
            "active",
            "launch-active",
            NativeProcessInspector.inspect(active_pane.pid)?.identity,
        )
        .map_err(error)?;
    let mut wrong_identity = NativeProcessInspector.inspect(active_pane.pid)?.identity;
    wrong_identity.boot_id.push('x');
    require(
        managed
            .own(&active_pane.id, "active", "launch-active", wrong_identity)
            .is_err(),
        "changed identity accepted",
    )?;
    require(
        managed
            .own(
                &active_pane.id,
                "active",
                "wrong-launch",
                NativeProcessInspector.inspect(active_pane.pid)?.identity,
            )
            .is_err(),
        "mismatched launch accepted",
    )?;
    managed
        .respawn(&active_owned, &active_argv)
        .map_err(error)?;
    require(
        managed.kill(&active_owned).is_err(),
        "stale process identity killed a respawn",
    )?;
    let replacement = managed
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|p| p.id == active_pane.id)
        .ok_or_else(|| error("respawned pane missing"))?;
    let replacement_owned = managed
        .own(
            &replacement.id,
            "active",
            "launch-active",
            NativeProcessInspector.inspect(replacement.pid)?.identity,
        )
        .map_err(error)?;
    managed.kill(&replacement_owned).map_err(error)?;
    fs::write(root.join("tmux-passed"), "passed")?;
    Ok(())
}
