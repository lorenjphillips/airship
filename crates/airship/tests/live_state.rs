mod support;

#[path = "live_state/build_workspace.rs"]
mod build_workspace;
#[path = "live_state/compaction.rs"]
mod compaction;
#[path = "live_state/composer.rs"]
mod composer;
#[path = "live_state/handoff.rs"]
mod handoff;
#[path = "live_state/mid_turn.rs"]
mod mid_turn;
#[path = "live_state/proposals.rs"]
mod proposals;
#[path = "live_state/refresh.rs"]
mod refresh;
#[path = "live_state/resolver_workspace.rs"]
mod resolver_workspace;

use serde_json::Value;
use std::{
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use support::Fixture;

fn unit(fixture: &Fixture) -> Value {
    fixture.run(&["show", "probe"]).unwrap_or_default()["data"]["unit"].clone()
}

fn ready(fixture: &Fixture) -> Result<Value, Box<dyn std::error::Error>> {
    let start = Instant::now();
    loop {
        let row = unit(fixture);
        if row["activity"] == "idle" && row["observation_complete"] == true {
            return Ok(row);
        }
        if start.elapsed() > SETTLE {
            return Err(format!("unit did not become ready: {row}").into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

const SETTLE: Duration = Duration::from_secs(90);
const PUSH_BUDGET: Duration = Duration::from_secs(3);

#[test]
fn queue_and_activity_reach_a_routed_watcher_without_an_interval_tick()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = Fixture::start("live-watch", "250")?;
    let work = fixture.root.join("work");
    let started = fixture
        .run(&[
            "start",
            "probe",
            "--host",
            "local",
            "--runtime",
            "stub",
            "--cwd",
            work.to_str().ok_or("path")?,
            "--idle",
        ])
        .ok_or("start")?;
    assert_eq!(started["ok"], true, "{started}");
    ready(&fixture)?;
    let watcher = fixture.spawn(
        &[
            "status",
            "--host",
            "all",
            "--watch",
            "--interval",
            "20",
            "--json",
        ],
        Stdio::piped(),
    )?;
    let output = fixture.children[watcher]
        .stdout
        .take()
        .ok_or("watch output")?;
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if let Ok(value) = serde_json::from_str::<Value>(&line)
                && tx.send((Instant::now(), value)).is_err()
            {
                break;
            }
        }
    });
    rx.recv_timeout(Duration::from_secs(5))?;
    let sent = Instant::now();
    let reply = fixture
        .run(&[
            "send",
            "probe",
            "--text",
            "@busy 2\n@reply Synthetic completion",
            "--queue",
        ])
        .ok_or("send")?;
    assert_eq!(reply["ok"], true, "{reply}");
    let mut delivered = false;
    let mut working = false;
    while !delivered || !working {
        let (at, frame) = rx.recv_timeout(PUSH_BUDGET.saturating_sub(sent.elapsed()))?;
        for row in frame["event"]["data"]["units"]
            .as_array()
            .into_iter()
            .flatten()
        {
            delivered |= row["queue"]["messages"].as_array().is_some_and(|messages| {
                messages
                    .iter()
                    .any(|message| message["status"] == "delivered")
            });
            working |= row["activity"] == "working";
        }
        assert!(
            at.duration_since(sent) < PUSH_BUDGET,
            "push arrived after {:?}",
            at.duration_since(sent)
        );
    }
    drop(fixture);
    reader.join().map_err(|_| "watch reader panicked")?;
    Ok(())
}

fn codex_fixture(label: &str, bordered: bool) -> Result<Fixture, Box<dyn std::error::Error>> {
    let fixture = Fixture::start_with(label, "250", |root| {
        let root = root.canonicalize()?;
        std::fs::create_dir_all(root.join("bin"))?;
        std::fs::create_dir_all(root.join("user"))?;
        let home = root.join("home");
        std::fs::create_dir_all(home.join("secrets"))?;
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))?;
        std::fs::set_permissions(home.join("secrets"), std::fs::Permissions::from_mode(0o700))?;
        let key = home.join("secrets/endpoint.key");
        std::fs::write(&key, "synthetic")?;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
        std::fs::write(home.join("config.json"), serde_json::json!({
            "self":"local","hosts":{"local":{"min_disk_gb":0,"min_free_pct":0}},
            "providers":{"endpoint":{"id":"endpoint","name":"Example","base_url":"https://example.invalid/v1"}}
        }).to_string())?;
        let shim = root.join("bin/codex");
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\nexport AIRSHIP_STUB_CODEX_BORDERED={bordered}\nexec '{}' _stub-tui --emulate codex --session-on-input \"$@\"\n",
                env!("CARGO_BIN_EXE_airship")
            ),
        )?;
        std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o755))?;
        Ok(vec![
            (
                "PATH".into(),
                format!(
                    "{}:{}",
                    root.join("bin").display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            ),
            ("HOME".into(), root.join("user").display().to_string()),
        ])
    })?;
    let work = fixture.root.join("work");
    let started = fixture
        .run(&[
            "start",
            "probe",
            "--host",
            "local",
            "--runtime",
            "codex",
            "--model",
            "initial-model",
            "--cwd",
            work.to_str().ok_or("path")?,
            "--idle",
        ])
        .ok_or("start")?;
    assert_eq!(started["ok"], true, "{started}");
    let start = Instant::now();
    while unit(&fixture)["activity"] != "idle" {
        if start.elapsed() > Duration::from_secs(20) {
            return Err("first input not ready".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(unit(&fixture)["session_id"].is_null());
    Ok(fixture)
}

#[test]
fn codex_bordered_tick_then_chat_have_distinct_receipts() -> Result<(), Box<dyn std::error::Error>>
{
    let fixture = codex_fixture("tick-chat", true)?;
    let pane = fixture.tmux(&["capture-pane", "-p"]).ok_or("capture")?;
    let frame = String::from_utf8(pane.stdout)?;
    let rule = "─".repeat(80);
    assert!(
        frame.contains(&format!("{rule}\n› Ask Codex to do anything\n{rule}\n")),
        "{frame}"
    );
    assert!(frame.contains("← for agents · ? for shortcuts"), "{frame}");
    assert!(frame.contains("⚠ 3 warnings · f2 to view"), "{frame}");

    let tick = "[airship-tick 12:00 gate-due] A repository gate is due. Run airship lane gate. Treat failure as the top-priority fix-forward.";
    let chat = "Please summarize the gate results and any remaining risks.";
    let mut receipts = Vec::new();
    for text in [tick, chat] {
        let sent = fixture
            .run(&["send", "probe", "--text", text, "--queue"])
            .ok_or("send")?;
        assert_eq!(sent["ok"], true, "{sent}");
        let start = Instant::now();
        loop {
            let row = unit(&fixture);
            let messages = row["queue"]["messages"].as_array().ok_or("queue")?;
            assert_eq!(messages.len(), receipts.len() + 1, "{row}");
            let message = &messages[receipts.len()];
            assert_eq!(message["text"], text);
            assert_ne!(message["status"], "delivery_unknown", "{message}");
            assert!(message["error"].is_null(), "{message}");
            if message["status"] == "delivered" {
                let id = message["native_event_id"]
                    .as_str()
                    .ok_or("native receipt")?;
                assert!(!id.is_empty());
                receipts.push(id.to_owned());
                break;
            }
            if start.elapsed() > Duration::from_secs(10) {
                return Err(format!("delivery timed out: {row}").into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    assert_ne!(receipts[0], receipts[1]);
    Ok(())
}

#[test]
fn codex_composer_model_changes_apply_to_a_running_session()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = codex_fixture("live-policy", false)?;
    let changed = fixture
        .run(&["set", "probe", "--effort", "high", "--apply", "idle"])
        .ok_or("set")?;
    assert_eq!(changed["ok"], true, "{changed}");
    let changed = fixture
        .run(&["set", "probe", "--model", "native-model", "--apply", "idle"])
        .ok_or("set model")?;
    assert_eq!(changed["ok"], true, "{changed}");
    let sent = fixture
        .run(&[
            "send",
            "probe",
            "--text",
            "@reply Synthetic completion",
            "--queue",
        ])
        .ok_or("send")?;
    assert_eq!(sent["ok"], true, "{sent}");
    let start = Instant::now();
    loop {
        let row = unit(&fixture);
        if row["pending"].is_null() && row["effort"] == "high" {
            assert!(row["session_id"].is_string());
            assert_eq!(row["model"], "native-model");
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            return Err(format!("idle policy was not applied: {row}").into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let session = ready(&fixture)?["session_id"].clone();
    for (args, model, provider) in [
        (
            &[
                "set",
                "probe",
                "--model",
                "native-model",
                "--provider",
                "endpoint",
                "--apply",
                "idle",
            ][..],
            "native-model",
            Some("endpoint"),
        ),
        (
            &[
                "set",
                "probe",
                "--model",
                "provider-model",
                "--apply",
                "idle",
            ][..],
            "provider-model",
            Some("endpoint"),
        ),
        (
            &[
                "set",
                "probe",
                "--model",
                "native-model",
                "--provider",
                "",
                "--apply",
                "idle",
            ][..],
            "native-model",
            None,
        ),
    ] {
        let changed = fixture.run(args).ok_or("set model or provider")?;
        assert_eq!(changed["ok"], true, "{changed}");
        let start = Instant::now();
        loop {
            let row = unit(&fixture);
            if row["pending"].is_null()
                && row["model"] == model
                && row["provider"].as_str() == provider
            {
                assert_eq!(row["session_id"], session);
                break;
            }
            if start.elapsed() > Duration::from_secs(10) {
                return Err(format!("composer policy {args:?} was not applied: {row}").into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(())
}

fn lane_fixture(
    label: &str,
    silent: &str,
    turn: &str,
) -> Result<Fixture, Box<dyn std::error::Error>> {
    let fixture = Fixture::start_with(label, "250", |root| {
        let root = root.canonicalize()?;
        std::fs::create_dir_all(root.join("bin"))?;
        std::fs::create_dir_all(root.join("user"))?;
        let shim = root.join("bin/codex");
        std::fs::write(
            &shim,
            format!(
                r#"#!/bin/sh
if [ "$1" != exec ]; then exec '{}' _stub-tui --emulate codex "$@"; fi
cat > '{root}/message'
printf '%s\n' "$@" > '{root}/arguments'
echo turn >> '{root}/turns'
{silent}
printf '%s\n' '{{"type":"thread.started","thread_id":"11111111-2222-4333-8444-555555555555"}}'
{turn}
printf '%s\n' '{{"type":"item.completed","item":{{"type":"agent_message","text":"SUMMARY: synthetic turn"}}}}'
"#,
                env!("CARGO_BIN_EXE_airship"),
                root = root.display(),
            ),
        )?;
        std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o755))?;
        Ok(vec![
            (
                "PATH".into(),
                format!(
                    "{}:{}",
                    root.join("bin").display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            ),
            ("HOME".into(), root.join("user").display().to_string()),
        ])
    })?;
    let work = fixture.root.join("work");
    let remote = fixture.root.join("remote.git");
    let remote = remote.to_str().ok_or("remote path")?;
    for arguments in [
        &["init", "-q", "-b", "main"][..],
        &["commit", "-q", "--allow-empty", "-m", "Synthetic base"],
        &["init", "-q", "--bare", "-b", "main", remote],
        &["remote", "add", "origin", remote],
        &["push", "-q", "origin", "main"],
    ] {
        let status = Command::new("git")
            .args(["-c", "user.name=Fixture"])
            .args(["-c", "user.email=fixture@example.invalid"])
            .args(arguments)
            .current_dir(&work)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .status()?;
        assert!(status.success());
    }
    let started = fixture
        .command()
        .args(["lane", "build", "synthetic task", "--runtime", "codex"])
        .args(["--name", "probe", "--json"])
        .current_dir(&work)
        .stdout(Stdio::piped())
        .output()?;
    let started: Value = serde_json::from_slice(&started.stdout)?;
    assert_eq!(started["ok"], true, "{started}");
    Ok(fixture)
}

fn wait_until(what: &str, ready: impl Fn() -> bool) -> Result<(), Box<dyn std::error::Error>> {
    let waiting = Instant::now();
    while !ready() {
        if waiting.elapsed() > Duration::from_secs(60) {
            return Err(format!("{what} did not happen").into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn finished_turn(fixture: &Fixture) -> Result<Value, Box<dyn std::error::Error>> {
    let unit = fixture.root.join("home/units/probe");
    wait_until("the lane result", || unit.join("result.json").exists())?;
    let result: Value = serde_json::from_slice(&std::fs::read(unit.join("result.json"))?)?;
    assert_eq!(result["summary"], "no changes", "{result}");
    let turn: Value = serde_json::from_slice(&std::fs::read(unit.join("exec.json"))?)?;
    assert_eq!(turn["agent"]["exit"], 0, "{turn}");
    assert_eq!(turn["agent"]["last_message"], "SUMMARY: synthetic turn");
    assert_eq!(
        turn["agent"]["session_id"],
        "11111111-2222-4333-8444-555555555555"
    );
    let turns = std::fs::read_to_string(fixture.root.join("turns"))?;
    assert_eq!(turns, "turn\n");
    Ok(result)
}

#[test]
fn lane_runner_receives_an_agent_turn_with_large_output() -> Result<(), Box<dyn std::error::Error>>
{
    let row = format!(
        r#"{{"type":"item.completed","item":{{"type":"command_execution","text":"{}"}}}}"#,
        "x".repeat(960)
    );
    let fixture = lane_fixture("lane-step", "", &format!("yes '{row}' | head -n 9216"))?;
    finished_turn(&fixture)?;
    let message = std::fs::read_to_string(fixture.root.join("message"))?;
    let arguments = std::fs::read_to_string(fixture.root.join("arguments"))?;
    let system = arguments
        .lines()
        .find(|line| line.starts_with("developer_instructions="))
        .ok_or("missing system prompt")?;
    for rule in ["You are a lane:", "Never run destructive"] {
        assert_eq!(system.matches(rule).count(), 1, "{system}");
        assert!(!message.contains(rule), "{message}");
    }
    for own in ["You are probe on ", "Implement synthetic task"] {
        assert!(!system.contains(own), "{system}");
        assert_eq!(message.matches(own).count(), 1, "{message}");
    }
    assert!(message.contains(r#"{"body":"synthetic task","title":"synthetic task"}"#));
    let unit = fixture.root.join("home/units/probe").canonicalize()?;
    assert!(!arguments.contains("{{"), "{arguments}");
    assert!(arguments.lines().any(|line| {
        std::path::Path::new(line)
            .canonicalize()
            .is_ok_and(|path| path == unit)
    }));
    Ok(())
}

#[test]
fn a_working_lane_reports_its_step_in_every_view() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = lane_fixture(
        "lane-activity",
        "while [ ! -e \"$HOME/speak\" ]; do sleep 0.05; done",
        "echo plain text >&2; while [ ! -e \"$HOME/go\" ]; do sleep 0.05; done",
    )?;
    let user = fixture.root.join("user");
    let views = || -> Result<Vec<Value>, Box<dyn std::error::Error>> {
        let listed = fixture.run(&["ls"]).ok_or("ls")?;
        let status = fixture.run(&["status"]).ok_or("status")?;
        let mut rows = vec![unit(&fixture)];
        for data in [&listed["data"], &status["data"]["hosts"][0]] {
            let mut units = data["units"].as_array().ok_or("units")?.iter();
            let row = units.find(|unit| unit["name"] == "probe");
            rows.push(row.ok_or_else(|| format!("lane missing: {data}"))?.clone());
        }
        Ok(rows)
    };
    let check = |row: &Value| {
        let reason = row["reason"].as_str().unwrap_or_default();
        let activity = row["activity"].as_str().unwrap_or("unknown");
        assert!(!["unknown", "starting"].contains(&activity), "{row}");
        assert!(!reason.contains("input box"), "{row}");
        assert!(!reason.contains("session start"), "{row}");
    };
    for row in views()? {
        check(&row);
    }
    wait_until("the turn", || fixture.root.join("turns").exists())?;
    for signal in ["speak", "go"] {
        let reading = Instant::now();
        while reading.elapsed() < Duration::from_secs(2) {
            for row in views()? {
                check(&row);
                assert_eq!(row["activity"], "working", "{row}");
                assert_eq!(row["turn_active"], true, "{row}");
                assert_eq!(row["lane"]["status"], "working", "{row}");
            }
        }
        std::fs::write(user.join(signal), "")?;
    }
    let result = fixture.root.join("home/units/probe/result.json");
    wait_until("the lane result", || {
        unit(&fixture).as_object().is_some_and(|_| {
            check(&unit(&fixture));
            result.exists()
        })
    })?;
    finished_turn(&fixture).map(|_| ())
}

fn interrupted_lane(
    label: &str,
    runner_lost: bool,
) -> Result<(String, Value), Box<dyn std::error::Error>> {
    let mut fixture = lane_fixture(
        label,
        "",
        "while [ ! -e \"$HOME/go\" ]; do sleep 0.05; done; touch \"$HOME/ended\"",
    )?;
    let (turns, user) = (fixture.root.join("turns"), fixture.root.join("user"));
    wait_until("the turn", || turns.exists())?;
    let unit = fixture.root.join("home/units/probe");
    let shown = fixture.run(&["show", "probe"]).ok_or("lane record")?;
    let launch = shown["data"]["unit"]["launch_id"]
        .as_str()
        .ok_or_else(|| format!("launch missing: {shown}"))?
        .to_owned();
    let paced = fixture
        .run(&["config", "set", "tick.fast_seconds", "3600"])
        .ok_or("tick interval")?;
    assert_eq!(paced["ok"], true, "{paced}");
    let service = &mut fixture.children[0];
    let stop = Command::new("kill")
        .arg(service.id().to_string())
        .stdin(Stdio::null())
        .status()?;
    assert!(stop.success());
    service.wait()?;
    std::fs::write(user.join("go"), "")?;
    wait_until("the end of the turn", || user.join("ended").exists())?;
    std::thread::sleep(Duration::from_secs(1));
    if runner_lost {
        std::fs::write(unit.join("interrupted"), &launch)?;
        let panes = fixture
            .tmux(&["list-panes", "-a", "-F", "#{window_name} #{pane_pid}"])
            .ok_or("panes")?;
        let panes = String::from_utf8(panes.stdout)?;
        let runner = panes
            .lines()
            .filter_map(|line| line.rsplit_once(' '))
            .find(|(window, _)| !window.starts_with("step-"))
            .ok_or("runner pane")?
            .1;
        assert!(Command::new("kill").arg(runner).status()?.success());
    }
    assert!(!unit.join("result.json").exists());
    fixture.serve()?;
    Ok((launch, finished_turn(&fixture)?))
}

#[test]
fn a_lane_finishes_its_turn_once_across_a_service_restart() -> Result<(), Box<dyn std::error::Error>>
{
    let (launch, result) = interrupted_lane("lane-restart", false)?;
    assert_eq!(result["launch_id"], launch);
    Ok(())
}

#[test]
fn a_lane_that_lost_the_service_resumes_without_repeating_its_turn()
-> Result<(), Box<dyn std::error::Error>> {
    let (launch, result) = interrupted_lane("lane-lost", true)?;
    assert_ne!(result["launch_id"], launch);
    Ok(())
}

#[test]
fn tier_overrides_role_selection_and_brief() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::start_with("t", "250", |root| {
        let root = root.canonicalize()?;
        let shim = root.join("codex");
        std::fs::write(&shim, "#!/bin/sh\necho 'Not logged in'\nexit 1\n")?;
        std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o755))?;
        let path = std::env::var("PATH").unwrap_or_default();
        Ok(vec![
            ("HOME".into(), root.display().to_string()),
            ("PATH".into(), format!("{}:{path}", root.display())),
        ])
    })?;
    let run = |args: &[&str]| {
        let reply = fixture.run(args).unwrap_or_default();
        assert_eq!(reply["ok"], true, "{args:?} {reply}");
        reply["data"].clone()
    };
    let list = || run(&["tiers", "ls"]);
    let original = list();
    let invalid =
        serde_json::json!({"options":vec![serde_json::json!({"runtime":"stub","model":"m"});17]});
    let rejected = fixture
        .run(&["tiers", "set", "review", &invalid.to_string()])
        .ok_or("invalid options")?;
    assert_eq!(rejected["error"]["code"], "invalid_value");
    let too_many: serde_json::Map<_, _> = (0..29)
        .map(|n| (format!("extra-{n}"), serde_json::json!({})))
        .collect();
    let tiers = Value::Object(too_many).to_string();
    let rejected = fixture
        .run(&["config", "set", "tiers", &tiers])
        .ok_or("tier limit")?;
    assert_eq!(rejected["error"]["code"], "invalid_value");
    let definition = r#"{"use":"inspect patches","effort":{"stub":"low"},"options":[{"runtime":"missing","model":"m-0"},{"runtime":"codex","provider":"relay","model":"m-1"},{"runtime":"codex","model":"signed-out"},{"runtime":"stub","model":"m-2","effort":"high"},{"runtime":"stub","model":"m-3"}]}"#;
    run(&["tiers", "set", "fast", definition]);
    let changed = list();
    assert_eq!(changed["tiers"][0]["source"], "override");
    assert_eq!(changed["tiers"][0]["effort"]["codex"], "low");
    run(&["tiers", "rm", "fast"]);
    assert_eq!(list(), original);
    run(&["tiers", "set", "review", definition]);
    run(&["tiers", "role", "review", "review"]);
    assert_eq!(list()["role_tiers"]["review"], "review");
    run(&["tiers", "role", "review"]);
    run(&["tiers", "role", "agent", "review"]);
    let listing = list();
    assert_eq!(listing["role_tiers"]["agent"], "review");
    assert_eq!(listing["tiers"][4]["options"][1]["provider"], "relay");
    let preview = run(&["framework", "show", "--render", "orchestrator"]);
    let brief = preview["brief"].as_str().ok_or("missing brief")?;
    assert!(brief.contains(r#""agent":"review""#));
    assert!(brief.contains("inspect patches"));
    assert!(brief.contains(&listing["tiers"][4]["options"].to_string()));
    if fixture.tmux(&["-V"]).is_some() {
        let work = fixture.root.join("work");
        let cwd = work.to_str().ok_or("cwd")?;
        let refused = fixture
            .run(&["start", "invalid", "--cwd", cwd, "--provider", "relay"])
            .ok_or("missing provider")?;
        assert_eq!(refused["error"]["code"], "requirement_missing");
        let auto = run(&["start", "probe", "--idle", "--cwd", cwd]);
        assert_eq!(run(&["show", "probe"])["spec"]["tier_option"], true);
        assert_eq!(auto["unit"]["model"], "m-2");
        assert_eq!(auto["unit"]["effort"], "high");
        assert_eq!(auto["resolved"]["sources"]["model"], "tier-option:review");
        assert_eq!(auto["resolved"]["sources"]["effort"], "tier-option:review");
        let pin = run(&[
            "start", "other", "--idle", "--cwd", cwd, "--tier", "review", "--model", "m-3",
        ]);
        assert_eq!(pin["unit"]["runtime"], "stub");
        assert_eq!(pin["unit"]["effort"], "low");
        assert_eq!(pin["unit"]["model"], "m-3");
        assert_eq!(pin["resolved"]["sources"]["model"], "explicit");
        assert_eq!(pin["resolved"]["sources"]["effort"], "tier-option:review");
    }
    run(&["tiers", "role", "agent"]);
    run(&["tiers", "rm", "review"]);
    assert_eq!(list(), original);
    Ok(())
}
