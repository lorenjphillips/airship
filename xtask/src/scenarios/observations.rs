use super::units::{cli, quote, service, wait};
use crate::safety::{Fixture, OwnedChild};
use airship_engine::host::{
    process::{NativeProcessInspector, ProcessInspector},
    tmux::{Client, Hosting, Socket},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    io::Read,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
fn require(value: bool, message: &str) -> io::Result<()> {
    if value {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}
fn hook(
    airship: &Path,
    root: &Path,
    event: &str,
    body: &[u8],
    command: Option<&str>,
) -> io::Result<(i32, Vec<u8>, Vec<u8>)> {
    static SERIAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let prefix = root.join(format!("hook-{}-{serial}", std::process::id()));
    let input = prefix.with_extension("input");
    let output = prefix.with_extension("stdout");
    let errors = prefix.with_extension("stderr");
    fs::write(&input, body)?;
    let mut child = Command::new(airship);
    child
        .args(["hook", "claude", event])
        .stdin(fs::File::open(input)?)
        .stdout(fs::File::create(&output)?)
        .stderr(fs::File::create(&errors)?);
    if let Some(command) = command {
        child.arg(format!("--statusline-command={command}"));
    }
    let status = OwnedChild::spawn(&mut child)?.wait(Duration::from_secs(8))?;
    Ok((
        status.code().unwrap_or(-1),
        fs::read(output)?,
        fs::read(errors)?,
    ))
}
pub fn run_suite() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let bin = exe
        .parent()
        .ok_or_else(|| io::Error::other("missing executable parent"))?;
    let airship = bin.join("airship");
    let fake = bin.join("airship-fake-runtime");
    let tmux = PathBuf::from("/opt/homebrew/bin/tmux");
    require(
        airship.is_file() && fake.is_file() && tmux.is_file(),
        "build fixture binaries before test-observations",
    )?;
    let mut fixture = Fixture::new(&[
        airship.clone(),
        fake.clone(),
        tmux.clone(),
        "/bin/sh".into(),
        "/bin/bash".into(),
        "/bin/cat".into(),
        "/usr/bin/env".into(),
        "/usr/sbin/lsof".into(),
        "/bin/sleep".into(),
    ])?;
    for (name, body) in [
        (
            "claude",
            format!(
                "#!/bin/sh\nexec {} --scenario {} \"$@\"\n",
                quote(&fake),
                quote(&fixture.root().join("runtime.json"))
            ),
        ),
        (
            "codex",
            format!("#!/bin/sh\nexec 9<> {}\nexec {} --scenario {} \"$@\"\n",quote(&fixture.root().join("home/.codex/sessions/rollout-fixture-abcdef01-1234-4234-8234-123456789abc.jsonl")),quote(&fake),quote(&fixture.root().join("codex.json"))),
        ),
        (
            "tmux",
            format!("#!/bin/sh\nexec {} -N \"$@\"\n", quote(&tmux)),
        ),
    ] {
        let path = fixture.root().join("bin").join(name);
        fs::write(&path, body)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        fixture.allow_fixture_executable(&path)?;
    }
    let probe = fixture.run_measured(
        exe.as_os_str(),
        &["observations-scenario".into(), "--environment".into()],
        Duration::from_secs(5),
    )?;
    require(
        probe.status.success(),
        "observation environment probe failed",
    )?;
    let environment: BTreeMap<String, String> = serde_json::from_slice(&probe.stdout)?;
    let profiles: Vec<_> = fs::read_dir(fixture.root())?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?
        .into_iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "sb"))
        .collect();
    require(profiles.len() == 1, "ambiguous observation profile")?;
    let profile = fixture.root().join("observations.sb");
    fs::write(
        &profile,
        format!(
            "{}\n(allow file-write* (literal \"/dev/null\"))\n(allow signal (target same-sandbox))\n",
            fs::read_to_string(&profiles[0])?
        ),
    )?;
    let stdout = fixture.root().join("scenario.stdout");
    let stderr = fixture.root().join("scenario.stderr");
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command
        .arg("-f")
        .arg(profile)
        .arg(&exe)
        .arg("observations-scenario")
        .arg(&airship)
        .arg(&tmux)
        .env_clear()
        .envs(environment)
        .current_dir(fixture.root())
        .stdin(Stdio::null())
        .stdout(fs::File::create(&stdout)?)
        .stderr(fs::File::create(&stderr)?);
    let status = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(100))?;
    require(
        status.success(),
        &format!(
            "observation scenario failed: {}; {}; evidence {}",
            fs::read_to_string(stdout)?,
            fs::read_to_string(stderr)?,
            fixture.root().display()
        ),
    )?;
    fixture.cleanup()?;
    println!(
        "contained hook authority, byte-exact StatusLine, service restart, rewrite and unreadable-transcript policy retry passed"
    );
    Ok(())
}
pub fn scenario(args: &[String]) -> io::Result<()> {
    if args.first().map(String::as_str) == Some("--environment") {
        println!(
            "{}",
            serde_json::to_string(&std::env::vars().collect::<BTreeMap<_, _>>())?
        );
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("--managed") {
        let root = PathBuf::from(
            args.get(1)
                .ok_or_else(|| io::Error::other("missing managed root"))?,
        );
        let airship = PathBuf::from(
            args.get(2)
                .ok_or_else(|| io::Error::other("missing managed binary"))?,
        );
        let mut body = Vec::new();
        io::stdin().read_to_end(&mut body)?;
        let payload: Value = serde_json::from_slice(&body)?;
        let result = hook(&airship, &root, "SessionStart", &body, None)?;
        require(
            result == (0, vec![], vec![]),
            "managed lifecycle output was not native and empty",
        )?;
        let usage = json!({"session_id":payload["session_id"],"context_window":{"context_window_size":200000,"current_usage":{"input_tokens":50000,"cache_read_input_tokens":2000}},"rate_limits":{"five_hour":{"used_percentage":12,"resets_at":1800000000}},"api_key":"synthetic-secret-must-not-survive"});
        let result = hook(
            &airship,
            &root,
            "StatusLine",
            &serde_json::to_vec(&usage)?,
            None,
        )?;
        require(
            result == (0, vec![], vec![]),
            "managed StatusLine leaked collector output",
        )?;
        return Ok(());
    }
    require(args.len() == 2, "invalid observation scenario arguments")?;
    require(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "service guard missing",
    )?;
    let home =
        PathBuf::from(std::env::var_os("HOME").ok_or_else(|| io::Error::other("missing HOME"))?)
            .canonicalize()?;
    let root = home
        .parent()
        .ok_or_else(|| io::Error::other("missing fixture root"))?;
    require(
        root.file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-")),
        "invalid observation fixture",
    )?;
    let airship = PathBuf::from(&args[0]);
    let tmux = PathBuf::from(&args[1]);
    let airship_home = PathBuf::from(
        std::env::var_os("AIRSHIP_HOME").ok_or_else(|| io::Error::other("missing service home"))?,
    );
    let socket = PathBuf::from(
        std::env::var_os("AIRSHIP_TMUX_SOCKET")
            .ok_or_else(|| io::Error::other("missing tmux socket"))?,
    );
    require(
        socket == root.join("run/tmux.sock") && !socket.exists(),
        "invalid disposable socket",
    )?;
    fs::set_permissions(&airship_home, fs::Permissions::from_mode(0o700))?;
    fs::write(airship_home.join("config.json"),json!({"self":"local","framework":"none","hosts":{"local":{"slots":4,"heavy_slots":2}},"tmux":{"watch":[]}}).to_string())?;
    let payload = json!({"session_id":"12345678-1234-4234-8234-123456789abc","transcript_path":home.join("missing.jsonl")});
    require(
        hook(&airship, root, "Stop", &serde_json::to_vec(&payload)?, None)? == (0, vec![], vec![]),
        "service outage hook was not inert",
    )?;
    for bytes in [
        b"\0\xff malformed\n".to_vec(),
        vec![b'x'; 600000],
        serde_json::to_vec(&payload)?,
    ] {
        let result = hook(
            &airship,
            root,
            "StatusLine",
            &bytes,
            Some("/bin/cat; printf '%s' synthetic-stderr >&2; exit 23"),
        )?;
        require(
            result == (23, bytes, b"synthetic-stderr".to_vec()),
            "StatusLine changed user stdin, output, errors or exit",
        )?;
    }
    require(
        hook(
            &airship,
            root,
            "StatusLine",
            b"{}",
            Some("/bin/sleep 2.2; printf finished; exit 7"),
        )? == (7, b"finished".to_vec(), vec![]),
        "StatusLine user command acquired a collector timeout",
    )?;
    let session = "12345678-1234-4234-8234-123456789abc";
    let project = airship_engine::runtimes::claude::session::project_key(root)
        .ok_or_else(|| io::Error::other("missing project key"))?;
    let transcript = PathBuf::from(".claude/projects")
        .join(project)
        .join(format!("{session}.jsonl"));
    fs::write(root.join("runtime.json"),json!({"fixture_root":root,"runtime":"claude","session_id":session,"receipt":"runtime-receipt.json","transcript":transcript,"clock":vec!["2026-01-01T00:00:00Z";32],"deadline_ms":60000,"hooks":{"SessionStart":[std::env::current_exe()?,"observations-scenario","--managed",root,&airship]},"steps":[{"action":"hook","event":"SessionStart"},{"action":"hook","event":"UserPromptSubmit"},{"action":"screen","screen":{"kind":"busy"}},{"action":"sleep","ms":700},{"action":"assistant","text":"Synthetic observed reply"},{"action":"hook","event":"Stop"},{"action":"screen","screen":{"kind":"ready"}},{"action":"hang"}]}).to_string())?;
    let tmux_config = root.join("tmux.conf");
    fs::write(
        &tmux_config,
        "set -g default-shell /bin/sh\nset -g exit-empty off\n",
    )?;
    let mut command = Command::new(&tmux);
    command
        .arg("-S")
        .arg(&socket)
        .args(["-D", "-f"])
        .arg(tmux_config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _server = OwnedChild::spawn(&mut command)?;
    wait(|| Ok(socket.exists().then_some(())))?;
    let environment: BTreeMap<OsString, OsString> = [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "TMPDIR",
        "TMUX_TMPDIR",
        "AIRSHIP_HOME",
        "AIRSHIP_TEST_NO_SERVICES",
    ]
    .iter()
    .filter_map(|key| std::env::var_os(key).map(|value| ((*key).into(), value)))
    .collect();
    let server = Client::new(tmux, Socket::Path(socket), environment)
        .map_err(io::Error::other)?
        .managed(Hosting::Unregistered);
    let mut daemon = service(&airship, root)?;
    cli(
        &airship,
        &[
            "start",
            "fixture",
            "--idle",
            "--resume",
            session,
            "--runtime",
            "claude",
            "--cwd",
            root.to_str()
                .ok_or_else(|| io::Error::other("invalid root"))?,
        ],
    )?;
    let before = wait(|| {
        let shown = cli(&airship, &["show", "fixture"])?;
        Ok((shown["unit"]["observation_complete"] == true
            && shown["unit"]["last_message"] == "Synthetic observed reply"
            && shown["unit"]["activity"] == "idle")
            .then_some(shown))
    })?;
    require(
        before["unit"]["ctx_window"] == 200000 && before["unit"]["ctx_tokens"].is_null(),
        "managed sanitized usage was lost",
    )?;
    let native_path = home.join(&transcript);
    let mut records = Vec::new();
    for line in fs::read_to_string(&native_path)?.lines() {
        let mut record: Value = serde_json::from_str(line)?;
        if record["type"] == "assistant" {
            record["message"]["usage"] =
                json!({"input_tokens":50000,"cache_read_input_tokens":2000,"output_tokens":300});
        }
        records.push(record.to_string());
    }
    fs::write(&native_path, format!("{}\n", records.join("\n")))?;
    wait(|| {
        Ok((cli(&airship, &["show", "fixture"])?["unit"]["ctx_tokens"] == 52000).then_some(()))
    })?;
    for suffix in ["state/control.sqlite3", "state/control.sqlite3-wal"] {
        if let Ok(bytes) = fs::read(airship_home.join(suffix)) {
            require(
                !bytes
                    .windows(b"synthetic-secret-must-not-survive".len())
                    .any(|window| window == b"synthetic-secret-must-not-survive"),
                "StatusLine persisted non-allowlisted payload",
            )?;
        }
    }
    let launch = before["unit"]["launch_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing launch"))?
        .to_owned();
    let pane = server
        .read()
        .panes()
        .map_err(io::Error::other)?
        .into_iter()
        .find(|pane| pane.unit == "fixture")
        .ok_or_else(|| io::Error::other("missing managed pane"))?;
    let identity = NativeProcessInspector.inspect(pane.pid)?.identity;
    let foreign = json!({"session_id":session,"transcript_path":home.join(&transcript)});
    require(
        hook(
            &airship,
            root,
            "UserPromptSubmit",
            &serde_json::to_vec(&foreign)?,
            None,
        )? == (0, vec![], vec![]),
        "foreign hook output",
    )?;
    require(
        cli(&airship, &["show", "fixture"])?["unit"]["activity"] == "idle",
        "foreign settings-copy hook updated state",
    )?;
    drop(daemon);
    daemon = service(&airship, root)?;
    let after = wait(|| {
        let shown = cli(&airship, &["show", "fixture"])?;
        Ok((shown["unit"]["observation_complete"] == true).then_some(shown))
    })?;
    require(
        after["unit"]["launch_id"] == launch
            && after["unit"]["last_message"] == "Synthetic observed reply",
        "service restart lost native observation",
    )?;
    require(
        NativeProcessInspector.inspect(pane.pid)?.identity == identity,
        "service restart replaced runtime",
    )?;
    let copied_settings = root.join("foreign-settings.json");
    fs::copy(
        airship_home
            .join("units/fixture")
            .join(&launch)
            .join("settings.json"),
        &copied_settings,
    )?;
    let foreign_scenario = root.join("foreign.json");
    fs::write(&foreign_scenario,json!({"fixture_root":root,"runtime":"claude","session_id":session,"receipt":"foreign-receipt.json","transcript":format!("foreign/{session}.jsonl"),"clock":["2026-01-01T00:00:00Z"],"steps":[{"action":"hook","event":"UserPromptSubmit"},{"action":"exit","code":0,"delay_ms":0}]}).to_string())?;
    let mut foreign_runtime = Command::new(
        airship
            .parent()
            .ok_or_else(|| io::Error::other("missing fixture binaries"))?
            .join("airship-fake-runtime"),
    );
    foreign_runtime
        .arg("--scenario")
        .arg(&foreign_scenario)
        .args(["--resume", session, "--settings"])
        .arg(copied_settings)
        .env("AIRSHIP_UNIT", "fixture")
        .env("AIRSHIP_LAUNCH", &launch)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    require(
        OwnedChild::spawn(&mut foreign_runtime)?
            .wait(Duration::from_secs(5))?
            .success(),
        "foreign resume fixture failed",
    )?;
    require(
        cli(&airship, &["show", "fixture"])?["unit"]["activity"] == "idle",
        "foreign resume hook changed managed activity",
    )?;
    let path = home.join(&transcript);
    let original = fs::read(&path)?;
    let rewritten = String::from_utf8(original.clone())
        .map_err(io::Error::other)?
        .replace("Synthetic observed reply", "Synthetic rewritten text");
    fs::write(&path, rewritten)?;
    wait(|| {
        let shown = cli(&airship, &["show", "fixture"])?;
        Ok((shown["unit"]["last_message"] == "Synthetic rewritten text"
            && shown["unit"]["observation_complete"] == true)
            .then_some(()))
    })?;
    let rewritten_bytes = fs::read(&path)?;
    let oversized = json!({"type":"assistant","uuid":"oversized-record","message":{"content":"x".repeat(1048577)}});
    let reachable = json!({"type":"assistant","uuid":"after-bound","sessionId":session,"message":{"content":"Following oversized record"}});
    {
        use std::io::Write;
        let mut file = fs::OpenOptions::new().append(true).open(&path)?;
        serde_json::to_writer(&mut file, &oversized)?;
        file.write_all(b"\n")?;
        serde_json::to_writer(&mut file, &reachable)?;
        file.write_all(b"\n")?;
    }
    wait(|| {
        let shown = cli(&airship, &["show", "fixture"])?;
        Ok(
            (shown["unit"]["last_message"] == "Following oversized record"
                && shown["unit"]["observation_complete"] == false
                && shown["unit"]["observation_diagnostic"]
                    .as_str()
                    .is_some_and(|value| value.contains("oversized")))
            .then_some(()),
        )
    })?;
    fs::write(&path, rewritten_bytes)?;
    wait(|| {
        let shown = cli(&airship, &["show", "fixture"])?;
        Ok((shown["unit"]["last_message"] == "Synthetic rewritten text"
            && shown["unit"]["observation_complete"] == true)
            .then_some(()))
    })?;
    fs::rename(&path, path.with_extension("hidden"))?;
    cli(
        &airship,
        &[
            "set",
            "fixture",
            "--model",
            "synthetic-model",
            "--apply",
            "idle",
        ],
    )?;
    std::thread::sleep(Duration::from_millis(800));
    let blocked = cli(&airship, &["show", "fixture"])?;
    require(
        blocked["unit"]["launch_id"] == launch && !blocked["unit"]["pending"].is_null(),
        "unreadable transcript lost process or pending policy",
    )?;
    require(
        NativeProcessInspector.inspect(pane.pid)?.identity == identity,
        "unreadable transcript stopped old runtime",
    )?;
    drop(daemon);
    daemon = service(&airship, root)?;
    let recovered = cli(&airship, &["show", "fixture"])?;
    require(
        recovered["unit"]["launch_id"] == launch && !recovered["unit"]["pending"].is_null(),
        "service restart discarded unreadable-transcript pending policy",
    )?;
    require(
        NativeProcessInspector.inspect(pane.pid)?.identity == identity,
        "pending-policy recovery replaced unreadable session",
    )?;
    fs::rename(path.with_extension("hidden"), &path)?;
    wait(|| {
        let shown = cli(&airship, &["show", "fixture"])?;
        Ok((shown["unit"]["launch_id"] != launch
            && shown["unit"]["pending"].is_null()
            && shown["unit"]["model"] == "synthetic-model")
            .then_some(()))
    })?;
    require(
        cli(&airship, &["show", "fixture"])?["unit"]["session_id"] == session,
        "idle policy changed native session",
    )?;
    require(
        hook(
            &airship,
            root,
            "UserPromptSubmit",
            &serde_json::to_vec(&foreign)?,
            None,
        )? == (0, vec![], vec![]),
        "old settings hook failed inert contract",
    )?;
    let codex_id = "abcdef01-1234-4234-8234-123456789abc";
    let codex_relative =
        PathBuf::from(".codex/sessions").join(format!("rollout-fixture-{codex_id}.jsonl"));
    let codex_path = home.join(&codex_relative);
    fs::create_dir_all(
        codex_path
            .parent()
            .ok_or_else(|| io::Error::other("missing rollout parent"))?,
    )?;
    fs::write(
        &codex_path,
        format!(
            "{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":codex_id,"cwd":root,"source":"cli"}}),
            json!({"type":"event_msg","timestamp":"2026-01-01T00:00:00Z","payload":{"type":"task_complete"}})
        ),
    )?;
    fs::write(root.join("codex.json"),json!({"fixture_root":root,"runtime":"codex","session_id":codex_id,"receipt":"codex-receipt.json","transcript":codex_relative,"clock":vec!["2026-01-01T00:00:00Z";32],"deadline_ms":60000,"steps":[{"action":"assistant","text":"Synthetic rollout reply"},{"action":"screen","screen":{"kind":"ready"}},{"action":"hang"}]}).to_string())?;
    cli(
        &airship,
        &[
            "start",
            "rollout",
            "--runtime",
            "codex",
            "--resume",
            codex_id,
            "--idle",
            "--cwd",
            root.to_str()
                .ok_or_else(|| io::Error::other("invalid root"))?,
        ],
    )?;
    wait(|| {
        let shown = cli(&airship, &["show", "rollout"])?;
        Ok((shown["unit"]["observation_complete"] == true
            && shown["unit"]["last_message"] == "Synthetic rollout reply")
            .then_some(()))
    })?;
    cli(&airship, &["stop", "rollout"])?;
    cli(&airship, &["stop", "fixture"])?;
    drop(daemon);
    Ok(())
}
