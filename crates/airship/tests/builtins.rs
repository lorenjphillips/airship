use airship::framework_builtin::invocation;
use airship_engine::framework::EntryPoint;
use std::path::{Path, PathBuf};

#[test]
fn native_invocations_are_executable_owned() -> Result<(), Box<dyn std::error::Error>> {
    for mode in airship_framework_default::NATIVE_MODES {
        let entry = EntryPoint {
            builtin: Some((*mode).into()),
            path: PathBuf::new(),
            directory: PathBuf::from("/fixture"),
            framework: "default@1.0.0".into(),
        };
        let invocation = invocation(
            &entry,
            Path::new("/fixture/airship"),
            None,
            std::ffi::OsStr::new(""),
        )?;
        assert_eq!(invocation.program, Path::new("/fixture/airship"));
        assert_eq!(invocation.arguments, ["--framework-builtin", mode]);
    }
    let entry = EntryPoint {
        builtin: Some("unknown".into()),
        path: PathBuf::new(),
        directory: PathBuf::from("/fixture"),
        framework: "fixture@1.0.0".into(),
    };
    assert_eq!(
        invocation(
            &entry,
            Path::new("/fixture/airship"),
            None,
            std::ffi::OsStr::new("")
        )
        .err()
        .ok_or("unknown accepted")?
        .code,
        "framework_hook_failed"
    );
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn native_failure_boundaries_contained() -> Result<(), Box<dyn std::error::Error>> {
    use std::fs;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    if let Some(root) = std::env::var_os("AIRSHIP_BUILTIN_BOUNDARY_FIXTURE") {
        return boundary_cases(Path::new(&root));
    }
    let root =
        std::env::temp_dir().join(format!("airship-builtin-boundary-{}", std::process::id()));
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let binary = std::env::current_exe()?.canonicalize()?;
    let quote = |path: &Path| -> Result<String, Box<dyn std::error::Error>> {
        let path = path.to_str().ok_or("invalid path")?;
        if path.contains(['\n', '\r', '"', '\\']) {
            return Err("invalid profile path".into());
        }
        Ok(format!("\"{path}\""))
    };
    let profile = root.join("profile.sb");
    fs::write(
        &profile,
        format!(
            "(version 1)\n(deny default)\n(allow file-read* sysctl-read process-info* process-fork signal)\n(allow file-write* (subpath {}) (literal \"/dev/null\"))\n(allow process-exec (literal {}) (literal {}) (literal \"/bin/cat\") (literal \"/bin/sh\") (literal \"/bin/bash\") (literal \"/bin/sleep\") (literal \"/bin/kill\") (literal \"/usr/bin/mkfifo\") (subpath {}))\n",
            quote(&root)?,
            quote(&binary)?,
            quote(Path::new(env!("CARGO_BIN_EXE_airship")))?,
            quote(&root)?
        ),
    )?;
    let mut child = Command::new("/usr/bin/sandbox-exec")
        .arg("-f")
        .arg(profile)
        .arg(binary)
        .args([
            "--exact",
            "native_failure_boundaries_contained",
            "--nocapture",
        ])
        .env_clear()
        .env("HOME", &root)
        .env("AIRSHIP_HOME", root.join(".airship"))
        .env("TMPDIR", &root)
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .env("AIRSHIP_BUILTIN_BOUNDARY_FIXTURE", &root)
        .stdin(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(
                    format!("native boundary tests failed; evidence {}", root.display()).into(),
                );
            }
            break;
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(format!("native boundary deadline; evidence {}", root.display()).into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn boundary_cases(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use airship::framework_builtin::dispatch;
    use airship_engine::framework::hooks::Context;
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};
    let mut environment = BTreeMap::new();
    for key in ["HOME", "TMPDIR"] {
        environment.insert(key.into(), root.as_os_str().into());
    }
    for key in ["AIRSHIP_UNIT", "TMUX", "TMUX_PANE"] {
        environment.insert(key.into(), "forged".into());
    }
    let context = Context {
        home: root.join(".airship"),
        airship_bin: root.join("airship"),
        host: "fixture-host".into(),
        path: root.as_os_str().into(),
        python: None,
        environment,
    };
    let entry = EntryPoint {
        builtin: Some("default.roles".into()),
        path: PathBuf::new(),
        directory: root.to_owned(),
        framework: "default@1.0.0".into(),
    };
    let request = json!({"api":1,"hook":"role.resolve","settings":{},"input":{"role":"build","ref":"3","caller":{"cwd":root}},"state":{}});
    let gh = root.join("gh");
    fs::write(
        &gh,
        "#!/bin/sh\n[ \"${AIRSHIP_TEST_NO_SERVICES:-}\" = 1 ] || exit 3\n[ -z \"${AIRSHIP_UNIT:-}${TMUX:-}${TMUX_PANE:-}\" ] || exit 4\nprintf '{\"title\":\"Synthetic\",\"body\":\"\",\"labels\":[]}'\n",
    )?;
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700))?;
    let reply = dispatch(
        &entry,
        "role.resolve",
        &request,
        &context,
        Duration::from_secs(2),
    )
    .map_err(|e| e.failure)?;
    assert_eq!(reply.response["result"]["vars"]["title"], "Synthetic");
    let mut huge = request.clone();
    huge["input"]["ref"] = json!("x".repeat(1024 * 1024));
    assert!(
        dispatch(
            &entry,
            "role.resolve",
            &huge,
            &context,
            Duration::from_secs(2)
        )
        .is_err()
    );
    let tick = EntryPoint {
        builtin: Some("default.ticks".into()),
        ..entry.clone()
    };
    let state = json!({"api":1,"hook":"tick.check","id":"lane-done","input":{},"state":{"retained":"x".repeat(65536)}});
    assert!(
        dispatch(
            &tick,
            "tick.check",
            &state,
            &context,
            Duration::from_secs(2)
        )
        .is_err()
    );
    for body in [
        "exit 2\n",
        "printf garbage\n",
        "printf '[]'\n",
        "i=0; while [ \"$i\" -lt 120000 ]; do printf 'xxxxxxxxxx'; i=$((i+1)); done\n",
        "/bin/sleep 30 &\nprintf '%s' \"$!\" > child.pid\nwait\n",
    ] {
        fs::write(&gh, format!("#!/bin/sh\n{body}"))?;
        let started = Instant::now();
        let failure = dispatch(
            &entry,
            "role.resolve",
            &request,
            &context,
            Duration::from_millis(100),
        )
        .err()
        .ok_or("failed helper accepted")?;
        assert_eq!(failure.failure.code, "framework_hook_failed");
        assert!(started.elapsed() < Duration::from_secs(2));
    }
    for ending in [
        "printf '{\"title\":\"Synthetic\",\"body\":\"\",\"labels\":[]}'",
        "exit 2",
        "printf garbage",
    ] {
        fs::write(
            &gh,
            format!("#!/bin/sh\n/bin/sleep 30 &\nprintf '%s' \"$!\" > child.pid\n{ending}\n"),
        )?;
        let reply = dispatch(
            &entry,
            "role.resolve",
            &request,
            &context,
            Duration::from_secs(2),
        );
        assert_eq!(reply.is_ok(), ending.starts_with("printf '{"));
        let pid = fs::read_to_string(root.join("child.pid"))?;
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            #[cfg(target_os = "macos")]
            let alive = std::process::Command::new("/bin/kill")
                .args(["-0", pid.trim()])
                .stdin(std::process::Stdio::null())
                .output()?
                .status
                .success();
            #[cfg(target_os = "linux")]
            let alive = descendant_alive(pid.trim());
            if !alive {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "owned descendant survived helper exit"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fs::write(&gh, "#!/bin/sh\n/bin/sleep 30\n")?;
    for (mode, hook, input) in [
        (
            "default.move",
            "move.preflight",
            json!({"side":"src","spec":{"cwd":root}}),
        ),
        (
            "default.status",
            "status.collect",
            json!({"units":[{"name":"lane","repo":{"remote":"fixture/repo"},"cwd":root}]}),
        ),
    ] {
        let target = EntryPoint {
            builtin: Some(mode.into()),
            ..entry.clone()
        };
        let request = json!({"api":1,"hook":hook,"settings":{},"input":input,"now":0});
        assert!(
            dispatch(
                &target,
                hook,
                &request,
                &context,
                Duration::from_millis(100)
            )
            .is_err()
        );
    }
    if root.join("child.pid").exists() {
        let pid: u32 = fs::read_to_string(root.join("child.pid"))?.parse()?;
        #[cfg(target_os = "macos")]
        let gone = std::process::Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .output()?;
        #[cfg(target_os = "linux")]
        assert!(
            !descendant_alive(&pid.to_string()),
            "owned descendant remains live"
        );
        #[cfg(target_os = "macos")]
        assert!(!gone.status.success(), "owned descendant remains live");
        #[cfg(target_os = "macos")]
        assert!(String::from_utf8_lossy(&gone.stderr).contains("No such process"));
    }
    for state in [json!(42), json!({"owner":42})] {
        let request = json!({"api":1,"hook":"tick.check","id":"lane-done","state":state,"input":{"units":[{"name":"owner","role":"orchestrator"}]}});
        assert!(
            dispatch(
                &tick,
                "tick.check",
                &request,
                &context,
                Duration::from_secs(2)
            )
            .is_err()
        );
    }
    fs::create_dir(root.join("prompts"))?;
    fs::write(
        root.join("prompts/tick-idle.md"),
        " Customized framework nudge.\n",
    )?;
    let custom = json!({"api":1,"hook":"tick.check","id":"idle","now":100000,"settings":{},"input":{"units":[{"name":"owner","role":"orchestrator","activity":"idle","since":0}]}});
    let reply = dispatch(
        &tick,
        "tick.check",
        &custom,
        &context,
        Duration::from_secs(2),
    )
    .map_err(|e| e.failure)?;
    assert_eq!(
        reply.response["result"]["actions"][0]["text"],
        "Customized framework nudge."
    );
    let template = root.join("prompts/tick-idle.md");
    fs::write(&template, vec![b'x'; 1024 * 1024 + 1])?;
    let oversized = dispatch(
        &tick,
        "tick.check",
        &custom,
        &context,
        Duration::from_millis(100),
    )
    .err()
    .ok_or("oversized template accepted")?;
    assert!(oversized.failure.message.contains("template exceeds"));
    fs::remove_file(&template)?;
    assert!(
        std::process::Command::new("/usr/bin/mkfifo")
            .arg(&template)
            .stdin(std::process::Stdio::null())
            .status()?
            .success()
    );
    let started = Instant::now();
    let fifo = dispatch(
        &tick,
        "tick.check",
        &custom,
        &context,
        Duration::from_millis(100),
    )
    .err()
    .ok_or("FIFO template accepted")?;
    assert!(fifo.failure.message.contains("regular file"));
    assert!(started.elapsed() < Duration::from_secs(1));
    fs::remove_file(&template)?;
    let deadline = dispatch(&tick, "tick.check", &custom, &context, Duration::ZERO)
        .err()
        .ok_or("expired hook accepted")?;
    assert_eq!(deadline.failure.code, "framework_hook_failed");
    assert!(deadline.failure.message.contains("timed out"));
    let empty = json!({"api":1,"hook":"status.collect","now":0,"settings":{},"input":{"units":[]}});
    let status = EntryPoint {
        builtin: Some("default.status".into()),
        ..entry
    };
    let reply = dispatch(
        &status,
        "status.collect",
        &empty,
        &context,
        Duration::from_secs(2),
    )
    .map_err(|e| e.failure)?;
    assert_eq!(
        reply.response["result"]["host"]["chips"],
        Value::Array(vec![])
    );
    recovery_cases(&root.join("recovery"))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn descendant_alive(pid: &str) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(") ")
            .is_none_or(|(_, fields)| !fields.starts_with('Z'))
    })
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires the offline Linux hook container leg"]
fn native_failure_boundaries_contained() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(
        std::env::var_os("AIRSHIP_BUILTIN_BOUNDARY_FIXTURE").ok_or("missing builtin fixture")?,
    );
    assert_eq!(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref(),
        Ok("1")
    );
    boundary_cases(&root)?;
    std::fs::write(
        root.join("builtins-passed"),
        "builtin boundary and recovery cases passed",
    )?;
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn recovery_cases(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use serde_json::{Value, json};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    fs::create_dir(root)?;
    #[cfg(target_os = "linux")]
    std::os::unix::fs::symlink("/opt/offline/usr/bin/kill", root.join("kill"))?;
    let read = |path: &Path| -> Result<Value, Box<dyn std::error::Error>> {
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    };
    let executable = |name: &str, body: &str| -> std::io::Result<()> {
        let path = root.join(name);
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n"))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
    };
    executable(
        "git",
        r#"
printf 'git' >> "$FIXTURE_ROOT/calls"
for arg in "$@"; do printf '\t%s' "$arg" >> "$FIXTURE_ROOT/calls"; done
printf '\n' >> "$FIXTURE_ROOT/calls"
case "$1" in
rev-parse) printf 'base\n' ;;
rev-list) printf '1\n' ;;
branch) printf 'topic\n' ;;
ls-remote) if [ -f "$FIXTURE_ROOT/remote-oid" ]; then printf '%s\trefs/heads/topic\n' "$(/bin/cat "$FIXTURE_ROOT/remote-oid")"; fi ;;
push) printf base > "$FIXTURE_ROOT/remote-oid"; if [ "$EFFECT" != push-crash ]; then printf 'connection lost' >&2; exit 1; fi ;;
esac
"#,
    )?;
    executable(
        "gh",
        r#"
printf 'gh' >> "$FIXTURE_ROOT/calls"
for arg in "$@"; do printf '\t%s' "$arg" >> "$FIXTURE_ROOT/calls"; done
printf '\n' >> "$FIXTURE_ROOT/calls"
case "$1 $2" in
'issue view') printf '{"title":"Synthetic","body":"Task","labels":[]}' ;;
'pr view') printf '{"number":17,"title":"Synthetic","body":"Task","headRefName":"topic","baseRefName":"main"}' ;;
'pr list') if [ "$4" = all ] && [ -f "$FIXTURE_ROOT/accepted-pr" ]; then /bin/cat "$FIXTURE_ROOT/accepted-pr"; else printf '[]'; fi ;;
'label create') if [ "$RECOVER" = 0 ]; then exit 1; fi; if [ "$EFFECT" = label-existing ]; then printf 'Label already exists'; exit 1; fi ;;
'pr create')
/bin/cat "$AIRSHIP_UNIT_DIR/runner.json" > "$FIXTURE_ROOT/observed-intent"
shift 2
while [ "$#" -gt 0 ]; do
if [ "$1" = --body ]; then shift; printf '%s' "$1" > "$FIXTURE_ROOT/accepted-body"; break; fi
shift
done
case "$EFFECT" in pr-*) if [ "$EFFECT" != pr-merged-crash ] && [ "$RECOVER" = 0 ]; then exit 1; fi ;; esac
printf 'https://forge.example/fixture/repo/pull/17\n' ;;
'pr comment'|'pr review') printf posted > "$FIXTURE_ROOT/posted"; exit 1 ;;
*) exit 3 ;;
esac
"#,
    )?;
    executable(
        "airship",
        r#"
printf 'airship\t%s\n' "$1" >> "$FIXTURE_ROOT/calls"
case "$1" in
exec)
while [ "$#" -gt 0 ]; do
if [ "$1" = --last-message ]; then shift; printf 'SUMMARY:\nSynthetic change\n' > "$1"; fi
shift
done
printf '{"ok":true,"data":{"denied":[]}}' ;;
*) exit 3 ;;
esac
"#,
    )?;
    let invoke = |role: &str,
                  effect: &str,
                  recover: bool,
                  unit: &Path|
     -> Result<bool, Box<dyn std::error::Error>> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_airship"));
        command.env_clear();
        #[cfg(target_os = "linux")]
        command.env("LD_LIBRARY_PATH", "/opt/offline/usr/lib/aarch64-linux-gnu");
        let mut child = command
            .args(["--framework-builtin", &format!("default.{role}")])
            .env("HOME", root)
            .env("AIRSHIP_HOME", root.join(".airship"))
            .env("TMPDIR", root)
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .env("AIRSHIP_TMUX_SOCKET", root.join("tmux.sock"))
            .env("AIRSHIP_SERVICE_SOCKET", root.join("service.sock"))
            .env("PATH", root)
            .env("AIRSHIP_BIN", root.join("airship"))
            .env("FIXTURE_ROOT", root)
            .env("AIRSHIP_UNIT_DIR", unit)
            .env("AIRSHIP_SPEC", unit.join("spec.json"))
            .env("EFFECT", effect)
            .env("RECOVER", if recover { "1" } else { "0" })
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(fs::File::create(root.join("runner.stdout"))?)
            .stderr(fs::File::create(root.join("runner.stderr"))?)
            .spawn()?;
        use airship_engine::host::process::{NativeProcessInspector, ProcessInspector};
        let identity = NativeProcessInspector
            .inspect(child.id())
            .ok()
            .map(|snapshot| snapshot.identity);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status.success());
            }
            if Instant::now() >= deadline {
                assert_eq!(
                    Some(NativeProcessInspector.inspect(child.id())?.identity),
                    identity
                );
                child.kill()?;
                child.wait()?;
                return Err(format!("recovery case {effect} timed out").into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let effects = [
        "push-accepted-error",
        "push-advanced",
        "push-crash",
        "push-advanced-resolve",
        "pr-closed-error",
        "pr-merged-crash",
        "pr-absent",
        "label-unknown",
        "pr-open-error",
        "pr-ambiguous",
        "pr-truncated",
        "label-existing",
        "comment-unknown",
        "review-unknown",
    ];
    for effect in effects {
        for name in [
            "calls",
            "remote-oid",
            "accepted-pr",
            "accepted-body",
            "observed-intent",
            "posted",
        ] {
            let path = root.join(name);
            if path.exists() {
                fs::remove_file(path)?;
            }
        }
        let unit = root.join(effect);
        fs::create_dir(&unit)?;
        fs::write(unit.join("prompt.md"), "Synthetic prompt")?;
        let mut spec = json!({"name":"lane","cwd":root,"base":"base","branch":"topic","ref":"3","repo":{"remote":"fixture/repo"},"prompt_file":unit.join("prompt.md"),"settings":{}});
        if effect.starts_with("label-") {
            spec["parent"] = json!("owner");
        }
        fs::write(unit.join("spec.json"), serde_json::to_vec(&spec)?)?;
        let role = match effect {
            "push-advanced-resolve" | "comment-unknown" => "resolve",
            "review-unknown" => "review",
            _ => "build",
        };
        let _ = invoke(role, effect, false, &unit)?;
        let mut state = read(&unit.join("runner.json"))?;
        let mut marker = String::new();
        if effect.starts_with("push-") {
            assert_eq!(
                state["push_intent"],
                json!({"remote":"origin","ref":"refs/heads/topic","oid":"base","previous":""}),
                "{effect}: {state}"
            );
            state["steps"]
                .as_object_mut()
                .ok_or("missing steps")?
                .remove("push");
            if effect.starts_with("push-advanced") {
                fs::write(root.join("remote-oid"), "advanced")?;
            }
        } else if effect.starts_with("pr-") {
            state["steps"]
                .as_object_mut()
                .ok_or("missing steps")?
                .remove("pr");
            let intent = &state["pr_intent"];
            assert_eq!(intent["head"], "topic");
            marker = intent["marker"].as_str().ok_or("missing marker")?.into();
            let body = fs::read_to_string(root.join("accepted-body"))?;
            assert!(body.contains(&marker));
            if effect != "pr-absent" {
                let record = json!({"number":17,"headRefName":"topic","state":if effect.contains("merged") {"MERGED"} else if effect.contains("open") {"OPEN"} else {"CLOSED"},"body":body});
                let mut matches = vec![record.clone()];
                if effect == "pr-ambiguous" {
                    let mut other = record.clone();
                    other["number"] = json!(18);
                    matches.push(other);
                }
                if effect == "pr-truncated" {
                    matches = (0..300)
                        .map(|number| json!({"number":number,"body":"unrelated"}))
                        .collect();
                }
                fs::write(root.join("accepted-pr"), serde_json::to_vec(&matches)?)?;
            }
        } else if effect.starts_with("label-") {
            let steps = state["steps"].as_object_mut().ok_or("missing steps")?;
            steps.remove("owner-label");
            steps.remove("pr");
            state
                .as_object_mut()
                .ok_or("missing state")?
                .remove("pr_intent");
            state["pending_delivery"] = json!({"step":"owner-label"});
        } else {
            let step = if role == "review" { "post" } else { "comment" };
            assert_eq!(state["pending_delivery"]["step"], step);
            assert!(state["steps"].get(step).is_none());
            assert_eq!(fs::read_to_string(root.join("posted"))?, "posted");
        }
        fs::write(unit.join("runner.json"), serde_json::to_vec(&state)?)?;
        let before = fs::read_to_string(root.join("calls"))?;
        let success = invoke(role, effect, true, &unit)?;
        let calls = fs::read_to_string(root.join("calls"))?;
        let later = &calls[before.len()..];
        assert!(
            !later.contains("git\tpush") && !later.contains("git\tpull"),
            "{effect}: {later}"
        );
        let retry = effect == "pr-absent" || effect.starts_with("label-");
        assert_eq!(
            later.matches("gh\tpr\tcreate").count(),
            usize::from(retry),
            "{effect}: {later}"
        );
        assert_eq!(
            later.matches("gh\tlabel\tcreate").count(),
            usize::from(effect.starts_with("label-")),
            "{effect}: {later}"
        );
        let after = read(&unit.join("runner.json"))?;
        if effect.starts_with("pr-") {
            let listings: Vec<_> = later
                .lines()
                .filter(|line| line.starts_with("gh\tpr\tlist"))
                .collect();
            assert_eq!(listings.len(), 1);
            assert!(
                listings[0].contains("\t--state\tall\t")
                    && listings[0].contains("\t--head\ttopic")
                    && !listings[0].contains("--search")
            );
        }
        if [
            "pr-closed-error",
            "pr-merged-crash",
            "pr-open-error",
            "pr-absent",
            "label-unknown",
            "label-existing",
        ]
        .contains(&effect)
        {
            assert_eq!(after["steps"]["pr"]["number"], 17, "{effect}: {after}");
            assert!(success, "{effect}: {after}");
        } else if effect.starts_with("push-") && !effect.starts_with("push-advanced") {
            assert!(after["steps"].get("push").is_some());
        } else {
            assert!(!success, "{effect}");
            assert!(
                read(&unit.join("result.json"))?["summary"]
                    .as_str()
                    .ok_or("missing summary")?
                    .contains("uncertain")
            );
        }
        if effect == "pr-absent" {
            assert_ne!(after["pr_intent"]["marker"], marker);
            assert_eq!(
                read(&root.join("observed-intent"))?["pr_intent"],
                after["pr_intent"]
            );
        }
        if effect.starts_with("label-") {
            assert!(after.get("pending_delivery").is_none());
            assert!(after["steps"].get("owner-label").is_some());
        }
        if effect.ends_with("-unknown") && !effect.starts_with("label-") {
            assert!(
                !later.contains("gh\tpr\tcomment")
                    && !later.contains("gh\tpr\treview")
                    && !later.contains("airship\texec")
            );
        }
        eprintln!("native recovery {effect} PASS");
    }
    Ok(())
}

#[test]
fn native_hook_contract_matrix() -> Result<(), Box<dyn std::error::Error>> {
    use airship_framework_default::native::{Host, Output, hook};
    use serde_json::json;
    struct Fixture;
    impl Host for Fixture {
        fn run(&mut self, _argv: &[String], _cwd: Option<&Path>) -> Result<Output, String> {
            Err("unexpected external effect".into())
        }
        fn airship_bin(&self) -> &Path {
            Path::new("/fixture/airship")
        }
        fn framework_dir(&self) -> &Path {
            Path::new("/fixture/default")
        }
        fn warning(&mut self, _message: &str) {}
    }
    let mut host = Fixture;
    for mode in airship_framework_default::NATIVE_MODES {
        let reply = hook(mode, &json!({"hook":"describe"}), &mut host)?;
        assert_eq!(reply["api"], 1);
        assert_eq!(reply["ok"], true);
        let reply = hook(mode, &json!({"hook":"unsupported"}), &mut host)?;
        assert_eq!(reply["ok"], false);
    }
    for (argv, busy) in [
        (json!(""), false),
        (json!("gh pr merge 17"), true),
        (json!("/bin/gh\tpr\nmerge --auto"), true),
        (json!("echo gh pr merger"), false),
        (json!("xgh pr merge"), false),
        (json!("gh pr merge_x"), false),
        (json!(["gh", "pr", "merge", "17"]), true),
    ] {
        let reply = hook(
            "default.probe",
            &json!({"hook":"refresh.busy","input":{"process_tree":[{"argv":argv}]}}),
            &mut host,
        )?;
        assert_eq!(reply["result"]["busy"], busy);
    }
    for role in ["orchestrator", "build", "review", "resolve", "gate"] {
        let reply = hook(
            "default.roles",
            &json!({"hook":"role.resolve","dry_run":true,"input":{"role":role,"ref":"3"}}),
            &mut host,
        )?;
        assert_eq!(reply["ok"], true);
    }
    let reply = hook(
        "default.move",
        &json!({"hook":"move.preflight","input":{"side":"dst"}}),
        &mut host,
    )?;
    assert_eq!(reply["result"]["checks"], json!([]));
    let reply = hook(
        "default.status",
        &json!({"hook":"status.collect","input":{"units":[]}}),
        &mut host,
    )?;
    assert_eq!(reply["ok"], true);
    for id in ["lane-done", "idle", "stall", "gate-due"] {
        let reply = hook(
            "default.ticks",
            &json!({"hook":"tick.check","id":id,"input":{"units":[],"all":{"hosts":[]}},"state":{}}),
            &mut host,
        )?;
        assert_eq!(reply["ok"], true);
    }
    Ok(())
}

#[test]
fn native_status_checks_and_move_matrix() -> Result<(), Box<dyn std::error::Error>> {
    use airship_framework_default::native::{Host, Output, hook};
    use serde_json::{Value, json};
    struct Fixture {
        prs: Value,
        calls: usize,
    }
    impl Host for Fixture {
        fn run(&mut self, argv: &[String], _cwd: Option<&Path>) -> Result<Output, String> {
            if argv.first().map(String::as_str) != Some("gh")
                || argv.get(1).map(String::as_str) != Some("pr")
                || argv.get(2).map(String::as_str) != Some("list")
            {
                return Err("unexpected external effect".into());
            }
            self.calls += 1;
            let merged = argv.windows(2).any(|pair| pair == ["--state", "merged"]);
            Ok(Output {
                code: 0,
                stdout: if merged {
                    "[]".into()
                } else {
                    self.prs.to_string()
                },
                stderr: String::new(),
            })
        }
        fn airship_bin(&self) -> &Path {
            Path::new("/fixture/airship")
        }
        fn framework_dir(&self) -> &Path {
            Path::new("/fixture/default")
        }
        fn warning(&mut self, _message: &str) {}
    }
    for (status, conclusion, expected) in [
        ("COMPLETED", "SUCCESS", "✓"),
        ("COMPLETED", "FAILURE", "✗"),
        ("IN_PROGRESS", "", "…"),
        ("PENDING", "", "…"),
        ("QUEUED", "", "…"),
    ] {
        for review in ["APPROVED", "CHANGES_REQUESTED", "REVIEW_REQUIRED"] {
            let pr = json!({"number":17,"headRefName":"topic","url":"https://forge.example/fixture/repo/pull/17","reviewDecision":review,"statusCheckRollup":[{"status":status,"conclusion":conclusion}]});
            let mut host = Fixture {
                prs: json!([pr]),
                calls: 0,
            };
            let unit = json!({"name":"lane","role":"build","repo":{"remote":"fixture/repo"},"branch":"topic","result":{"chips":[{"text":"retained","tone":"info"}]}});
            let mut second = unit.clone();
            second["name"] = json!("second");
            let reply = hook(
                "default.status",
                &json!({"hook":"status.collect","input":{"units":[unit,second]},"now":1704081600.125}),
                &mut host,
            )?;
            assert_eq!(reply["ok"], true);
            for name in ["lane", "second"] {
                let chips = reply["result"]["units"][name]["chips"]
                    .as_array()
                    .ok_or("chips missing")?;
                assert_eq!(chips[0]["text"], "retained");
                assert!(chips.iter().any(|chip| chip["text"] == expected));
                assert_eq!(
                    chips.iter().any(|chip| chip["text"] == "approved"),
                    review == "APPROVED"
                );
                assert_eq!(
                    chips.iter().any(|chip| chip["text"] == "changes"),
                    review == "CHANGES_REQUESTED"
                );
            }
            assert_eq!(host.calls, 2);
            for side in ["src", "dst"] {
                let reply = hook(
                    "default.move",
                    &json!({"hook":"move.preflight","input":{"side":side,"spec":{"branch":"topic","repo":{"remote":"fixture/repo"}}}}),
                    &mut host,
                )?;
                let checks = reply["result"]["checks"]
                    .as_array()
                    .ok_or("checks missing")?;
                assert_eq!(!checks.is_empty(), side == "src" && status != "COMPLETED");
            }
        }
    }
    Ok(())
}
