use airship::cli::execute_with_home;
use airship_engine::framework::{Loader, hooks};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!(
            "airship-test-framework-catalog-{}",
            airship_engine::units::new_launch_id()?
        ));
        fs::create_dir(&path)?;
        Ok(Self(path.canonicalize()?))
    }
    fn select(&self, name: &str) -> std::io::Result<()> {
        fs::write(
            self.0.join("config.json"),
            json!({"version":1,"self":"fixture-host","hosts":{"fixture-host":{}},"framework":name})
                .to_string(),
        )
    }
    fn commands(&self) -> Value {
        let envelope = execute_with_home(&["commands".into(), "--json".into()], false, &self.0);
        assert!(envelope.ok);
        serde_json::to_value(envelope).unwrap_or(Value::Null)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn choices(document: &Value, command: &str, argument: &str) -> Value {
    document["data"]["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|value| value["path"] == json!([command]))
        .and_then(|value| value["args"].as_array())
        .into_iter()
        .flatten()
        .find(|value| value["name"] == argument)
        .map_or(Value::Null, |value| value["choices"].clone())
}
fn loader(home: &Path) -> Loader<'_> {
    let mut loader = Loader::new(home);
    loader.bundled = airship_framework_default::RESOURCES
        .iter()
        .map(|resource| (resource.path, resource.bytes))
        .collect();
    loader.native_modes = airship_framework_default::NATIVE_MODES
        .iter()
        .copied()
        .collect();
    loader
}
#[test]
fn discovery_matrix_and_native_metadata() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    fixture.select("default")?;
    let default = fixture.commands();
    assert_eq!(
        choices(&default, "start", "role"),
        json!([
            "orchestrator",
            "lane",
            "agent",
            "build",
            "review",
            "resolve",
            "gate"
        ])
    );
    let framework = loader(&fixture.0).load("default", &Value::Null)?;
    let entry = framework
        .entry_point("/roles/build/run")?
        .ok_or("missing native entry")?;
    assert_eq!(entry.builtin.as_deref(), Some("default.build"));
    assert_eq!(
        hooks::invocation(&entry, None, std::ffi::OsStr::new(""))
            .err()
            .ok_or("unimplemented mode accepted")?
            .code,
        "framework_hook_failed"
    );
    for role in ["orchestrator", "build", "review", "resolve", "gate"] {
        assert_eq!(
            framework
                .entry_point(&format!("/roles/{role}/resolve"))?
                .ok_or("missing resolver")?
                .builtin
                .as_deref(),
            Some("default.roles")
        );
    }
    for role in ["build", "review", "resolve", "gate"] {
        assert_eq!(
            framework
                .entry_point(&format!("/roles/{role}/run"))?
                .ok_or("missing runner")?
                .builtin,
            Some(format!("default.{role}"))
        );
    }
    for (pointer, mode) in [
        ("/refresh/busy_probe/exec", "default.probe"),
        ("/status/exec", "default.status"),
        ("/move/preflight/exec", "default.move"),
    ] {
        assert_eq!(
            framework
                .entry_point(pointer)?
                .ok_or("missing native hook")?
                .builtin
                .as_deref(),
            Some(mode)
        );
    }
    for i in 0..4 {
        assert_eq!(
            framework
                .entry_point(&format!("/ticks/checks/{i}/exec"))?
                .ok_or("missing native tick")?
                .builtin
                .as_deref(),
            Some("default.ticks")
        );
    }
    assert!(
        airship_framework_default::RESOURCES
            .iter()
            .all(|resource| !resource.path.ends_with(".py"))
    );
    assert!(
        airship_framework_default::RESOURCES
            .iter()
            .any(|resource| resource.path == "examples/quickfix/bin/fix.sh" && resource.executable)
    );
    fixture.select("none")?;
    assert_eq!(
        choices(&fixture.commands(), "start", "role"),
        json!(["orchestrator", "lane", "agent"])
    );
    let child = fixture.0.join("frameworks/child");
    fs::create_dir_all(&child)?;
    fs::write(child.join("framework.json"),json!({"api":1,"name":"child","version":"1.0.0","summary":"fixture child","requires_core":">=1.0,<2","extends":"default","roles":{"build":null,"custom":{"kind":"orchestrator"}},"tiers":{"levels":{"local":{"effort":{"*":"low"}}}}}).to_string())?;
    fixture.select("child")?;
    let custom = fixture.commands();
    assert_eq!(
        choices(&custom, "start", "role"),
        json!([
            "orchestrator",
            "lane",
            "agent",
            "review",
            "resolve",
            "gate",
            "custom"
        ])
    );
    assert!(
        custom["warnings"]
            .as_array()
            .is_some_and(|warnings| warnings.is_empty())
    );
    fs::create_dir_all(fixture.0.join("lib/frameworks"))?;
    fixture.select("default")?;
    let deleted = fixture.commands();
    assert_eq!(
        choices(&deleted, "start", "role"),
        json!(["orchestrator", "lane", "agent"])
    );
    assert_eq!(deleted["warnings"][0]["code"], "framework_missing");
    Ok(())
}

#[test]
fn lane_refuses_unknown_options_and_invalid_role_inputs() -> Result<(), Box<dyn std::error::Error>>
{
    let service = crate::support::Fixture::start_with("lane-flags", "250", |root| {
        Ok(vec![("HOME".into(), root.display().to_string())])
    })?;
    let work = service.root.join("work");
    let work = work.to_str().ok_or("path")?;
    for (args, option) in [
        (vec!["build", "7", "--tire", "best"], "--tire"),
        (vec!["build", "7", "--draft=maybe"], "--draft"),
        (vec!["gate", "--prs"], "--prs"),
        (vec!["gate", "--draft"], "--draft"),
    ] {
        let mut request = vec!["lane"];
        request.extend(args);
        request.extend(["--cwd", work, "--dry-run"]);
        let refusal = service.run(&request).ok_or("missing refusal")?;
        assert_eq!(refusal["error"]["kind"], "usage", "{refusal}");
        assert!(
            refusal["error"]["message"]
                .as_str()
                .is_some_and(|s| s.contains(option)),
            "{refusal}"
        );
    }
    for args in [["--draft", "build", "7"], ["build", "--draft", "7"]] {
        let mut request = vec!["lane"];
        request.extend(args);
        request.extend(["--cwd", work, "--dry-run"]);
        let refusal = service.run(&request).ok_or("missing refusal")?;
        assert_eq!(refusal["error"]["code"], "bad_args", "{refusal}");
        assert!(refusal["error"]["hint"].is_string(), "{refusal}");
    }
    let invalid = service
        .run(&["lane", "gate", "--prs=12,oops", "--cwd", work])
        .ok_or("missing refusal")?;
    assert_eq!(invalid["error"]["code"], "role_refused", "{invalid}");
    for (setting, code) in [
        ("gate.commands=true", "unknown_key"),
        ("gate.timeout_minutes=soon", "invalid_value"),
        ("gate.command", "invalid_value"),
        ("gate.command=", "invalid_value"),
    ] {
        let refused = service
            .run(&["lane", "gate", "--cwd", work, "--set", setting])
            .ok_or("missing refusal")?;
        assert_eq!(refused["error"]["code"], code, "{refused}");
    }
    Ok(())
}

#[test]
#[ignore]
fn lane_flags_and_settings_gate_the_requested_pull_requests()
-> Result<(), Box<dyn std::error::Error>> {
    let service = crate::support::Fixture::start_with("lane-set", "250", |root| {
        let user = root.join("user");
        fs::create_dir(&user)?;
        let script = r#"
            set -e
            git init -q -b main
            git config user.name Fixture
            git config user.email fixture@example.invalid
            git commit -q --allow-empty -m Base
            git init -q --bare -b main ../remote.git
            git remote add origin "$PWD/../remote.git"
            git push -q origin main
            for pr in 12 13; do
                git checkout -q -b "pr-$pr" main
                touch "pr-$pr"
                git add "pr-$pr"
                git commit -qm "PR $pr"
                git push -q origin "HEAD:refs/pull/$pr/head"
            done
            git checkout -q main
        "#;
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .current_dir(root.join("work"))
            .env("HOME", &user)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(std::process::Stdio::null())
            .status()?;
        assert!(status.success());
        Ok(vec![("HOME".into(), user.display().to_string())])
    })?;
    if service.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let work = service.root.join("work");
    let work = work.to_str().ok_or("path")?;
    let command =
        r#"test -f pr-12 && test -f pr-13 && test "$(git rev-list --count --merges HEAD)" = 2"#;
    let started = service
        .run(&[
            "lane",
            "gate",
            "--prs",
            "12,13",
            "--name",
            "probe",
            "--cwd",
            work,
            "--set",
            &format!("gate.command={command}"),
        ])
        .ok_or("lane produced no envelope")?;
    assert_eq!(started["ok"], true, "{started}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let unit = service.root.join("home/units/probe");
    let result: Value = loop {
        if let Ok(bytes) = fs::read(unit.join("result.json")) {
            break serde_json::from_slice(&bytes)?;
        }
        if std::time::Instant::now() >= deadline {
            return Err(
                format!("gate did not finish: {:?}", service.run(&["show", "probe"])).into(),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(result["status"], "done", "{result}");
    assert_eq!(result["data"]["command"], json!(["sh", "-c", command]));
    Ok(())
}

#[tokio::test]
async fn codex_lane_streams_one_turn_and_fails_closed() -> Result<(), Box<dyn std::error::Error>> {
    use airship_engine::runtimes::{LaunchPlan, LaunchSpec, ReadAdapter, Runtime, codex::Codex};
    use airship_engine::units::{step_exec::Execution, steps::Step};
    use std::{os::unix::fs::PermissionsExt, process::Command};

    let fixture = Fixture::new()?;
    let root = &fixture.0;
    let framework = loader(root).load("default", &Value::Null)?;
    let settings = json!(framework.setting_values(&json!({"launch.codex_app_server":true}))?);
    let automatic = json!(framework.values);
    let disabled = json!(framework.setting_values(&json!({"launch.codex_app_server":false}))?);
    let adapter = ReadAdapter::Codex;
    let runtime = Codex::default();
    let mut spec: LaunchSpec = serde_json::from_value(json!({
        "unit":"probe","unit_dir":root,"cwd":root,"permission":"unattended",
        "mode":"exec","allow":[],"extra_dirs":[],
        "model":"fixture-model","prompt":"A \"quoted\"\nrequest",
        "env":{"AIRSHIP_BIN":env!("CARGO_BIN_EXE_airship"),"AIRSHIP_ACCESS":"read",
               "HOME":root,"CODEX_HOME":root.join("runtime"),"PATH":root,"AIRSHIP_TEST_NO_SERVICES":"1"}
    }))?;
    let mut step: Step = serde_json::from_value(json!({
        "unit_id":"fixture","launch_id":"restart","key":"agent","runtime":"codex",
        "session_id":"","revision":1,"phase":"running"
    }))?;
    const VERSION: &str = "codex-cli 0.177.3";
    const HELP: &str = "      --listen <URL>
          Transport endpoint URL. Supported values: `stdio://` (default),
          `ws://IP:PORT`

          [default: stdio://]";
    let probe = |argv: Vec<String>| async move {
        match argv.join(" ").as_str() {
            "codex --version" => Some(VERSION.as_bytes().to_vec()),
            "codex app-server --help" => Some(HELP.as_bytes().to_vec()),
            _ => None,
        }
    };
    let no_probe = |_| std::future::ready(None);
    for (values, access, provider, again) in [
        (&disabled, "read", false, false),
        (&automatic, "write", false, false),
        (&automatic, "read", true, false),
        (&automatic, "read", false, true),
    ] {
        let mut other = spec.clone();
        other.env.insert("AIRSHIP_ACCESS".into(), access.into());
        other.provider = provider.then(|| json!({
            "id":"fixture","name":"Fixture","wire_api":"responses","base_url":"https://fixture.invalid/v1"
        }));
        adapter
            .prepare_runner(&mut other, values, again, &step, probe)
            .await?;
        assert_eq!(&runtime.launch(&other)?.argv[..2], ["codex", "exec"]);
    }
    for (version, help) in [
        ("codex-cli 0.177.2", HELP),
        ("wrapper 0.177.3\ncodex-cli 0.177.2", HELP),
        ("codex-cli 0.177.3\ncodex-cli 0.177.2", HELP),
        (VERSION, "--listen <URL>\n--other [default: stdio://]"),
        (
            VERSION,
            "--listen <URL>\nTransport endpoint URL. Supported values: `stdio://` (default),\n--other\n[default: stdio://]",
        ),
    ] {
        adapter
            .prepare_runner(&mut spec, &automatic, false, &step, |argv| async move {
                Some(
                    if argv.ends_with(&["--version".into()]) {
                        version
                    } else {
                        help
                    }
                    .as_bytes()
                    .to_vec(),
                )
            })
            .await?;
        assert_eq!(&runtime.launch(&spec)?.argv[..2], ["codex", "exec"]);
    }
    let fallback = adapter
        .prepare_runner(&mut spec, &automatic, false, &step, no_probe)
        .await?;
    let args = runtime.launch(&spec)?.argv;
    assert_eq!(&args[..2], ["codex", "exec"]);
    assert!(args.iter().any(|arg| arg == r#"sandbox_mode="read-only""#));
    assert!(args.iter().any(|arg| arg == r#"approval_policy="never""#));
    let launch = adapter
        .prepare_runner(&mut spec, &automatic, false, &step, probe)
        .await?;
    let mut opt_in = spec.clone();
    adapter
        .prepare_runner(&mut opt_in, &settings, false, &step, no_probe)
        .await?;
    assert_eq!(runtime.launch(&opt_in)?, runtime.launch(&spec)?);
    let shim = root.join("codex");
    fs::write(
        &shim,
        r#"#!/bin/sh
set -e
test "$1 $2 $3" = "app-server --listen stdio://"
request() { IFS= read -r line && printf '%s\n' "$line" >> requests; }
request
echo '{"id":1,"result":{}}'
request
request
case "$line" in
    *thread/read*) printf '%s\n' "$RECOVERY"; exit 0 ;;
esac
printf '%s\n' "$THREAD"
request || exit 0
[ "$FINISH" != lost ] || exit 0
echo '{"method":"error","params":{"threadId":"11111111-2222-4333-8444-555555555555","turnId":"old","willRetry":false}}'
echo '{"method":"item/agentMessage/delta","params":{"threadId":"11111111-2222-4333-8444-555555555555","turnId":"one","itemId":"answer","delta":"partial"}}'
echo '{"id":3,"result":{"turn":{"id":"one","status":"inProgress"}}}'
echo '{"method":"error","params":{"threadId":"different","turnId":"one","willRetry":false}}'
echo '{"method":"turn/completed","params":{"threadId":"11111111-2222-4333-8444-555555555555","turn":{"id":"other","status":"completed"}}}'
if [ "$FINISH" = cancel ]; then request; printf '%s\n' "$INTERRUPT"; exit 0; fi
if [ -n "$TRUNCATED" ]; then printf '%s\n{' "$TRUNCATED"; exit 0; fi
[ -n "$FINISH" ] || exit 0
printf '%s\n' "$FINISH"
while request; do :; done
"#,
    )?;
    fs::set_permissions(shim, fs::Permissions::from_mode(0o700))?;
    let thread = "11111111-2222-4333-8444-555555555555";
    let end = |status: &str, error: Value| {
        json!({"method":"turn/completed","params":{"threadId":thread,
            "turn":{"id":"one","status":status,"error":error}}})
    };
    let completed = end("completed", Value::Null);
    let message = |id: &str, phase: Option<&str>, text: &str| {
        json!({"method":"item/completed","params":{"threadId":thread,"turnId":"one",
            "item":{"type":"agentMessage","id":id,"phase":phase,"text":text}}})
    };
    let legacy = message("answer", None, "complete");
    let progress = message("answer", Some("commentary"), "checking");
    let finding = message("answer", Some("partial_answer"), "[MAJOR] Missing check");
    let verdict = message("end", Some("final_answer"), "VERDICT: changes-needed");
    let approval = json!({"id":4,"method":"item/commandExecution/requestApproval","params":{"threadId":thread,"turnId":"one"}});
    let permissions = json!({"id":"scope","method":"item/permissions/requestApproval","params":{"threadId":thread,"turnId":"one","permissions":{"network":{"enabled":true}}}});
    let failed = end("failed", json!({"message":"synthetic failure"}));
    let plan = runtime.launch(&spec)?;
    let log = root.join("requests");
    let command = |plan: &LaunchPlan,
                   response: &Value,
                   finish: &str|
     -> Result<Command, Box<dyn std::error::Error>> {
        let stdin = plan.stdin.as_ref().ok_or("missing prompt")?;
        if let Some(prompt) = plan.files.get(stdin) {
            fs::write(stdin, prompt)?;
        }
        fs::write(&log, "")?;
        let mut command = Command::new(&plan.argv[0]);
        command
            .args(&plan.argv[1..])
            .current_dir(root)
            .env_clear()
            .envs(&plan.env)
            .env("AIRSHIP_RECOVERY_TURN", "other")
            .env("AIRSHIP_CONTINUE_AFTER_TURN", "other")
            .env("THREAD", response.to_string())
            .env("FINISH", finish)
            .stdin(fs::File::open(stdin)?);
        Ok(command)
    };
    let frames = |text: &str| {
        text.lines()
            .map(serde_json::from_str::<Value>)
            .collect::<Result<Vec<_>, _>>()
    };
    fn methods(requests: &[Value]) -> Vec<&Value> {
        requests.iter().map(|r| &r["method"]).collect()
    }
    let fresh = json!({"id":2,"result":{"cwd":root,"approvalPolicy":"never",
        "sandbox":{"type":"readOnly","networkAccess":false},"thread":{"id":thread}}});
    let interrupted = end("interrupted", Value::Null);
    let error = json!({"method":"error","params":{"threadId":thread,"turnId":"one","willRetry":false,"error":{"message":"failure"}}});
    let retry =
        json!({"method":"error","params":{"threadId":thread,"turnId":"one","willRetry":true}});
    for (finish, status, expected) in [
        (
            format!("{retry}\n{legacy}\n{completed}"),
            "completed",
            Some("complete"),
        ),
        (format!("{progress}\n{completed}"), "failed", None),
        (completed.to_string(), "failed", None),
        (format!("{finding}\n{completed}"), "failed", None),
        (format!("{finding}\n{legacy}\n{completed}"), "failed", None),
        ("{".into(), "uncertain", None),
        (
            format!("{finding}\n{verdict}\n{completed}"),
            "completed",
            Some("[MAJOR] Missing check\nVERDICT: changes-needed"),
        ),
        (failed.to_string(), "failed", None),
        (format!("{legacy}\n{interrupted}"), "cancelled", None),
        (format!("{error}\n{legacy}\n{completed}"), "failed", None),
        (format!("{approval}\n{completed}"), "denied", None),
        (format!("{permissions}\n{completed}"), "denied", None),
        ("lost".into(), "uncertain", None),
    ] {
        let output = command(&plan, &fresh, &finish)?.output()?;
        let requests = frames(&fs::read_to_string(&log)?)?;
        assert_eq!(
            methods(&requests[..4]),
            ["initialize", "initialized", "thread/start", "turn/start"]
        );
        assert_eq!(requests[2]["params"]["sandbox"], "read-only");
        assert_eq!(requests[2]["params"]["approvalPolicy"], "never");
        assert_eq!(requests[2]["params"]["model"], "fixture-model");
        assert_eq!(requests[3]["params"]["threadId"], thread);
        assert_eq!(
            requests[3]["params"]["input"][0]["text"],
            json!(spec.prompt)
        );
        let stdout = String::from_utf8(output.stdout)?;
        if status == "completed" {
            let receipts = stdout.split_inclusive('\n').take(2).collect::<String>();
            fs::write(root.join("stdout"), receipts)?;
        }
        let events = stdout
            .lines()
            .filter_map(|line| runtime.parse_exec_line(line))
            .collect::<Vec<_>>();
        assert_eq!(events[0].session_id.as_deref(), Some(thread));
        if status == "denied" {
            assert_eq!(requests.len(), 5);
            let denial = if finish.starts_with(&permissions.to_string()) {
                json!({"id":"scope","result":{"permissions":{}}})
            } else {
                json!({"id":4,"result":{"decision":"decline"}})
            };
            assert_eq!(requests[4], denial);
            assert!(events.iter().any(|event| event.kind == "denied"));
        } else {
            assert_eq!(requests.len(), 4);
        }
        let rows = frames(&stdout)?;
        let terminal = rows.last().ok_or("missing terminal")?;
        assert_eq!(terminal["status"], status, "{stdout}");
        assert_eq!(terminal["thread_id"], thread);
        if finish != "lost" {
            assert_eq!(terminal["turn_id"], "one");
            assert_eq!(events[1].text, "partial");
        }
        assert_eq!(output.status.success(), expected.is_some(), "{stdout}");
        let last = events.last().ok_or("missing result")?;
        if let Some(answer) = expected {
            assert_eq!(last.kind, "done");
            assert_eq!(last.text, answer);
        } else {
            assert_eq!(last.kind, "error");
            assert!(!last.text.is_empty());
        }
    }
    let declined =
        json!({"id":"c","type":"commandExecution","status":"declined","command":"probe"});
    let change = json!({"id":"f","type":"fileChange","status":"declined"});
    let streamed = json!({"method":"item/completed","params":{"threadId":thread,"turnId":"one","item":declined}});
    let saved = json!({"id":"one","status":"completed","items":[declined, change, legacy["params"]["item"]]});
    let other = json!({"id":"other","status":"completed","items":[verdict["params"]["item"]]});
    let mixed = json!({"id":"one","status":"completed","items":[finding["params"]["item"],legacy["params"]["item"]]});
    spec.prompt = Some("Continue the next step".into());
    spec.resume_id = Some(thread.into());
    spec.session_id = spec.resume_id.clone();
    assert!(runtime.launch(&spec).is_err());
    let missing = runtime.resume(&spec)?;
    let mut idle = fresh.clone();
    idle["result"]["thread"] = json!({"id":thread,"status":{"type":"idle"},"turns":[other]});
    let finish = format!("{legacy}\n{completed}");
    let output = command(&missing, &idle, &finish)?.output()?;
    assert!(!output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout)?["status"],
        "uncertain"
    );
    assert!(fs::read(&log)?.is_empty());
    step.session_id = thread.into();
    step.runner = Some(fallback);
    step.execution = Some(Execution {
        id: "a".repeat(32),
        directory: root.clone(),
        dispatching: true,
        stopped: true,
        ..Default::default()
    });
    let mut resumed = spec.clone();
    adapter
        .prepare_runner(&mut resumed, &automatic, false, &step, probe)
        .await?;
    assert_eq!(
        &runtime.resume(&resumed)?.argv[..3],
        ["codex", "exec", "resume"]
    );
    step.runner = Some(launch);
    let mut saved_step: Step = serde_json::from_slice(&serde_json::to_vec(&step)?)?;
    let mut unsuccessful = saved_step.clone();
    unsuccessful.phase = "finished".into();
    unsuccessful.result = Some(json!({"exit":1}));
    unsuccessful.prepare_move();
    assert!(
        adapter
            .check_runner_retry(&automatic, Some(&unsuccessful))
            .is_err()
    );
    unsuccessful.runner = None;
    assert!(
        adapter
            .check_runner_retry(&disabled, Some(&unsuccessful))
            .is_err()
    );
    let mut missing = saved_step.clone();
    missing.runner = None;
    for values in [&disabled, &automatic, &settings] {
        assert!(
            adapter
                .prepare_runner(&mut resumed, values, false, &missing, probe)
                .await
                .is_err()
        );
    }
    missing.execution = None;
    resumed.resume_id = None;
    assert!(
        adapter
            .prepare_runner(&mut resumed, &automatic, false, &missing, probe)
            .await
            .is_err()
    );
    resumed = spec.clone();
    let receipts = fs::read_to_string(root.join("stdout"))?;
    for bad in [
        String::new(),
        receipts.trim_end().to_owned(),
        receipts.replace("one", &"x".repeat(257)),
        receipts.replace(thread, "11111111-2222-4333-8444-666666666666"),
        receipts.replace("turn.started", "turn.failed"),
        format!("{}{receipts}", " ".repeat(4096)),
    ] {
        fs::write(root.join("stdout"), bad)?;
        assert!(
            adapter
                .prepare_runner(&mut resumed, &automatic, false, &saved_step, probe)
                .await
                .is_err()
        );
    }
    fs::write(root.join("stdout"), receipts)?;
    let recovery = adapter
        .prepare_runner(&mut resumed, &automatic, false, &saved_step, no_probe)
        .await?;
    let restart = runtime.resume(&resumed)?;
    assert_eq!(restart.stdin.as_deref(), Some("/dev/null"));
    let mut moved = saved_step.clone();
    moved.prepare_move();
    let moved: Step = serde_json::from_slice(&serde_json::to_vec(&moved)?)?;
    fs::write(root.join("stdout"), "")?;
    let mut remote = spec.clone();
    adapter
        .prepare_runner(&mut remote, &disabled, false, &moved, probe)
        .await?;
    assert_eq!(runtime.resume(&remote)?, restart);
    saved_step.runner = Some(recovery);
    let reader = saved_step.execution.as_mut().ok_or("missing execution")?;
    reader.directory = root.join("reader");
    let saved_step: Step = serde_json::from_slice(&serde_json::to_vec(&saved_step)?)?;
    let mut repeated = spec.clone();
    adapter
        .prepare_runner(&mut repeated, &automatic, false, &saved_step, no_probe)
        .await?;
    assert_eq!(runtime.resume(&repeated)?, restart);
    let active = json!([{"id":"one","status":"inProgress"}]);
    for (restarting, before_eof, id, turns, status) in [
        (true, None, thread, json!([saved, other]), "completed"),
        (false, Some(streamed), thread, json!([saved]), "completed"),
        (true, None, thread, json!([other]), "uncertain"),
        (false, None, thread, json!([saved, saved]), "uncertain"),
        (true, None, thread, json!([mixed]), "failed"),
        (false, Some(finding), thread, json!([saved]), "failed"),
        (true, None, thread, active, "uncertain"),
        (false, None, "different", json!([saved]), "uncertain"),
    ] {
        let snapshot = json!({"id":2,"result":{"thread":{"id":id,"turns":turns}}});
        let mut cmd = if restarting {
            command(&restart, &idle, &finish)?
        } else {
            command(&plan, &fresh, "")?
        };
        if let Some(frame) = before_eof {
            cmd.env("TRUNCATED", frame.to_string());
        }
        let output = cmd.env("RECOVERY", snapshot.to_string()).output()?;
        let requests = frames(&fs::read_to_string(&log)?)?;
        let offset = if restarting { 0 } else { 4 };
        assert_eq!(
            methods(&requests[offset..]),
            ["initialize", "initialized", "thread/read"]
        );
        assert_eq!(
            requests[offset + 2]["params"],
            json!({"threadId":thread,"includeTurns":true})
        );
        let stdout = String::from_utf8(output.stdout)?;
        let rows = frames(&stdout)?;
        let last = rows.last().ok_or("missing result")?;
        assert_eq!(last["status"], status, "{stdout}");
        assert_eq!(last["turn_id"], "one");
        assert_eq!(output.status.success(), status == "completed");
        if output.status.success() {
            assert_eq!(last["message"], "complete");
            let denied = stdout
                .lines()
                .filter_map(|line| runtime.parse_exec_line(line))
                .filter(|e| e.kind == "denied")
                .map(|e| serde_json::from_str::<Value>(&e.text))
                .collect::<Result<Vec<_>, _>>()?;
            assert_eq!(denied.len(), 2);
            assert_eq!(denied[0]["command"], "probe");
            assert_eq!(denied[1]["method"], "fileChange");
        }
    }
    let ack = json!({"id":4,"result":{}});
    let mut unrelated = interrupted.clone();
    unrelated["params"]["turn"]["id"] = json!("other");
    for (reply, status) in [
        (format!("{ack}\n{interrupted}"), "cancelled"),
        (format!("{ack}\n{unrelated}"), "uncertain"),
        (interrupted.to_string(), "uncertain"),
        (ack.to_string(), "uncertain"),
        (format!("{ack}\n{completed}"), "uncertain"),
        (
            json!({"id":4,"error":{"message":"rejected"}}).to_string(),
            "uncertain",
        ),
    ] {
        use nix::{
            sys::signal::{Signal, kill},
            unistd::Pid,
        };
        use std::{
            io::{BufRead, BufReader},
            process::Stdio,
        };
        let mut child = command(&plan, &fresh, "cancel")?
            .env("INTERRUPT", reply)
            .stdout(Stdio::piped())
            .spawn()?;
        let mut lines = BufReader::new(child.stdout.take().ok_or("missing stdout")?).lines();
        for line in lines.by_ref() {
            if serde_json::from_str::<Value>(&line?)?["type"] == "turn.started" {
                kill(Pid::from_raw(child.id().try_into()?), Signal::SIGTERM)?;
                break;
            }
        }
        let terminal = lines.last().ok_or("missing cancellation")??;
        assert!(!child.wait()?.success());
        assert_eq!(serde_json::from_str::<Value>(&terminal)?["status"], status);
        let requests = frames(&fs::read_to_string(&log)?)?;
        assert_eq!(requests.len(), 5);
        assert_eq!(requests[4]["method"], "turn/interrupt");
        assert_eq!(
            requests[4]["params"],
            json!({"threadId":thread,"turnId":"one"})
        );
    }
    spec.session_id = None;
    spec.env
        .insert("AIRSHIP_CONTINUE_AFTER_TURN".into(), "other".into());
    let resume = runtime.resume(&spec)?;
    assert!(command(&resume, &idle, &finish)?.output()?.status.success());
    let requests = frames(&fs::read_to_string(&log)?)?;
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[2]["method"], "thread/resume");
    assert_eq!(requests[2]["params"]["threadId"], thread);
    assert_eq!(requests[2]["params"]["sandbox"], "read-only");
    assert_eq!(requests[2]["params"]["approvalPolicy"], "never");
    assert_eq!(
        requests[3]["params"]["input"][0]["text"],
        json!(spec.prompt)
    );
    idle["result"]["sandbox"]["networkAccess"] = json!(true);
    assert!(!command(&resume, &idle, &finish)?.output()?.status.success());
    assert_eq!(frames(&fs::read_to_string(&log)?)?.len(), 3);
    spec.env.insert("AIRSHIP_ACCESS".into(), "write".into());
    spec.permission = "ask".into();
    spec.extra_dirs = vec![root.join("extra").display().to_string()];
    let write = runtime.resume(&spec)?;
    idle["result"]["sandbox"] = json!({"type":"workspaceWrite","writableRoots":spec.extra_dirs,
        "networkAccess":false,"excludeTmpdirEnvVar":true,"excludeSlashTmp":true});
    assert!(command(&write, &idle, &finish)?.output()?.status.success());
    let wrong = "11111111-2222-4333-8444-666666666666";
    for (path, replacement) in [
        ("/result/thread/id", json!(wrong)),
        ("/result/thread/status/type", json!("active")),
        ("/result/thread/turns/0/id", json!("unexpected")),
        ("/result/thread/turns/0/status", json!("inProgress")),
        ("/result/thread/turns", json!([])),
        ("/result/approvalPolicy", json!("on-request")),
        ("/result/cwd", json!(root.join("elsewhere"))),
        (
            "/result/sandbox/writableRoots",
            json!([root, root.join("unexpected")]),
        ),
        ("/result/sandbox/excludeSlashTmp", json!(false)),
        ("/result/sandbox/networkAccess", json!(true)),
        ("/result/sandbox/type", json!("dangerFullAccess")),
    ] {
        let mut refused = idle.clone();
        *refused.pointer_mut(path).ok_or("fixture field missing")? = replacement;
        let output = command(&write, &refused, &finish)?.output()?;
        assert!(!output.status.success(), "{path}");
        assert_eq!(frames(&fs::read_to_string(&log)?)?.len(), 3);
    }
    spec.session_id = Some(wrong.into());
    assert!(runtime.resume(&spec).is_err());
    spec.session_id = None;
    spec.resume_id = None;
    spec.permission = "auto".into();
    assert!(runtime.launch(&spec).is_err());
    spec.resume_id = Some(thread.into());
    assert!(runtime.resume(&spec).is_err());
    assert!(adapter.check_runner_retry(&settings, None).is_err());
    Ok(())
}
