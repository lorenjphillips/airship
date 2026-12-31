use super::*;
use airship_engine::runtimes::RunnerLaunch;
#[test]
fn dependency_detection_keeps_frozen_precedence_and_workspace_scope()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "airship-dependency-{}",
        engine_units::new_launch_id()?
    ));
    fs::create_dir(&root)?;
    let result = (|| {
        fs::create_dir(root.join("web"))?;
        fs::create_dir(root.join("api"))?;
        fs::write(
            root.join("api/pyproject.toml"),
            "[tool.uv.workspace]\nmembers=[]\n",
        )?;
        let files = [
            "web/package-lock.json",
            "web/pnpm-lock.yaml",
            "api/uv.lock",
            "Cargo.lock",
        ]
        .map(String::from);
        let jobs = detectors(&root, &files).map_err(|failure| io::Error::other(failure.message))?;
        assert_eq!(jobs.len(), 2);
        assert!(
            jobs.iter()
                .any(|job| job.argv == ["pnpm", "install", "--frozen-lockfile"])
        );
        assert!(
            jobs.iter()
                .any(|job| job.argv == ["uv", "sync", "--frozen", "--all-packages"])
        );
        assert!(detectors(&root, &["../outside/package-lock.json".into()]).is_err());
        std::os::unix::fs::symlink(std::env::temp_dir(), root.join("outside"))?;
        assert!(detectors(&root, &["outside/package-lock.json".into()]).is_err());
        Ok::<_, Box<dyn std::error::Error>>(())
    })();
    fs::remove_dir_all(root)?;
    result
}
#[test]
fn only_the_builtin_gate_extends_the_dependency_bound() {
    let limit = |mode: &str, minutes: u64| {
        dependencies::dependency_limit(Some(&engine_units::Runner {
            argv: ["airship", "--framework-builtin", mode]
                .map(String::from)
                .into(),
            directory: String::new(),
            login_shell: None,
            specification: json!({"settings":{"gate.timeout_minutes":minutes}}),
            failure: None,
        }))
    };
    let shared = dependencies::dependency_limit(None);
    assert_eq!(limit("default.gate", 90), Duration::from_secs(5400));
    assert_eq!(limit("default.gate", 1), shared);
    assert_eq!(limit("default.build", 90), shared);
}
#[test]
fn shell_arguments_keep_reserved_characters_literal() {
    assert_eq!(shell_quote("plain"), "'plain'");
    assert_eq!(shell_quote("a'$(command)"), "'a'\"'\"'$(command)'");
}

#[test]
fn quiet_turns_expire_only_without_new_output() {
    let start = tokio::time::Instant::now();
    let after = |minutes: u64| start + Duration::from_secs(minutes * 60);
    let mut quiet = execution::Quiet::new(start);
    assert!(!quiet.expired(0, after(119)));
    assert!(!quiet.expired(10, after(119)));
    assert!(!quiet.expired(10, after(238)));
    assert!(!quiet.expired(11, after(239)));
    assert!(quiet.expired(11, after(359)));
    let mut silent = execution::Quiet::new(start);
    assert!(silent.expired(0, after(120)));
}
#[test]
fn structured_turns_require_completion_even_on_a_clean_exit() {
    use airship_engine::runtimes::{antigravity::Antigravity, codex::Codex, stub::Stub};

    let codex = Codex::default();
    let claude = Stub {
        executable: "/fixture/airship".into(),
    };
    for (runtime, partial, failure, usage, completion) in [
        (
            &codex as &(dyn Runtime + Sync),
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"partial review"}}"#,
            r#"{"type":"error","message":"interrupted"}"#,
            r#"{"type":"token_count","info":{"last_token_usage":{"input_tokens":42}}}"#,
            r#"{"type":"turn.completed"}"#,
        ),
        (
            &claude,
            r#"{"type":"assistant","session_id":"s","message":{"content":[{"type":"text","text":"partial review"}]}}"#,
            r#"{"type":"result","session_id":"s","subtype":"error_max_turns","is_error":true,"permission_denials":[{"tool_name":"Edit"}]}"#,
            r#"{"type":"usage","session_id":"s","usage":{"input_tokens":42}}"#,
            r#"{"type":"result","session_id":"s","subtype":"success","is_error":false,"result":"finished","permission_denials":[{"tool_name":"Read"}]}"#,
        ),
    ] {
        let mut output = execution::TurnOutput::new(runtime, "s", Some(&RunnerLaunch::Exec));
        output.observe(partial);
        assert_eq!(output.receipt(0, json!({}))["exit"], 1);
        assert_eq!(output.receipt(124, json!({}))["exit"], 124);
        output.observe(failure);
        output.observe(usage);
        assert_eq!(output.receipt(0, json!({}))["exit"], 1);
        output.observe(completion);
        let result = output.receipt(0, json!({}));
        assert_eq!(result["exit"], 0);
        assert_eq!(result["tokens"], 42);
        assert!(matches!(
            result["last_message"].as_str(),
            Some("partial review" | "finished")
        ));
        assert_eq!(output.receipt(7, json!({}))["exit"], 7);
        output.observe(failure);
        assert_eq!(output.receipt(0, json!({}))["exit"], 1);
    }

    let mut output = execution::TurnOutput::new(&Antigravity, "", Some(&RunnerLaunch::Exec));
    output.observe("plain text");
    assert_eq!(output.receipt(0, json!({}))["exit"], 0);

    let done = r#"{"type":"result","session_id":"s","subtype":"success","is_error":false,"result":"finished"}"#;
    let mut output = execution::TurnOutput::new(&claude, "s", Some(&RunnerLaunch::Exec));
    for count in [4, 12] {
        let usage = json!({"type":"assistant","session_id":"s",
            "message":{"usage":{"input_tokens":count,"output_tokens":3}}});
        output.observe(&usage.to_string());
    }
    output.observe(done);
    assert_eq!(output.receipt(0, json!({}))["tokens"], 15);
    for invalid in [
        r#"{"type":"result","subtype":"success","is_error":false,"result":"finished"}"#,
        r#"{"type":"result","session_id":"other","subtype":"success","is_error":false,"result":"finished"}"#,
        r#"{"type":"assistant","session_id":"s","message":{"content":[]}}"#,
        "malformed",
    ] {
        let mut output = execution::TurnOutput::new(&claude, "s", Some(&RunnerLaunch::Exec));
        assert_eq!(output.observe(done).as_deref(), Some("s"));
        output.observe(invalid);
        assert_eq!(output.receipt(0, json!({}))["exit"], 1);
    }
}
#[tokio::test]
async fn a_bound_step_without_evidence_stays_unfinished_on_repeated_exec()
-> units::start_tests::TestResult {
    use units::start_tests::{Fixture, failure, local, service};
    let fixture = Fixture::new()?;
    let mut service = service(&fixture.0).await?;
    let context = service.units.as_mut().ok_or("missing context")?;
    context.runtimes.insert(
        "codex".into(),
        Arc::new(airship_engine::runtimes::codex::Codex::default()),
    );
    let framework = crate::framework_builtin::loader(&service.home, &Value::Null, false)
        .active(&context.framework, &Value::Null);
    let unit =
        units::completion_tests::launch_with(&service, "moved", Some("parent"), 71, |spec| {
            spec["framework"] = json!(framework.identity);
            spec["runtime"] = json!("codex");
            spec["runner"]["specification"]["settings"] = json!({"launch.codex_app_server":null});
        })
        .await?;
    let caller = local(service.uid, &service.host, &unit.id, &unit.launch_id)?;
    let mut recovery = command(CommandId::Exec, false);
    recovery
        .arguments
        .insert("recover_only".into(), json!("prior"));
    let refusal = exec(&service, &caller, &recovery, &unit)
        .await
        .err()
        .ok_or("recovery created an attempt")?;
    assert_eq!(refusal.code, "busy");
    assert!(
        read(&service, &unit, "agent")
            .await
            .map_err(failure)?
            .is_none()
    );
    let mut step = begin(
        &service,
        &caller,
        &unit,
        Intent {
            key: "agent",
            runtime: "codex",
            provider: None,
            session: "11111111-2222-4333-8444-555555555555".into(),
            again: false,
        },
    )
    .await
    .map_err(failure)?;
    for phase in ["running", "unfinished"] {
        step = transition(&service, &caller, &step, phase, None)
            .await
            .map_err(failure)?;
    }
    for _ in 0..2 {
        let refusal = exec(&service, &caller, &command(CommandId::Exec, false), &unit)
            .await
            .err()
            .ok_or("replayed a bound step")?;
        assert_eq!(refusal.code, "busy", "{}", refusal.message);
        let saved = read(&service, &unit, "agent")
            .await
            .map_err(failure)?
            .ok_or("step lost")?;
        assert_eq!(saved.revision, step.revision);
    }
    Ok(())
}

#[test]
fn ended_server_output_requires_the_recorded_thread_and_turn() -> units::start_tests::TestResult {
    let fixture = units::start_tests::Fixture::new()?;
    let runtime = airship_engine::runtimes::codex::Codex::default();
    let thread = "11111111-2222-4333-8444-555555555555";
    let mut step: Step = serde_json::from_value(json!({
        "unit_id":"fixture","launch_id":"restart","key":"agent","runtime":"codex",
        "session_id":thread,"revision":1,"phase":"running",
        "execution":{"id":"one","window":"saved","directory":fixture.0,
            "dispatching":true,"stopped":true,"members":[],"exit":0}
    }))?;
    fs::write(fixture.0.join("exit"), "0")?;
    assert!(step_exec::ended(&step));
    let start = json!({"type":"thread.started","thread_id":thread});
    let turn = json!({"type":"turn.started","thread_id":thread,"turn_id":"first"});
    let done = json!({"type":"turn.completed","thread_id":thread,"turn_id":"first",
        "status":"completed","message":"verified"});
    for recovery_turn in [None, Some("first".into())] {
        let prefix = if recovery_turn.is_some() {
            String::new()
        } else {
            format!("{start}\n{turn}\n")
        };
        step.runner = Some(RunnerLaunch::AppServer {
            origin: "prior".into(),
            recovery_turn,
        });
        assert!(step.can_recover_turn("prior"));
        assert!(!step.can_recover_turn("restart"));
        for (field, value) in [
            ("turn_id", json!("first")),
            ("turn_id", json!("other")),
            ("turn_id", Value::Null),
            ("thread_id", json!("11111111-2222-4333-8444-666666666666")),
            ("status", json!("failed")),
        ] {
            let mut terminal = done.clone();
            terminal[field] = value;
            fs::write(fixture.0.join("stdout"), format!("{prefix}{terminal}\n"))?;
            let mut output =
                execution::TurnOutput::new(&runtime, &step.session_id, step.runner.as_ref());
            for line in step_exec::Tail::default().lines(&step, true)?.0 {
                output.observe(&line);
            }
            let result = output.receipt(0, json!({}));
            assert_eq!(result["exit"] == 0, terminal == done);
            if terminal != done {
                output.observe(&done.to_string());
                assert_ne!(output.receipt(0, json!({}))["exit"], 0);
            }
        }
    }
    Ok(())
}

#[test]
fn escaped_results_fit_the_transition_and_never_succeed_when_truncated() -> serde_json::Result<()> {
    let runtime = airship_engine::runtimes::stub::Stub {
        executable: "/fixture/airship".into(),
    };
    let mut output = execution::TurnOutput::new(&runtime, "s", Some(&RunnerLaunch::Exec));
    let line = json!({"type":"result","session_id":"s","subtype":"success","is_error":false,
        "result":"\"".repeat(440 * 1024),"permission_denials":[{"tool_input":"x".repeat(180 * 1024)}],
        "usage":{"input_tokens":23,"output_tokens":7}});
    output.observe(&line.to_string());
    for (status, expected) in [(0, 1), (7, 7)] {
        let result = output.receipt(
            status,
            json!({"key":"agent","session_id":"s","timed_out":false,"resumed":false}),
        );
        assert!(serde_json::to_vec(&result)?.len() <= 1024 * 1024);
        assert_eq!(result["exit"], expected);
        assert_eq!(result["tokens"], 30);
        assert_eq!(result["truncated"], true);
        assert!(!result["denied"][0].is_null());
    }
    Ok(())
}
#[test]
fn denied_events_past_the_budget_leave_one_marker() {
    let mut denied = execution::Denied::default();
    let large = "x".repeat(200 * 1024);
    for text in ["first", &large, &large, "late"] {
        denied.push(text);
    }
    assert_eq!(denied.events().len(), 3);
    assert_eq!(denied.events()[0], "first");
    assert!(denied.events()[2].contains("not recorded"));
}
fn command(command: CommandId, dry_run: bool) -> Invocation {
    Invocation {
        command,
        arguments: Default::default(),
        options: [("dry_run".to_owned(), json!(dry_run))]
            .into_iter()
            .collect(),
    }
}
#[test]
fn held_turns_leave_connections_for_control_commands() -> Result<(), Box<dyn std::error::Error>> {
    let control = Arc::new(tokio::sync::Semaphore::new(1));
    let turns = Arc::new(tokio::sync::Semaphore::new(1));
    let mut held = lifecycle::Admission::new(control.clone().try_acquire_owned()?, turns.clone());
    held.hold(&command(CommandId::Status, false))
        .map_err(|failure| failure.message)?;
    assert_eq!(
        (control.available_permits(), turns.available_permits()),
        (0, 1)
    );
    held.hold(&command(CommandId::Exec, false))
        .map_err(|failure| failure.message)?;
    assert_eq!(
        (control.available_permits(), turns.available_permits()),
        (1, 0)
    );
    let mut refused =
        lifecycle::Admission::new(control.clone().try_acquire_owned()?, turns.clone());
    let failure = refused
        .hold(&command(CommandId::Exec, false))
        .err()
        .ok_or("admitted")?;
    assert_eq!(failure.code, "busy");
    assert_eq!(failure.details["retryable"], true);
    assert!(refused.hold(&command(CommandId::Exec, true)).is_ok());
    drop(held);
    assert_eq!(turns.available_permits(), 1);
    Ok(())
}
