use super::*;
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
fn stream_failure_overrides_a_clean_exit_until_completion() -> Result<(), &'static str> {
    let mut output = execution::TurnOutput::default();
    output.record("error", "interrupted".into());
    output.record("tokens", String::new());
    assert_eq!(output.exit(0), 1);
    assert_eq!(output.exit(124), 124);
    output.record("done", "recovered".into());
    assert_eq!(output.exit(0), 0);
    let runtime = airship_engine::runtimes::stub::Stub {
        executable: "/fixture/airship".into(),
    };
    let line = json!({"type":"result","subtype":"error_max_turns","is_error":true,
        "errors":["Turn limit reached"],"permission_denials":[{"tool_name":"Edit"}]});
    let parse = |line: Value| {
        runtime
            .parse_exec_line(&line.to_string())
            .ok_or("missing terminal event")
    };
    output.observe(parse(line)?);
    assert_eq!(output.exit(0), 1);
    output.observe(parse(json!({"type":"result","result":"finished",
        "permission_denials":[{"tool_name":"Read"}]}))?);
    assert_eq!(output.exit(0), 0);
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
