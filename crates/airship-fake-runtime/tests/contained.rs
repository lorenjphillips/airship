use serde_json::{Value, json};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use xtask::safety::Fixture;

type Result<T> = io::Result<T>;

fn require(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}

fn quote(value: &Path) -> String {
    format!("'{}'", value.display().to_string().replace('\'', "'\\''"))
}

fn scenario(fixture: &Fixture, runtime: &str, steps: Value) -> Value {
    json!({"fixture_root":fixture.root(),"runtime":runtime,"session_id":"session-fixture",
        "receipt":"receipt.json","transcript":"sessions/session.jsonl",
        "clock":(0..100).map(|n| format!("2026-01-01T00:00:{:02}.000Z",n % 60)).collect::<Vec<_>>(),
        "deadline_ms":3000,"steps":steps})
}

fn records(fixture: &Fixture) -> Result<Vec<Value>> {
    fs::read_to_string(fixture.root().join("home/sessions/session.jsonl"))?
        .lines()
        .map(|line| serde_json::from_str(line).map_err(io::Error::other))
        .collect()
}

fn new_fixture() -> Result<Fixture> {
    Fixture::new(&[
        PathBuf::from(env!("CARGO_BIN_EXE_airship-fake-runtime")),
        PathBuf::from("/bin/sh"),
        PathBuf::from("/bin/bash"),
        PathBuf::from("/bin/sleep"),
    ])
}

fn run(fixture: &Fixture, scenario: &Value, args: &[&str]) -> Result<std::process::ExitStatus> {
    let path = fixture.root().join("scenario.json");
    fs::write(&path, serde_json::to_vec(scenario)?)?;
    let mut argv = vec![OsString::from("--scenario"), path.into_os_string()];
    argv.extend(args.iter().map(OsString::from));
    fixture.run(
        Path::new(env!("CARGO_BIN_EXE_airship-fake-runtime")).as_os_str(),
        &argv,
        Duration::from_secs(5),
    )
}

fn faults() -> Result<()> {
    for (step, code) in [
        (json!({"action":"crash","code":42}), 42),
        (json!({"action":"hang"}), 124),
        (json!({"action":"exit","code":17,"delay_ms":80}), 17),
    ] {
        let fixture = new_fixture()?;
        let mut data = scenario(
            &fixture,
            "claude",
            json!([
                {"action":"assistant","text":"before"},step,{"action":"assistant","text":"after"}
            ]),
        );
        data["deadline_ms"] = json!(250);
        let started = std::time::Instant::now();
        require(
            run(&fixture, &data, &[])?.code() == Some(code),
            "fault exit mismatch",
        )?;
        require(
            records(&fixture)?.len() == 1,
            "crash/hang/exit executed a later step",
        )?;
        if code == 17 {
            require(
                started.elapsed() >= Duration::from_millis(80),
                "exit was not delayed",
            )?;
        }
        fixture.cleanup()?;
    }
    let fixture = new_fixture()?;
    let data = scenario(
        &fixture,
        "claude",
        json!([
            {"action":"assistant","text":"complete"},{"action":"partial","text":"incomplete","bytes":13}
        ]),
    );
    require(run(&fixture, &data, &[])?.success(), "partial fault failed")?;
    let bytes = fs::read(fixture.root().join("home/sessions/session.jsonl"))?;
    let lines = bytes.split(|b| *b == b'\n').collect::<Vec<_>>();
    require(
        lines.len() == 2 && lines[1].len() == 13,
        "partial record bytes mismatch",
    )?;
    require(
        serde_json::from_slice::<Value>(lines[1]).is_err(),
        "partial record unexpectedly valid",
    )?;
    fixture.cleanup()?;
    for fault in ["rotate", "truncate"] {
        let fixture = new_fixture()?;
        let data = scenario(
            &fixture,
            "claude",
            json!([
                {"action":"assistant","text":"before"},{"action":fault},{"action":"assistant","text":"after"}
            ]),
        );
        require(
            run(&fixture, &data, &[])?.success(),
            "rotation/truncation failed",
        )?;
        let rows = records(&fixture)?;
        require(
            rows.len() == 1 && rows[0]["message"]["content"][0]["text"] == "after",
            "old transcript survived",
        )?;
        if fault == "rotate" {
            let old =
                fs::read_to_string(fixture.root().join("home/sessions/session.jsonl.rotated"))?;
            require(
                old.contains("before") && !old.contains("after"),
                "rotation lost old bytes",
            )?;
        }
        fixture.cleanup()?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn signals() -> Result<()> {
    let fixture = new_fixture()?;
    let data = scenario(
        &fixture,
        "claude",
        json!([
            {"action":"ignore_sigterm","ms":600},{"action":"screen","screen":{"kind":"ready"}},
            {"action":"sleep","ms":400},{"action":"assistant","text":"survived"},{"action":"hang"}
        ]),
    );
    fs::write(
        fixture.root().join("scenario.json"),
        serde_json::to_vec(&data)?,
    )?;
    let script = format!(
        "{} --scenario {} > {} &\npid=$!\ni=0\nwhile [ ! -s {} ] && [ $i -lt 100 ]; do /bin/sleep 0.01; i=$((i+1)); done\nkill -TERM \"$pid\"\n/bin/sleep 0.8\nkill -TERM \"$pid\"\nwait \"$pid\"\n[ $? -eq 143 ]\n",
        quote(Path::new(env!("CARGO_BIN_EXE_airship-fake-runtime"))),
        quote(&fixture.root().join("scenario.json")),
        quote(&fixture.root().join("screen")),
        quote(&fixture.root().join("screen"))
    );
    let measured = fixture.run_measured(
        Path::new("/bin/sh").as_os_str(),
        &["-c".into(), script.into()],
        Duration::from_secs(5),
    )?;
    require(measured.status.success(), "SIGTERM window did not expire")?;
    require(
        records(&fixture)?[0]["message"]["content"][0]["text"] == "survived",
        "SIGTERM was not ignored",
    )?;
    fixture.cleanup()
}

fn native_records_and_hooks() -> Result<()> {
    for runtime in ["claude", "codex"] {
        let fixture = new_fixture()?;
        let mut data = scenario(
            &fixture,
            runtime,
            json!([
                {"action":"hook","event":"SessionStart"},
                {"action":"input"},{"action":"hook","event":"UserPromptSubmit"},
                {"action":"assistant","text":"reply"},{"action":"hook","event":"Stop"},
                {"action":"hook","event":"SessionEnd"}
            ]),
        );
        let hook = fixture.root().join("hook.sh");
        fs::write(
            &hook,
            "IFS= read -r payload\nprintf '%s\\n' \"$payload\" >> hooks.jsonl\ncase \"$1\" in\nSessionStart) printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"SessionStart\",\"additionalContext\":\"context\"}}';;\nStop) printf '%s' '{\"decision\":\"block\",\"reason\":\"continue exactly\"}';;\nesac\n",
        )?;
        let mut settings = json!({"hooks":{}});
        for event in ["SessionStart", "UserPromptSubmit", "Stop", "SessionEnd"] {
            if runtime == "claude" {
                settings["hooks"][event] = json!([{"hooks":[{"type":"command","command":format!("/bin/sh {} {event}",quote(&hook)),"timeout":2}]}]);
            } else {
                data["hooks"][event] = json!(["/bin/sh", hook, event]);
            }
        }
        fs::write(
            fixture.root().join("settings.json"),
            serde_json::to_vec(&settings)?,
        )?;
        fs::write(
            fixture.root().join("scenario.json"),
            serde_json::to_vec(&data)?,
        )?;
        let script = format!(
            "printf '  exact input  \\n' | {} --scenario {} --session-id session-fixture --model fixture-model --effort high --permission-mode acceptEdits --settings settings.json",
            quote(Path::new(env!("CARGO_BIN_EXE_airship-fake-runtime"))),
            quote(&fixture.root().join("scenario.json"))
        );
        require(
            fixture
                .run(
                    Path::new("/bin/sh").as_os_str(),
                    &["-c".into(), script.into()],
                    Duration::from_secs(5),
                )?
                .success(),
            "native record/hook run failed",
        )?;
        let rows = records(&fixture)?;
        let messages = rows
            .iter()
            .filter(|row| row.get("fake_sequence").is_some())
            .collect::<Vec<_>>();
        require(messages.len() == 4, "hook responses were not consumed")?;
        let text = if runtime == "claude" {
            &messages[1]["message"]["content"][0]["text"]
        } else {
            &messages[1]["payload"]["content"][0]["text"]
        };
        require(text == "  exact input  ", "input whitespace changed")?;
        require(
            messages[0]["timestamp"]
                == if runtime == "claude" {
                    "2026-01-01T00:00:00.000Z"
                } else {
                    "2026-01-01T00:00:01.000Z"
                },
            "injected clock not used",
        )?;
        require(
            messages.last().is_some_and(|row| row["fake_sequence"] == 4),
            "message ids not stable",
        )?;
        let hooks = fs::read_to_string(fixture.root().join("hooks.jsonl"))?
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<serde_json::Result<Vec<_>>>()?;
        require(
            hooks.len() == 4
                && hooks[1]["prompt"] == "  exact input  "
                && hooks[2]["last_assistant_message"] == "reply",
            "hook payload mismatch",
        )?;
        fixture.cleanup()?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn tmux() -> Result<()> {
    let tmux = PathBuf::from("/opt/homebrew/bin/tmux");
    let fixture = Fixture::new(&[
        PathBuf::from(env!("CARGO_BIN_EXE_airship-fake-runtime")),
        PathBuf::from("/bin/sh"),
        PathBuf::from("/bin/bash"),
        PathBuf::from("/bin/sleep"),
        tmux.clone(),
    ])?;
    let data = scenario(
        &fixture,
        "claude",
        json!([
            {"action":"screen","screen":{"kind":"ready"}},{"action":"input"},
            {"action":"assistant","text":"tmux reply"},{"action":"screen","screen":{"kind":"dialog","text":"Do you want to proceed?","options":["Yes","No"]}},
            {"action":"sleep","ms":1200}
        ]),
    );
    fs::write(
        fixture.root().join("scenario.json"),
        serde_json::to_vec(&data)?,
    )?;
    let config = fixture.root().join("tmux.conf");
    let socket = fixture.root().join("run/tmux.sock");
    let runtime_command = format!(
        "{} --scenario {} --session-id session-fixture --permission-mode acceptEdits --model fixture-model --effort high",
        quote(Path::new(env!("CARGO_BIN_EXE_airship-fake-runtime"))),
        quote(&fixture.root().join("scenario.json"))
    );
    fs::write(
        &config,
        format!(
            "set -g default-shell /bin/sh\nnew-session -d -s fixture -x 100 -y 30 -e AIRSHIP_LAUNCH=launch-fixture {}\nset -g exit-empty on\n",
            runtime_command
        ),
    )?;
    let capture = fixture.root().join("capture");
    let client = format!("{} -S {}", quote(&tmux), quote(&socket));
    let script = format!(
        "(\ni=0\nwhile [ $i -lt 100 ]; do\n {client} capture-pane -p -t fixture > {capture} 2>> {errors}\n IFS= read -r first < {capture}\n case \"$first\" in *synthetic*) break;; esac\n /bin/sleep 0.01\n i=$((i+1))\ndone\n{client} send-keys -t fixture -l 'typed in tmux'\n{client} send-keys -t fixture Enter\n/bin/sleep 0.2\n{client} capture-pane -p -t fixture > {capture}\n) &\nexec {client} -vv -D -f {config}\n",
        capture = quote(&capture),
        errors = quote(&fixture.root().join("client-errors")),
        config = quote(&config)
    );
    let measured = fixture.run_measured(
        Path::new("/bin/sh").as_os_str(),
        &["-c".into(), script.into()],
        Duration::from_secs(6),
    )?;
    require(measured.status.success(), "contained tmux server failed")?;
    let screen = fs::read_to_string(capture)?;
    require(
        screen.contains("Do you want to proceed?")
            && screen.contains("fingerprint:")
            && screen.contains("1. Yes"),
        "tmux screen mismatch",
    )?;
    let rows = records(&fixture)?;
    require(
        rows.len() == 2
            && rows[0]["message"]["content"][0]["text"] == "typed in tmux"
            && rows[1]["message"]["content"][0]["text"] == "tmux reply",
        "tmux transcript mismatch",
    )?;
    let receipt: Value = serde_json::from_slice(&fs::read(fixture.root().join("receipt.json"))?)?;
    require(
        receipt["env"]["AIRSHIP_TEST_NO_SERVICES"] == "1"
            && receipt["env"]["AIRSHIP_LAUNCH"] == "launch-fixture"
            && receipt["env"]["HOME"] == fixture.root().join("home").to_string_lossy().as_ref(),
        "receipt fixture environment mismatch",
    )?;
    require(
        receipt["argv"]
            .as_array()
            .is_some_and(|args| args.iter().any(|v| v == "--permission-mode")),
        "launch argv missing from receipt",
    )?;
    fixture.cleanup()
}

fn receipt_and_refusals() -> Result<()> {
    let fixture = new_fixture()?;
    let mut data = scenario(
        &fixture,
        "claude",
        json!([{"action":"assistant","text":"first"}]),
    );
    require(
        run(&fixture, &data, &["--session-id", "session-fixture"])?.success(),
        "initial transcript failed",
    )?;
    data["steps"] = json!([{"action":"assistant","text":"resumed"}]);
    require(
        run(&fixture, &data, &["--resume", "session-fixture"])?.success(),
        "resume failed",
    )?;
    let rows = records(&fixture)?;
    require(
        rows.len() == 2
            && rows[0]["uuid"] != rows[1]["uuid"]
            && rows[1]["timestamp"] == "2026-01-01T00:00:01.000Z",
        "resume lost identity or clock",
    )?;
    let receipt: Value = serde_json::from_slice(&fs::read(fixture.root().join("receipt.json"))?)?;
    require(receipt["resumed"] == true, "resume not recorded")?;
    let argv = receipt["argv"]
        .as_array()
        .ok_or_else(|| io::Error::other("argv missing"))?;
    let exact = argv
        .iter()
        .map(|v| {
            v.as_str()
                .map(|s| s.as_bytes().to_vec())
                .ok_or_else(|| io::Error::other("invalid argv"))
        })
        .collect::<Result<Vec<_>>>()?;
    require(
        serde_json::from_value::<Vec<Vec<u8>>>(receipt["argv_bytes"].clone())? == exact,
        "receipt argv bytes changed",
    )?;
    fixture.cleanup()?;
    let fixture = new_fixture()?;
    let data = scenario(
        &fixture,
        "claude",
        json!([{"action":"assistant","text":"must not write"}]),
    );
    let scenario_path = fixture.root().join("scenario.json");
    fs::write(&scenario_path, serde_json::to_vec(&data)?)?;
    let script = format!(
        "unset AIRSHIP_TEST_NO_SERVICES; exec {} --scenario {}",
        quote(Path::new(env!("CARGO_BIN_EXE_airship-fake-runtime"))),
        quote(&scenario_path)
    );
    require(
        fixture
            .run(
                Path::new("/bin/sh").as_os_str(),
                &["-c".into(), script.into()],
                Duration::from_secs(2),
            )?
            .code()
            == Some(2),
        "missing safety flag not refused",
    )?;
    require(
        !fixture.root().join("receipt.json").exists(),
        "unsafe launch wrote receipt",
    )?;
    require(
        run(&fixture, &data, &["--session-id", "different-session"])?.code() == Some(2),
        "mismatched session not refused",
    )?;
    require(
        !fixture.root().join("receipt.json").exists(),
        "mismatched session wrote receipt",
    )?;
    fixture.cleanup()?;
    let fixture = new_fixture()?;
    let protected = new_fixture()?;
    std::os::unix::fs::symlink(protected.root(), fixture.root().join("home/escape"))?;
    let mut data = scenario(&fixture, "claude", json!([]));
    data["transcript"] = json!("escape/forbidden.jsonl");
    require(
        run(&fixture, &data, &[])?.code() == Some(2),
        "symlink escape not refused",
    )?;
    require(
        !protected.root().join("forbidden.jsonl").exists(),
        "symlink escape wrote outside fixture",
    )?;
    fixture.cleanup()?;
    protected.cleanup()
}

#[cfg(target_os = "macos")]
fn scripted_tui() -> Result<()> {
    for emulation in ["", "claude", "codex"] {
        let fixture = new_fixture()?;
        let directory = fixture.root().join("home/stub-unit");
        let emulate = if emulation.is_empty() {
            String::new()
        } else {
            format!(" --emulate {emulation}")
        };
        let prompt = "@reply synthetic reply\n@tokens 12345\n@draft unsent text";
        let script = format!(
            "export AIRSHIP_STUB_UNIT_DIR={}\nprintf '\\033[200~@reply synthetic reply\\n@tokens 12345\\n@draft unsent text\\033[201~\\r\\003' | {} _stub-tui{emulate} --session-id 00000000-0000-4000-8000-000000000001",
            quote(&directory),
            quote(Path::new(env!("CARGO_BIN_EXE_airship-fake-runtime")))
        );
        let measured = fixture.run_measured(
            Path::new("/bin/sh").as_os_str(),
            &["-c".into(), script.into()],
            Duration::from_secs(5),
        )?;
        require(measured.status.success(), "scripted TUI failed")?;
        require(
            measured.stdout.starts_with(b"\x1b[?2004h"),
            "TUI output used an envelope",
        )?;
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        require(
            state["received"] == 1 && state["tokens"] == 12345 && state["draft"] == "unsent text",
            "scripted TUI state mismatch",
        )?;
        let received: Value = serde_json::from_str(
            fs::read_to_string(directory.join("stub-received.jsonl"))?.trim(),
        )?;
        require(
            received["text"] == prompt,
            "bracketed paste changed received bytes",
        )?;
        fixture.cleanup()?;
    }
    for (prompt, expected, draft) in [
        ("@dialog permission\\r2\\003", 1, ""),
        ("@nosubmit\\rdraft text\\r\\003", 1, "draft text"),
    ] {
        let fixture = new_fixture()?;
        let directory = fixture.root().join("home/stub-unit");
        let script = format!(
            "export AIRSHIP_STUB_UNIT_DIR={}\nprintf '{prompt}' | {} _stub-tui --session-id fixture-session",
            quote(&directory),
            quote(Path::new(env!("CARGO_BIN_EXE_airship-fake-runtime")))
        );
        require(
            fixture
                .run_measured(
                    Path::new("/bin/sh").as_os_str(),
                    &["-c".into(), script.into()],
                    Duration::from_secs(5),
                )?
                .status
                .success(),
            "scripted dialog/draft failed",
        )?;
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        require(
            state["received"] == expected && state["draft"] == draft,
            "dialog/draft receipt mismatch",
        )?;
        if prompt.starts_with("@dialog") {
            require(
                state["choices"][0]["choice"] == 2,
                "dialog choice was not retained",
            )?;
        }
        fixture.cleanup()?;
    }
    let fixture = new_fixture()?;
    let directory = fixture.root().join("home/stub-unit");
    let script = format!(
        "export AIRSHIP_STUB_UNIT_DIR={}\nexec {} _stub-tui --emulate codex exec --session-id 00000000-0000-4000-8000-000000000002 '@exit 17'",
        quote(&directory),
        quote(Path::new(env!("CARGO_BIN_EXE_airship-fake-runtime")))
    );
    let measured = fixture.run_measured(
        Path::new("/bin/sh").as_os_str(),
        &["-c".into(), script.into()],
        Duration::from_secs(5),
    )?;
    require(
        measured.status.code() == Some(17),
        "TUI exit code was not native",
    )?;
    let first: Value = serde_json::from_slice(
        measured
            .stdout
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default(),
    )?;
    require(
        first["type"] == "thread.started" && first.get("schema").is_none(),
        "headless emulation used an envelope",
    )?;
    fixture.cleanup()
}

fn capture_tui(socket: &str) -> Result<()> {
    use airship_engine::host::tmux::{Client, Socket};
    let environment = [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "TERM",
        "TMPDIR",
        "TMUX_TMPDIR",
        "AIRSHIP_HOME",
        "AIRSHIP_TEST_NO_SERVICES",
    ]
    .into_iter()
    .filter_map(|key| std::env::var_os(key).map(|value| (key.into(), value)))
    .collect();
    let server = Client::new(
        "/opt/homebrew/bin/tmux".into(),
        Socket::Path(socket.into()),
        environment,
    )
    .map_err(io::Error::other)?
    .foreign();
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    loop {
        if let Ok(panes) = server.panes()
            && let Some(pane) = panes.first()
        {
            let plain = server
                .capture(&pane.id, 40, false)
                .map_err(io::Error::other)?;
            if plain.contains("Try a synthetic prompt") {
                let escaped = server
                    .capture_with_escapes(&pane.id, 40, false, true)
                    .map_err(io::Error::other)?;
                require(
                    !plain.contains('\x1b') && escaped.contains('\x1b'),
                    "capture did not distinguish SGR preservation",
                )?;
                return Ok(());
            }
        }
        require(
            std::time::Instant::now() < deadline,
            "scripted TUI capture timed out",
        )?;
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(target_os = "macos")]
fn scripted_tui_tmux() -> Result<()> {
    let tmux = PathBuf::from("/opt/homebrew/bin/tmux");
    let fixture = Fixture::new(&[
        tmux.clone(),
        PathBuf::from(env!("CARGO_BIN_EXE_airship-fake-runtime")),
        PathBuf::from("/bin/sh"),
        PathBuf::from("/bin/bash"),
        PathBuf::from("/bin/sleep"),
    ])?;
    let socket = fixture.root().join("run/tmux.sock");
    let config = fixture.root().join("tmux.conf");
    let candidate = PathBuf::from(env!("CARGO_BIN_EXE_airship-fake-runtime"));
    let entry = format!(
        "export AIRSHIP_STUB_UNIT_DIR={}; exec {} _stub-tui --session-id fixture-session",
        quote(&fixture.root().join("home/stub-unit")),
        quote(&candidate)
    );
    fs::write(
        &config,
        format!(
            "set -g default-shell /bin/sh\nnew-session -d -s fixture -x 100 -y 30 /bin/sh -c {}\nset -g exit-empty on\n",
            quote(Path::new(&entry))
        ),
    )?;
    let script = format!(
        "(\n{} capture-tui {}\nresult=$?\n{} -S {} send-keys -t fixture C-c\nexit $result\n) &\nprobe=$!\n{} -D -f {} -S {}\nwait $probe\n",
        quote(&std::env::current_exe()?),
        quote(&socket),
        quote(&tmux),
        quote(&socket),
        quote(&tmux),
        quote(&config),
        quote(&socket)
    );
    let output = fixture.run_measured(
        Path::new("/bin/sh").as_os_str(),
        &["-c".into(), script.into()],
        Duration::from_secs(7),
    )?;
    require(
        output.status.success(),
        &format!(
            "contained scripted TUI capture failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    )?;
    fixture.cleanup()
}

fn suite() -> Result<()> {
    faults()?;
    native_records_and_hooks()?;
    receipt_and_refusals()?;
    #[cfg(target_os = "macos")]
    {
        signals()?;
        tmux()?;
        scripted_tui()?;
        scripted_tui_tmux()?;
    }
    #[cfg(not(target_os = "macos"))]
    return Err(io::Error::other(
        "PENDING: signal and tmux acceptance requires macOS fixture runner",
    ));
    #[cfg(target_os = "macos")]
    Ok(())
}

fn main() -> ExitCode {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let result = match args.first().map(String::as_str) {
        Some("safety-launch") => xtask::safety::launch(&args[1..]),
        Some("faults") => faults(),
        Some("native-hooks") => native_records_and_hooks(),
        Some("receipt-refusals") => receipt_and_refusals(),
        #[cfg(target_os = "macos")]
        Some("signals") => signals(),
        #[cfg(target_os = "macos")]
        Some("tmux") => tmux(),
        #[cfg(target_os = "macos")]
        Some("scripted-tui") => scripted_tui(),
        #[cfg(target_os = "macos")]
        Some("scripted-tui-tmux") => scripted_tui_tmux(),
        Some("capture-tui") => args
            .get(1)
            .ok_or_else(|| io::Error::other("missing disposable socket"))
            .and_then(|socket| capture_tui(socket)),
        #[cfg(target_os = "macos")]
        Some("safety-measure") => xtask::safety::measure(&args[1..]),
        _ => suite(),
    };
    match result {
        Ok(()) => {
            println!(
                "contained fake-runtime case passed: {}",
                args.first().map_or("all", String::as_str)
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
