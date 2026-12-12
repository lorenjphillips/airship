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
    let mut request = json!({"hook":"role.resolve","input":{"role":"orchestrator","ref":"fixture","caller":{"unit":"parent","role":"orchestrator"}}});
    let local = airship_framework_default::native::static_reply;
    assert_eq!(
        local("default.roles", &request),
        Some(hook("default.roles", &request, &mut host)?)
    );
    assert_eq!(local("default.status", &request), None);
    request["dry_run"] = json!(true);
    assert_eq!(local("default.roles", &request), None);
    request["dry_run"] = json!(false);
    request["input"]["role"] = json!("review");
    assert_eq!(local("default.roles", &request), None);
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

#[test]
fn native_agent_turn_outlives_the_bounded_command_path() -> Result<(), Box<dyn std::error::Error>> {
    use airship_framework_default::native::{Host, Output, runner};
    use serde_json::json;
    struct Fixture {
        turns: usize,
    }
    impl Host for Fixture {
        fn run(&mut self, argv: &[String], _cwd: Option<&Path>) -> Result<Output, String> {
            let stdout = match argv.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["git", "rev-parse", ..] => "0123456789abcdef",
                ["git", "rev-list", ..] => "0",
                ["git", ..] => "",
                _ => return Err("framework subprocess timed out".into()),
            };
            Ok(Output {
                code: 0,
                stdout: stdout.into(),
                stderr: String::new(),
            })
        }
        fn turn(&mut self, argv: &[String], _cwd: Option<&Path>) -> Result<Output, String> {
            assert_eq!(argv[..4], ["/fixture/airship", "exec", "--key", "agent"]);
            self.turns += 1;
            Ok(Output {
                code: 0,
                stdout: json!({"ok":true,"data":{"last_message":"SUMMARY: synthetic"}}).to_string(),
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
    let root = std::env::temp_dir().join(format!("as-turn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root)?;
    std::fs::write(root.join("prompt.md"), "Synthetic task\n")?;
    let mut host = Fixture { turns: 0 };
    let result = runner(
        "default.build",
        json!({"unit":"lane","base":"main","ref":"synthetic task","cwd":root,"prompt_file":root.join("prompt.md")}),
        &root,
        &mut host,
    );
    std::fs::remove_dir_all(&root)?;
    let result = result?;
    assert_eq!(host.turns, 1);
    assert_eq!(result["summary"], "no changes", "{result}");
    Ok(())
}
