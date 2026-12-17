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
        json!({"unit":"lane","unit_id":"u-build","launch_id":"first","base":"main","ref":"synthetic task","cwd":root,"prompt_file":root.join("prompt.md")}),
        &root,
        &mut host,
    );
    std::fs::remove_dir_all(&root)?;
    let result = result?;
    assert_eq!(host.turns, 1);
    assert_eq!(result["summary"], "no changes", "{result}");
    Ok(())
}

#[test]
fn native_lane_done_publishes_saved_success_and_failure_before_exit()
-> Result<(), Box<dyn std::error::Error>> {
    use serde_json::{Value, json};
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        process::{Command, Stdio},
    };
    let root = std::env::temp_dir().join(airship_engine::units::new_launch_id()?);
    fs::create_dir(&root)?;
    let result = (|| {
        let home = root.canonicalize()?;
        let dir = home.join("units/original");
        let cwd = home.join("worktrees/project/original");
        fs::create_dir_all(&dir)?;
        fs::create_dir_all(&cwd)?;
        let init = Command::new("git")
            .env_clear()
            .env("HOME", &home)
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .current_dir(&cwd)
            .args(["init", "--separate-git-dir"])
            .arg(home.join("repository"))
            .stdin(Stdio::null())
            .output()?;
        assert!(init.status.success(), "{init:?}");
        fs::write(cwd.join("Cargo.toml"), "fixture")?;
        fs::write(home.join("keep"), "outside")?;
        let fixture = r#"
case "$1" in
    _rehydrate) exit 0 ;;
    _finish) cd "$AIRSHIP_UNIT_DIR" || exit 4
        [ "$2" = "$AIRSHIP_UNIT_ID" ] && [ -s result.json ] || exit 3
        cat result.json > recorded ;;
    *) exit 2 ;;
esac"#;
        for (file, body) in [
            (
                "git",
                r#"if [ "$1" = rev-parse ]; then echo fixture; else PATH=/bin:/usr/bin exec git "$@"; fi"#,
            ),
            ("fixture", fixture),
        ] {
            fs::write(dir.join(file), format!("#!/bin/sh\n{body}\n"))?;
            fs::set_permissions(dir.join(file), fs::Permissions::from_mode(0o700))?;
        }
        let oversized = "head -c 1200000 /dev/zero; exit 1";
        let replace = r#"mv "$PWD" "$HOME/moved" && mkdir -p "$PWD/target" &&
            cp .git Cargo.toml "$PWD/" && echo replacement > "$PWD/target/keep""#;
        let redirect = r#"mv "$PWD" "$HOME/moved" && ln -s "$HOME/moved" "$PWD""#;
        let track = r#"mkdir -p Target && echo tracked > Target/source &&
            git add -f Target/source && [ "$(git ls-files)" = Target/source ]"#;
        for (unit, resume, script, code, status) in [
            ("u-first", "0", "exit 0", 0, "done"),
            ("u-foreign", "1", "exit 0", 1, "failed"),
            ("u-first", "1", "exit 1", 0, "done"),
            ("u-next", "0", oversized, 1, "failed"),
            ("u-link", "0", "exit 0", 0, "done"),
            ("u-mismatch", "0", "exit 0", 0, "done"),
            ("u-moved", "0", r#"mv "$PWD" "$HOME/moved""#, 0, "done"),
            ("u-replaced", "0", replace, 0, "done"),
            ("u-redirected", "0", redirect, 0, "done"),
            ("u-tracked", "0", track, 0, "done"),
        ] {
            let target = cwd.join("target");
            if unit == "u-link" {
                std::os::unix::fs::symlink(&home, &target)?;
            } else {
                fs::create_dir_all(target.join("debug"))?;
                fs::write(target.join("debug/output"), "build")?;
                std::os::unix::fs::symlink(&home, target.join("external"))?;
            }
            let declared = if unit == "u-mismatch" { &home } else { &cwd };
            let launch = airship_engine::units::new_launch_id()?;
            let spec = json!({"unit":"original","base":"HEAD","cwd":cwd,"worktree":{"path":declared},"settings":{"gate.command":script}});
            fs::write(dir.join("spec.json"), spec.to_string())?;
            let output = Command::new(env!("CARGO_BIN_EXE_airship"))
                .args(["--framework-builtin", "default.gate"])
                .env_clear()
                .env("HOME", &home)
                .env("AIRSHIP_HOME", &home)
                .env("AIRSHIP_TEST_NO_SERVICES", "1")
                .env("AIRSHIP_BIN", dir.join("fixture"))
                .env("AIRSHIP_LAUNCH", &launch)
                .env("AIRSHIP_UNIT", "original")
                .env("AIRSHIP_UNIT_ID", unit)
                .env("AIRSHIP_RESUME", resume)
                .env("AIRSHIP_SPEC", dir.join("spec.json"))
                .env("AIRSHIP_UNIT_DIR", &dir)
                .env("PATH", format!("{}:/bin:/usr/bin", dir.display()))
                .current_dir(&cwd)
                .stdin(Stdio::null())
                .output()?;
            assert_eq!(output.status.code(), Some(code), "{output:?}");
            if matches!(unit, "u-moved" | "u-replaced" | "u-redirected") {
                if unit == "u-replaced" {
                    assert_eq!(fs::read_to_string(target.join("keep"))?, "replacement\n");
                    fs::rename(&cwd, home.join("replacement"))?;
                } else if unit == "u-redirected" {
                    assert!(cwd.is_symlink());
                    fs::remove_file(&cwd)?;
                }
                fs::rename(home.join("moved"), &cwd)?;
            }
            if unit == "u-tracked" {
                assert_eq!(fs::read_to_string(cwd.join("Target/source"))?, "tracked\n");
                assert!(!String::from_utf8_lossy(&output.stderr).contains("Could not clean"));
            }
            match unit {
                "u-link" => {
                    assert!(target.is_symlink());
                    fs::remove_file(target)?;
                }
                "u-mismatch" | "u-tracked" | "u-moved" | "u-replaced" | "u-redirected" => {
                    assert_eq!(fs::read_to_string(target.join("debug/output"))?, "build");
                    fs::rename(target, cwd.join(unit))?;
                }
                _ => assert!(!target.exists()),
            }
            assert_eq!(fs::read_to_string(home.join("keep"))?, "outside");
            assert!(cwd.join("Cargo.toml").exists());
            let recorded: Value = serde_json::from_slice(&fs::read(dir.join("recorded"))?)?;
            assert_eq!(recorded["status"], status);
            assert_eq!(recorded["launch_id"], launch);
            let receipt = json!({"unit":"renamed","finished":true,"result":recorded});
            assert!(serde_json::to_vec(&receipt)?.len() < 1024 * 1024);
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })();
    fs::remove_dir_all(root)?;
    result
}
