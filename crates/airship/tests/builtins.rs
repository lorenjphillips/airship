use airship::framework_builtin::invocation;
use airship_engine::framework::EntryPoint;
use std::path::{Path, PathBuf};

#[path = "builtins/review.rs"]
mod review;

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
        let request =
            json!({"hook":"tick.check","id":id,"input":{"units":[],"all":{"hosts":[]}},"state":{}});
        let reply = hook("default.ticks", &request, &mut host)?;
        assert_eq!(reply["ok"], true);
        let direct = local("default.ticks", &request);
        assert_eq!(direct, (id == "lane-done").then_some(reply));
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

struct Commands {
    root: std::path::PathBuf,
    turn: String,
    turn_status: Option<Result<i32, String>>,
    projection: Option<serde_json::Value>,
    warnings: Vec<String>,
    pull: String,
    turns: Vec<Vec<String>>,
    calls: Vec<Vec<String>>,
    before_lease: Vec<String>,
    lose_post_reply: bool,
}

impl airship_framework_default::native::Host for Commands {
    fn run(
        &mut self,
        argv: &[String],
        cwd: Option<&Path>,
    ) -> Result<airship_framework_default::native::Output, String> {
        self.calls.push(argv.to_vec());
        if argv.iter().any(|arg| arg.starts_with("--force-with-lease")) {
            let first = std::mem::take(&mut self.before_lease);
            if !first.is_empty() && self.run(&first, cwd)?.code != 0 {
                return Err("racing push failed".into());
            }
        }
        let reply = |stdout: &str| {
            Ok(airship_framework_default::native::Output {
                code: 0,
                stdout: stdout.into(),
                stderr: String::new(),
            })
        };
        match argv.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["gh", "pr", "create" | "comment" | "review", ..] if self.lose_post_reply => {
                return Err("lost forge response".into());
            }
            ["gh", "pr", "view", ..] => {
                return reply(&self.pull);
            }
            ["gh", "issue", "view", ..] => {
                return reply(r#"{"number":7,"title":"Issue wording"}"#);
            }
            ["gh", "pr", "list", "--state", "all", ..] => {
                let body = self
                    .calls
                    .iter()
                    .find(|call| call.starts_with(&["gh", "pr", "create"].map(String::from)))
                    .and_then(|call| call.windows(2).find(|pair| pair[0] == "--body"))
                    .ok_or("no attempted PR to reconcile")?;
                return reply(
                    &serde_json::json!([{"number":9,"headRefName":"topic","body":body[1]}])
                        .to_string(),
                );
            }
            ["gh", "pr", "list", ..] => return reply("[]"),
            ["gh", "pr", "create", ..] => {
                return reply("https://example.invalid/project/pull/9");
            }
            ["gh", ..] | ["/fixture/airship", "_rehydrate", ..] => return reply(""),
            ["/fixture/airship", "repo", "ls", ..] => {
                return reply(
                    &serde_json::json!({"data":{"repos":[{"trusted":true,"identity":{},"path":cwd}]}})
                        .to_string(),
                );
            }
            _ => {}
        }
        let output = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(cwd.unwrap_or(&self.root))
            .env_clear()
            .env("HOME", &self.root)
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|failure| failure.to_string())?;
        Ok(airship_framework_default::native::Output {
            code: output.status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&output.stdout).into(),
            stderr: String::from_utf8_lossy(&output.stderr).into(),
        })
    }
    fn turn(
        &mut self,
        argv: &[String],
        _: Option<&Path>,
    ) -> Result<airship_framework_default::native::Output, String> {
        self.turns.push(argv.to_vec());
        if let Some(agent) = self.projection.take() {
            let last = argv
                .windows(2)
                .find(|a| a[0] == "--last-message")
                .ok_or("missing output")?;
            let path = Path::new(&last[1]);
            std::fs::write(
                path.with_file_name("exec.json"),
                serde_json::json!({"agent":agent}).to_string(),
            )
            .and_then(|_| std::fs::write(path, agent["last_message"].as_str().unwrap_or_default()))
            .map_err(|e| e.to_string())?;
        }
        let code = match self.turn_status.take() {
            Some(status) => status?,
            None => i32::from(
                serde_json::from_str::<serde_json::Value>(&self.turn)
                    .is_ok_and(|v| v["ok"] == false),
            ),
        };
        Ok(airship_framework_default::native::Output {
            code,
            stdout: self.turn.clone(),
            stderr: String::new(),
        })
    }
    fn airship_bin(&self) -> &Path {
        Path::new("/fixture/airship")
    }
    fn framework_dir(&self) -> &Path {
        Path::new("/fixture/default")
    }
    fn warning(&mut self, message: &str) {
        self.warnings.push(message.into());
    }
}

struct Checkout {
    host: Commands,
    source: std::path::PathBuf,
}

impl Drop for Checkout {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.host.root);
    }
}

impl Checkout {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(airship_engine::units::new_launch_id()?);
        std::fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let mut checkout = Self {
            source: root.join("source"),
            host: Commands {
                root,
                turn: String::new(),
                turn_status: None,
                projection: None,
                warnings: vec![],
                pull: r#"{"number":7,"title":"Synthetic","headRefName":"topic"}"#.into(),
                turns: vec![],
                calls: vec![],
                before_lease: vec![],
                lose_post_reply: false,
            },
        };
        std::fs::write(
            checkout.host.root.join(".gitconfig"),
            "[user]\nname = Fixture\nemail = fixture@example.invalid\n[init]\ndefaultBranch = main\n",
        )?;
        std::fs::create_dir(&checkout.source)?;
        let root = checkout.host.root.clone();
        checkout.git(&root, &["init", "--bare", "origin"])?;
        let origin = root.join("origin").display().to_string();
        let source = checkout.source.clone();
        checkout.git(&source, &["init"])?;
        checkout.git(&source, &["remote", "add", "origin", &origin])?;
        checkout.commit("base")?;
        checkout.git(&source, &["push", "origin", "main"])?;
        Ok(checkout)
    }
    fn git(&mut self, cwd: &Path, args: &[&str]) -> Result<String, String> {
        use airship_framework_default::native::Host;
        let argv = std::iter::once("git")
            .chain(args.iter().copied())
            .map(String::from)
            .collect::<Vec<_>>();
        let output = self.host.run(&argv, Some(cwd))?;
        if output.code == 0 {
            Ok(output.stdout.trim().to_owned())
        } else {
            Err(format!("{args:?}: {}", output.stderr))
        }
    }
    fn commit(&mut self, name: &str) -> Result<String, Box<dyn std::error::Error>> {
        let source = self.source.clone();
        std::fs::write(source.join(name), name)?;
        self.git(&source, &["add", "-A"])?;
        self.git(&source, &["commit", "-m", &format!("Add {name}")])?;
        Ok(self.git(&source, &["rev-parse", "HEAD"])?)
    }
    fn resolve(&mut self, reference: &str, delegated: bool) -> Result<serde_json::Value, String> {
        airship_framework_default::native::hook(
            "default.roles",
            &serde_json::json!({"hook":"role.resolve","settings":{},"input":{"role":"gate",
                "ref":reference,"flags":{},"caller":{"cwd":self.source,"delegated":delegated}}}),
            &mut self.host,
        )
        .map(|reply| reply["result"].clone())
    }
}

#[test]
fn gate_ref_selects_the_commit_that_is_tested() -> Result<(), Box<dyn std::error::Error>> {
    let mut checkout = Checkout::new()?;
    let source = checkout.source.clone();
    let main = checkout.git(&source, &["rev-parse", "HEAD"])?;
    checkout.git(&source, &["checkout", "-b", "topic"])?;
    let pushed = checkout.commit("pushed")?;
    checkout.git(
        &source,
        &["push", "origin", "topic", "topic:refs/pull/7/head"],
    )?;
    checkout.git(&source, &["push", "origin", "topic:remote-only"])?;
    let local = checkout.commit("local")?;
    for (reference, expected) in [
        ("HEAD", &local),
        ("HEAD~1", &pushed),
        ("topic", &local),
        ("origin/topic", &pushed),
        ("remote-only", &pushed),
        ("main", &main),
        ("7", &pushed),
        ("#7", &pushed),
        (pushed.as_str(), &pushed),
        (&pushed[..10], &pushed),
    ] {
        let resolved = checkout.resolve(reference, false)?;
        assert_eq!(
            resolved["cwd"]["base"], **expected,
            "{reference}: {resolved}"
        );
        assert_eq!(resolved["cwd"]["detach"], true);
    }
    let object = checkout.host.root.join("numeric");
    std::fs::write(
        &object,
        "tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\nauthor Fixture <fixture@example.invalid> 1000000000 +0000\ncommitter Fixture <fixture@example.invalid> 1000000000 +0000\n\nAdd 92\n",
    )?;
    let numeric = checkout.git(
        &source,
        &[
            "hash-object",
            "-t",
            "commit",
            "-w",
            &object.display().to_string(),
        ],
    )?;
    assert_eq!(numeric, "8701094110cc5ed9869a14e77a3a59f6817d5a73");
    let marked = format!("#{}", &numeric[..10]);
    for (reference, delegated, expected) in [
        ("8701094", false, Some(&numeric)),
        ("8701094110", false, Some(&numeric)),
        ("8701094110", true, None),
        ("870109", false, None),
        (marked.as_str(), false, None),
    ] {
        let resolved = checkout.resolve(reference, delegated)?;
        assert_eq!(
            resolved["cwd"]["base"].as_str(),
            expected.map(String::as_str),
            "{reference}: {resolved}"
        );
    }
    checkout.git(
        &source,
        &["push", "origin", "topic~1:refs/pull/8701094/head"],
    )?;
    let resolved = checkout.resolve("8701094", false)?;
    assert_eq!(resolved["cwd"]["base"], *pushed, "{resolved}");
    checkout.git(&source, &["branch", "local-only"])?;
    checkout.git(
        &source,
        &["update-ref", "refs/remotes/origin/deleted", &pushed],
    )?;
    for reference in ["topic", "origin/topic", "7", &pushed] {
        let resolved = checkout.resolve(reference, true)?;
        assert_eq!(resolved["cwd"]["base"], *pushed, "{reference}: {resolved}");
    }
    for reference in [
        "HEAD",
        "head",
        "@",
        "topic~1",
        "FETCH_HEAD",
        "local-only",
        "origin/deleted",
        &pushed[..10],
    ] {
        let resolved = checkout.resolve(reference, true)?;
        assert_eq!(
            resolved["refuse"]["code"], "bad_ref",
            "{reference}: {resolved}"
        );
    }
    checkout.git(&source, &["checkout", "-B", "diverged", &main])?;
    checkout.commit("first")?;
    checkout.git(&source, &["push", "origin", "diverged"])?;
    checkout.git(&source, &["reset", "--hard", &main])?;
    checkout.commit("second")?;
    let unknown = "f".repeat(40);
    for reference in [
        "missing",
        "origin/deleted",
        "9",
        "diverged",
        &unknown,
        "--help",
        "main topic",
        "a..b",
    ] {
        let resolved = checkout.resolve(reference, false)?;
        assert_eq!(
            resolved["refuse"]["code"], "bad_ref",
            "{reference}: {resolved}"
        );
        assert!(resolved["cwd"].is_null());
    }
    assert!(checkout.resolve("", false)?["cwd"].is_null());

    let tested = checkout.host.root.join("tested");
    let path = tested.display().to_string();
    checkout.git(&source, &["worktree", "add", "--detach", &path, &pushed])?;
    let unit = checkout.host.root.join("unit");
    std::fs::create_dir(&unit)?;
    let result = airship_framework_default::native::runner(
        "default.gate",
        serde_json::json!({"unit":"gate","unit_id":"u-gate","launch_id":"first","base":pushed,
            "ref":"topic","cwd":tested,"flags":{},
            "settings":{"gate.command":"test -f pushed && ! test -f local"}}),
        &unit,
        &mut checkout.host,
    )?;
    assert_eq!(result["status"], "done", "{result}");
    assert_eq!(result["data"]["head"], pushed);
    assert_eq!(result["data"]["ref"], "topic");
    assert_eq!(
        result["summary"],
        format!("gate passed for topic at {}", &pushed[..10])
    );
    Ok(())
}

#[test]
fn gate_reports_a_ref_that_changes_its_own_script() -> Result<(), Box<dyn std::error::Error>> {
    let mut checkout = Checkout::new()?;
    let source = checkout.source.clone();
    let script = |body: &str| -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let path = source.join(".airship/gate");
        std::fs::create_dir_all(source.join(".airship"))?;
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n"))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
    };
    std::fs::write(source.join("Makefile"), "check:\n\ttrue\n")?;
    script("test -f base")?;
    let original = checkout.commit("original")?;
    checkout.git(&source, &["push", "origin", "main"])?;
    let behind = checkout.commit("behind")?;
    script("test -f changed && exit 0; exit 1")?;
    let changed = checkout.commit("changed")?;
    std::fs::remove_file(source.join(".airship/gate"))?;
    let removed = checkout.commit("removed")?;
    checkout.git(&source, &["checkout", "-B", "main", &original])?;
    script("exit 1")?;
    checkout.commit("advanced")?;
    checkout.git(&source, &["push", "origin", "main"])?;
    checkout.git(
        &source,
        &["push", "origin", &format!("{changed}:refs/heads/trunk")],
    )?;
    let origin = checkout.host.root.join("origin");
    checkout.git(&origin, &["symbolic-ref", "HEAD", "refs/heads/trunk"])?;
    let tested = checkout.host.root.join("tested");
    let path = tested.display().to_string();
    checkout.git(&source, &["worktree", "add", "--detach", &path, &original])?;
    for (index, (commit, default, expected)) in [
        (&behind, "main", serde_json::json!(false)),
        (&changed, "main", serde_json::json!(true)),
        (&removed, "main", serde_json::json!(true)),
        (&changed, "missing", serde_json::Value::Null),
        (&changed, "", serde_json::json!(false)),
        (&removed, "", serde_json::json!(true)),
    ]
    .into_iter()
    .enumerate()
    {
        checkout.git(&tested, &["checkout", "--detach", commit])?;
        let unit = checkout.host.root.join(format!("unit-{index}"));
        std::fs::create_dir(&unit)?;
        let result = airship_framework_default::native::runner(
            "default.gate",
            serde_json::json!({"unit":"gate","unit_id":"u-gate","launch_id":"first","base":commit,
                "ref":"topic","cwd":tested,"flags":{},"settings":{},"repo":{"default_branch":default}}),
            &unit,
            &mut checkout.host,
        )?;
        assert_eq!(result["status"], "done", "{index}: {result}");
        assert_eq!(result["data"]["gate_script_changed"], expected, "{index}");
        assert_eq!(
            result["summary"]
                .as_str()
                .is_some_and(|summary| summary.contains(".airship/gate")),
            expected == true,
            "{index}: {result}"
        );
    }
    Ok(())
}

#[test]
fn runtime_failures_fail_every_agent_lane() -> Result<(), Box<dyn std::error::Error>> {
    let mut checkout = Checkout::new()?;
    let main = checkout.git(&checkout.source.clone(), &["rev-parse", "HEAD"])?;
    for (message, summary) in [
        (
            "Synthetic sign-in expired\nprivate detail",
            "Synthetic sign-in expired",
        ),
        (
            r#"{"error":{"code":"model_not_found","message":"Synthetic model is unavailable"}}"#,
            "Synthetic model is unavailable",
        ),
    ] {
        checkout.host.turn =
            serde_json::json!({"ok":true,"data":{"exit":1,"last_message":message}}).to_string();
        for role in ["build", "review", "resolve"] {
            let unit = checkout
                .host
                .root
                .join(airship_engine::units::new_launch_id()?);
            std::fs::create_dir(&unit)?;
            std::fs::write(unit.join("prompt.md"), "Synthetic")?;
            checkout.host.calls.clear();
            let result = airship_framework_default::native::runner(
                &format!("default.{role}"),
                serde_json::json!({"unit":"lane","unit_id":"u-lane","launch_id":"first",
                    "base":main,"branch":"topic","ref":"7","cwd":checkout.source,
                    "prompt_file":unit.join("prompt.md")}),
                &unit,
                &mut checkout.host,
            )?;
            assert_eq!(result["status"], "failed", "{role}: {result}");
            assert_eq!(
                result["summary"],
                format!("Agent runtime failed (exit 1): {summary}")
            );
            assert!(!checkout.host.calls.iter().any(|call| {
                call.iter()
                    .any(|arg| ["comment", "push", "create"].contains(&arg.as_str()))
            }));
        }
    }
    Ok(())
}

#[test]
fn task_context_is_compact_and_never_cut() -> Result<(), Box<dyn std::error::Error>> {
    let mut checkout = Checkout::new()?;
    let main = checkout.git(&checkout.source.clone(), &["rev-parse", "HEAD"])?;
    checkout.host.turn =
        serde_json::json!({"ok":true,"data":{"exit":0,"last_message":"VERDICT: ready"}})
            .to_string();
    for (comments, inline) in [(2, true), (400, false)] {
        let rows: Vec<_> = (0..comments)
            .map(|n| {
                serde_json::json!({"id":"node","author":{"login":"reviewer"},"reactionGroups":[{"content":"EYES"}],
                    "body":format!("Finding {n}: {}", "λ \"quoted\" ".repeat(6))})
            })
            .collect();
        checkout.host.pull =
            serde_json::json!({"number":7,"title":"Synthetic","headRefName":"topic","body":"",
            "isDraft":false,"closedAt":null,"comments":rows,
            "labels":[{"id":"node","name":"urgent","color":"5319e7","description":""}]})
            .to_string();
        let unit = checkout
            .host
            .root
            .join(airship_engine::units::new_launch_id()?);
        std::fs::create_dir(&unit)?;
        std::fs::write(unit.join("prompt.md"), "Extra text")?;
        airship_framework_default::native::runner(
            "default.review",
            serde_json::json!({"unit":"lane","unit_id":"u-lane","launch_id":"first","base":main,
                "ref":"7","cwd":checkout.source,"prompt_file":unit.join("prompt.md")}),
            &unit,
            &mut checkout.host,
        )?;
        let turn = checkout.host.turns.last().ok_or("missing turn")?;
        let path = turn
            .windows(2)
            .find(|pair| pair[0] == "--prompt-file")
            .map(|pair| pair[1].clone())
            .ok_or("missing prompt")?;
        let message = std::fs::read_to_string(path)?;
        assert!(message.starts_with("Extra text\n"));
        let start = message.trim_end().lines().last().ok_or("context")?;
        let saved = unit.join("task-context.json");
        let context: serde_json::Value = if inline {
            assert!(!saved.exists());
            serde_json::from_str(start)?
        } else {
            assert!(message.contains(&saved.display().to_string()));
            assert!(message.len() < 20_000);
            serde_json::from_slice(&std::fs::read(&saved)?)?
        };
        assert!(context.to_string().starts_with(start));
        assert_eq!(context["isDraft"], false);
        assert_eq!(context["labels"], serde_json::json!(["urgent"]));
        assert!(context.get("body").is_none() && context.get("closedAt").is_none());
        let kept = context["comments"].as_array().ok_or("comments")?;
        assert_eq!(kept.len(), comments);
        for (kept, sent) in kept.iter().zip(&rows) {
            assert_eq!(
                *kept,
                serde_json::json!({"author":sent["author"],"body":sent["body"]})
            );
        }
    }
    Ok(())
}

#[test]
fn build_pr_uses_the_owner_name_and_commit_subject() -> Result<(), Box<dyn std::error::Error>> {
    let mut checkout = Checkout::new()?;
    let source = checkout.source.clone();
    let main = checkout.git(&source, &["rev-parse", "HEAD"])?;
    checkout.git(&source, &["fetch", "origin"])?;
    checkout.git(&source, &["checkout", "-b", "topic"])?;
    checkout.commit("feature")?;
    checkout.commit("cleanup")?;
    checkout.host.turn =
        serde_json::json!({"ok":true,"data":{"exit":0,"last_message":"SUMMARY: Done"}}).to_string();
    let unit = checkout.host.root.join("unit");
    std::fs::create_dir(&unit)?;
    std::fs::write(unit.join("prompt.md"), "Synthetic")?;
    let result = airship_framework_default::native::runner(
        "default.build",
        serde_json::json!({"unit":"lane","unit_id":"u-lane","launch_id":"first","base":main,
            "branch":"topic","ref":"7","cwd":source,"prompt_file":unit.join("prompt.md"),
            "parent":"origin:u-owner","parent_name":"planner"}),
        &unit,
        &mut checkout.host,
    )?;
    assert_eq!(result["status"], "done", "{result}");
    let create = checkout
        .host
        .calls
        .iter()
        .find(|call| call.starts_with(&["gh", "pr", "create"].map(String::from)))
        .ok_or("missing PR creation")?;
    let value = |flag: &str| {
        create
            .windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str())
    };
    assert_eq!(value("--title"), Some("Add feature (#7)"));
    assert_eq!(value("--label"), Some("airship:planner"));
    Ok(())
}

#[test]
fn published_text_hides_local_paths_and_passes_the_commit_hook()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let mut checkout = Checkout::new()?;
    let source = checkout.source.clone();
    let root = checkout.host.root.clone();
    let main = checkout.git(&source, &["rev-parse", "HEAD"])?;
    let lane = root.join("lane");
    let path = lane.display().to_string();
    checkout.git(&source, &["worktree", "add", "-b", "topic", &path])?;
    std::fs::write(lane.join("feature"), "feature")?;
    checkout.git(&lane, &["add", "-A"])?;
    let title = format!("{} /fixture/demo/secret.txt", "x".repeat(106));
    checkout.git(&lane, &["commit", "-m", &title])?;
    let hooks = root.join("hooks");
    std::fs::create_dir(&hooks)?;
    let hook = hooks.join("commit-msg");
    let script = "#!/bin/sh\ncp \"${1%/*}/runner.json\" \"${1%/*}/during.json\" || exit 1\n! grep -q forbidden \"$1\" || { cat \"$1\"; exit 3; }\necho edited >> \"$1\"\n";
    std::fs::write(&hook, script)?;
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))?;
    let global = hooks.display().to_string();
    checkout.git(&source, &["config", "--global", "core.hooksPath", &global])?;
    let plain = "See https://example.invalid/tmp/a and [the guide](docs/guide.md).";
    for (role, post_as, step) in [
        ("build", "", "create"),
        ("review", "comment", "comment"),
        ("review", "review", "review"),
        ("resolve", "", "comment"),
    ] {
        let unit = root.join(airship_engine::units::new_launch_id()?);
        std::fs::create_dir(&unit)?;
        std::fs::write(unit.join("prompt.md"), "Synthetic")?;
        let mut spec = serde_json::json!({"unit":"lane","unit_id":"u-lane","launch_id":"first",
            "base":main,"branch":"topic","ref":"7","cwd":lane,"settings":{"review.post_as":post_as},
            "prompt_file":unit.join("prompt.md")});
        let report = unit.join("report.md").display().to_string();
        let mut message = format!(
            "{plain}\nChanged {path}/src/lib.rs:4, forbidden.\nFull notes: [report]({report})"
        );
        if role == "review" {
            message.push_str("\nVERDICT: ready");
        }
        checkout.host.turn =
            serde_json::json!({"ok":true,"data":{"last_message":message}}).to_string();
        checkout.host.calls.clear();
        let mode = format!("default.{role}");
        let run = airship_framework_default::native::runner;
        let refused = run(&mode, spec.clone(), &unit, &mut checkout.host)?;
        assert_eq!(refused["status"], "failed", "{role}: {refused}");
        let summary = refused["summary"].as_str().unwrap_or_default();
        assert!(summary.contains(step) && summary.contains("commit-msg hook"));
        assert!(!summary.contains("forbidden"));
        assert!(
            !checkout
                .host
                .calls
                .iter()
                .any(|call| call[0] == "gh" && call[2] == step)
        );
        std::fs::copy(unit.join("during.json"), unit.join("runner.json"))?;
        std::fs::write(&hook, script.replace("forbidden", "absent"))?;
        spec["resume"] = serde_json::json!(true);
        spec["launch_id"] = serde_json::json!("second");
        checkout.host.lose_post_reply = role == "build";
        let mut done = run(&mode, spec.clone(), &unit, &mut checkout.host)?;
        std::fs::write(&hook, script)?;
        if role == "build" {
            assert_eq!(done["status"], "failed");
            assert!(
                !checkout
                    .host
                    .calls
                    .iter()
                    .any(|call| call.windows(2).any(|args| args == ["--state", "all"]))
            );
            checkout.host.lose_post_reply = false;
            spec["launch_id"] = serde_json::json!("third");
            done = run(&mode, spec, &unit, &mut checkout.host)?;
            assert_eq!(done["data"]["pr"], 9);
        }
        assert_eq!(done["status"], "done", "{role}: {done}");
        let mut posted = checkout.host.calls.clone();
        posted.retain(|call| call[0] == "gh" && call[2] == step);
        assert_eq!(posted.len(), 1, "{role}: {posted:?}");
        if step == "create" {
            let title = posted[0]
                .windows(2)
                .find(|pair| pair[0] == "--title")
                .ok_or("missing title")?;
            assert_eq!(title[1], format!("{}… (#7)", "x".repeat(106)));
        }
        let body = posted[0]
            .windows(2)
            .find(|pair| pair[0] == "--body")
            .map(|pair| pair[1].as_str())
            .ok_or("missing body")?;
        assert!(body.contains(plain), "{body}");
        assert!(body.contains("Changed src/lib.rs:4, forbidden.\nFull notes: report\n"));
        assert!(!body.contains(&root.display().to_string()) && !body.contains("edited"));
        assert!(!unit.join("publish-text.md").exists());
    }
    Ok(())
}

#[test]
fn moved_review_screens_source_paths_and_never_replays_an_uncertain_post()
-> Result<(), Box<dyn std::error::Error>> {
    use airship_engine::moves::carry;
    use airship_framework_default::native::runner;
    use serde_json::json;
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        process::{Command, Stdio},
    };

    let mut checkout = Checkout::new()?;
    let root = checkout.host.root.clone();
    let source = checkout.source.clone();
    let unit = root.join("unit");
    fs::create_dir(&unit)?;
    let mut spec = json!({"unit":"lane","unit_id":"u-lane","launch_id":"first",
        "base":"HEAD","branch":"topic","ref":"7","cwd":source,"prompt_file":unit.join("prompt.md")});
    let mode = "default.review";
    if let Some(bundle) = std::env::var_os("AIRSHIP_TEST_REVIEW_BUNDLE") {
        fs::write(unit.join("prompt.md"), "Synthetic")?;
        checkout.host.turn = json!({"ok":true,"data":{"last_message":
            "See [report](/fixture//demo/units/report.md) and `/state/sample/My Files/private/log.txt`.\nVERDICT: ready"}}).to_string();
        checkout.host.pull = json!({"number":7,"isCrossRepository":true}).to_string();
        let hooks = source.join("hooks");
        fs::create_dir(&hooks)?;
        let hook = hooks.join("commit-msg");
        fs::write(&hook, "#!/bin/sh\ntouch ran\n")?;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&hooks, &alias)?;
        for path in [Path::new("hooks"), &hooks, &alias] {
            checkout.git(
                &source,
                &["config", "core.hooksPath", path.to_str().ok_or("path")?],
            )?;
            let refused = runner(mode, spec.clone(), &unit, &mut checkout.host)?;
            assert!(!source.join("ran").exists());
            assert_eq!(refused["status"], "failed");
            assert!(
                !checkout
                    .host
                    .calls
                    .iter()
                    .any(|call| call[0] == "gh" && call[2] == "comment")
            );
            spec["resume"] = json!(true);
        }
        carry::export(&unit, Path::new(&bundle))?;
        return Ok(());
    }
    let bundle = root.join("bundle");
    let vault = root.join("vault");
    fs::create_dir(&bundle)?;
    fs::create_dir(&vault)?;
    let child = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "builtins::moved_review_screens_source_paths_and_never_replays_an_uncertain_post",
        ])
        .env("AIRSHIP_TEST_REVIEW_BUNDLE", &bundle)
        .env("HOME", "/fixture/demo")
        .env("AIRSHIP_HOME", "/state/sample")
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .output()?;
    assert!(child.status.success(), "{child:?}");
    carry::import(
        &bundle,
        &unit,
        &vault,
        &[
            ("/fixture/demo", "/fixture/new"),
            ("/state/sample", "/state/new"),
        ],
    )?;
    spec["resume"] = json!(true);
    spec["launch_id"] = json!("moved");
    checkout.host.lose_post_reply = true;
    let lost = runner(mode, spec.clone(), &unit, &mut checkout.host)?;
    assert_eq!(lost["status"], "failed");
    checkout.host.lose_post_reply = false;
    let retry = runner(mode, spec, &unit, &mut checkout.host)?;
    assert_eq!(retry["status"], "failed");
    let posts = checkout
        .host
        .calls
        .iter()
        .filter(|call| call[0] == "gh" && call[2] == "comment")
        .collect::<Vec<_>>();
    assert_eq!(posts.len(), 1);
    let body = posts[0]
        .windows(2)
        .find(|pair| pair[0] == "--body")
        .ok_or("missing comment")?;
    assert!(body[1].starts_with("See report and `log.txt`."));
    Ok(())
}

#[test]
fn a_lane_never_pushes_the_default_branch() -> Result<(), Box<dyn std::error::Error>> {
    for (branch, head, refusal) in [
        ("topic", "trunk", ""),
        ("main", "trunk", ""),
        ("trunk", "trunk", "refusing to push the default branch"),
        ("topic", "", "cannot determine the default branch"),
    ] {
        let mut checkout = Checkout::new()?;
        let source = checkout.source.clone();
        let origin = checkout.host.root.join("origin");
        let base = checkout.git(&source, &["rev-parse", "HEAD"])?;
        checkout.git(&source, &["push", "origin", "main:trunk"])?;
        if head.is_empty() {
            checkout.git(&origin, &["update-ref", "--no-deref", "HEAD", &base])?;
        } else {
            let head = format!("refs/heads/{head}");
            checkout.git(&origin, &["symbolic-ref", "HEAD", &head])?;
        }
        for args in [
            ["update-ref", "refs/remotes/origin/old", &base],
            [
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/old",
            ],
        ] {
            checkout.git(&source, &args)?;
        }
        checkout.git(&source, &["checkout", "-B", branch])?;
        checkout.commit("feature")?;
        checkout.host.turn =
            serde_json::json!({"ok":true,"data":{"exit":0,"last_message":"SUMMARY: Done"}})
                .to_string();
        checkout.host.calls.clear();
        let unit = checkout.host.root.join("unit");
        std::fs::create_dir(&unit)?;
        std::fs::write(unit.join("prompt.md"), "Synthetic")?;
        let result = airship_framework_default::native::runner(
            "default.build",
            serde_json::json!({"unit":"lane","unit_id":"u-lane","launch_id":"first","base":base,
                "branch":branch,"ref":"7","cwd":source,"prompt_file":unit.join("prompt.md")}),
            &unit,
            &mut checkout.host,
        )?;
        let calls = &checkout.host.calls;
        let pushed = calls.iter().any(|call| call[..2] == ["git", "push"]);
        assert_eq!(pushed, refusal.is_empty(), "{branch}: {result}");
        if refusal.is_empty() {
            assert_eq!(result["status"], "done", "{branch}: {result}");
            assert!(
                calls
                    .iter()
                    .any(|call| call.windows(2).any(|pair| pair == ["--base", "trunk"])),
                "{calls:?}"
            );
        } else {
            assert_eq!(result["status"], "failed", "{branch}: {result}");
            let summary = result["summary"].as_str().unwrap_or_default();
            assert!(summary.contains(refusal), "{branch}: {result}");
        }
    }
    Ok(())
}

#[test]
fn restart_retries_failed_turns_and_preserves_completed_reviews()
-> Result<(), Box<dyn std::error::Error>> {
    use airship_framework_default::native::runner;
    use serde_json::json;
    let mut checkout = Checkout::new()?;
    let source = checkout.source.clone();
    let main = checkout.git(&source, &["rev-parse", "HEAD"])?;
    checkout.git(&source, &["checkout", "-b", "topic"])?;
    std::fs::write(source.join("partial"), "partial")?;
    let unit = checkout.host.root.join("unit");
    std::fs::create_dir(&unit)?;
    std::fs::write(unit.join("prompt.md"), "Synthetic")?;
    let mut spec = json!({"unit":"lane","unit_id":"u-lane","launch_id":"first",
        "base":main,"branch":"topic","ref":"7","cwd":source,"prompt_file":unit.join("prompt.md")});
    let failure = json!({"exit":1,"last_message":"Synthetic limit"});
    checkout.host.turn = json!({"ok":true,"data":failure}).to_string();
    checkout.host.projection = Some(failure);
    let failed = runner("default.build", spec.clone(), &unit, &mut checkout.host)?;
    assert_eq!(
        failed["summary"],
        "Agent runtime failed (exit 1): Synthetic limit. Unpushed work is committed on topic"
    );
    assert!(
        checkout
            .git(&source, &["status", "--porcelain"])?
            .is_empty()
    );
    assert!(!checkout.host.turns[0].contains(&"--again".into()));

    spec["resume"] = json!(true);
    spec["launch_id"] = json!("second");
    checkout.host.turn = json!({"ok":true,"data":{"last_message":"SUMMARY: Done"}}).to_string();
    checkout.host.projection = Some(json!({"exit":0,"last_message":"SUMMARY: Done"}));
    let resumed = runner("default.build", spec.clone(), &unit, &mut checkout.host)?;
    assert!(checkout.host.turns[1].contains(&"--again".into()));
    assert_eq!(resumed["status"], "done", "{resumed}");

    let review = checkout.host.root.join("review");
    std::fs::create_dir(&review)?;
    spec["unit_id"] = json!("u-review");
    spec["resume"] = json!(false);
    let cause = "Storage IO failure (synthetic read)";
    let storage = json!({"ok":false,"error":{"code":"internal","message":cause}}).to_string();
    let ready = "VERDICT: ready";
    let mut agent = json!({"key":"agent","session_id":"old","exit":0,"timed_out":false,
        "last_message":ready,"denied":[]});
    let success = r#"{"ok":true}"#;
    let internal = r#"{"ok":false,"error":{"code":"internal","message":"runner step missing"}}"#;
    checkout.host.calls.clear();
    checkout.host.warnings.clear();
    for (name, status, stdout, message) in [
        ("unrelated", Ok(1), internal, ready),
        ("terminated", Ok(143), "", ready),
        ("interrupted", Ok(130), storage.as_str(), ready),
        ("cancelled", Err("cancelled".into()), "", ready),
        ("no-reply", Ok(1), "", ready),
        ("partial", Ok(0), success, "[MAJOR] Missing check"),
        ("invalid", Ok(0), success, "VERDICT: ready-ish"),
        ("inline", Ok(0), success, "Example VERDICT: ready"),
        ("unfinished", Ok(1), &storage, "VERDICT: ready\nChecking"),
    ] {
        let dir = checkout.host.root.join(name);
        std::fs::create_dir(&dir)?;
        let mut projected = agent.clone();
        projected["last_message"] = json!(message);
        checkout.host.projection = Some(projected);
        checkout.host.turn_status = Some(status);
        checkout.host.turn = stdout.into();
        let result = runner("default.review", spec.clone(), &dir, &mut checkout.host)?;
        assert_eq!(result["status"], "failed", "{name}: {result}");
        if message == ready {
            let turns = checkout.host.turns.len();
            let mut resume = spec.clone();
            resume["resume"] = json!(true);
            let result = runner("default.review", resume, &dir, &mut checkout.host)?;
            assert_eq!(result["status"], "failed", "{name}: {result}");
            assert_eq!(checkout.host.turns.len(), turns, "{name}");
        }
        assert!(
            !checkout.host.calls.iter().any(|call| {
                call[0] == "gh" && matches!(call[2].as_str(), "comment" | "review")
            })
        );
    }
    assert!(checkout.host.warnings.is_empty());
    checkout.host.turn = storage;
    std::fs::write(review.join("exec.json"), json!({"agent":agent}).to_string())?;
    std::fs::write(review.join("last-message.md"), ready)?;
    let stale = runner("default.review", spec.clone(), &review, &mut checkout.host)?;
    assert_eq!(stale["status"], "failed");
    assert_eq!(stale["summary"], cause);

    let message = "[MAJOR] Missing check\nVERDICT: changes-needed\n\n";
    agent["session_id"] = json!("new");
    agent["last_message"] = json!(message);
    agent["denied"] = json!(["synthetic denial"]);
    checkout.host.projection = Some(agent);
    checkout.host.turns.clear();
    spec["resume"] = json!(true);
    spec["launch_id"] = json!("third");
    let done = runner("default.review", spec.clone(), &review, &mut checkout.host)?;
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(done["data"]["verdict"], "changes-needed");
    assert_eq!(done["denied"], json!(["synthetic denial"]));
    assert!(
        checkout
            .host
            .warnings
            .iter()
            .any(|warning| warning.contains(cause))
    );
    spec["launch_id"] = json!("fourth");
    let resumed = runner("default.review", spec, &review, &mut checkout.host)?;
    assert_eq!(resumed["status"], "done");
    assert_eq!(checkout.host.turns.len(), 1);
    assert!(!checkout.host.turns[0].contains(&"--again".into()));
    let posts = checkout
        .host
        .calls
        .iter()
        .filter(|call| call[0] == "gh" && call[2] == "comment")
        .collect::<Vec<_>>();
    assert_eq!(posts.len(), 1);
    assert!(posts[0].iter().any(|arg| arg.starts_with(message)));
    Ok(())
}

#[test]
fn a_lost_service_leaves_the_lane_resumable() -> Result<(), Box<dyn std::error::Error>> {
    let mut checkout = Checkout::new()?;
    let source = checkout.source.clone();
    let main = checkout.git(&source, &["rev-parse", "HEAD"])?;
    checkout.git(&source, &["checkout", "-b", "topic"])?;
    std::fs::write(source.join("partial"), "partial")?;
    let unit = checkout.host.root.join("unit");
    std::fs::create_dir(&unit)?;
    std::fs::write(unit.join("prompt.md"), "Synthetic")?;
    let mut spec = serde_json::json!({"unit":"lane","unit_id":"u-lane","launch_id":"first",
        "base":main,"branch":"topic","ref":"7","cwd":source,"prompt_file":unit.join("prompt.md")});
    let mut run = |reason: &str, spec: &serde_json::Value| {
        checkout.host.turn = serde_json::json!({"ok":false,"error":{"code":"service_unavailable",
            "message":"Synthetic outage","details":{"reason":reason}}})
        .to_string();
        let outcome = airship_framework_default::native::runner(
            "default.build",
            spec.clone(),
            &unit,
            &mut checkout.host,
        );
        (outcome, checkout.git(&source, &["status", "--porcelain"]))
    };
    let (lost, status) = run("interrupted", &spec);
    assert!(lost.is_err_and(|failure| failure.contains("resumes from its checkpoint")));
    assert!(!unit.join("result.json").exists());
    assert_eq!(status?.trim(), "?? partial");
    spec["resume"] = serde_json::json!(true);
    let (refused, _) = run("permission_denied", &spec);
    assert_eq!(refused?["status"], "failed");
    assert!(unit.join("result.json").exists());
    Ok(())
}

#[test]
fn resolve_push_survives_a_rebase_and_never_leaves_one_half_done()
-> Result<(), Box<dyn std::error::Error>> {
    for (scenario, status, reason) in [
        ("rebased", "done", ""),
        ("rebased-moved", "failed", "nothing was pushed"),
        ("rebased-raced", "failed", "nothing was pushed"),
        ("conflicting", "failed", "nothing was pushed"),
        ("unfinished", "failed", "unfinished"),
    ] {
        let mut checkout = Checkout::new()?;
        let source = checkout.source.clone();
        let rewrite = scenario.starts_with("rebased");
        checkout.git(&source, &["checkout", "-b", "topic"])?;
        if scenario == "unfinished" {
            std::fs::write(source.join("clash"), "ours")?;
        }
        checkout.commit("feature")?;
        let head = checkout.commit("last")?;
        checkout.git(&source, &["push", "origin", "topic"])?;
        checkout.git(&source, &["checkout", "main"])?;
        if scenario == "unfinished" {
            std::fs::write(source.join("clash"), "theirs")?;
        }
        checkout.commit("newer-main")?;
        checkout.git(&source, &["push", "origin", "main"])?;
        checkout.git(&source, &["checkout", "-b", "other", &head])?;
        std::fs::write(source.join("shared"), "theirs")?;
        checkout.commit("other")?;
        if matches!(scenario, "rebased-moved" | "conflicting") {
            checkout.git(&source, &["push", "origin", "other:topic"])?;
        } else if scenario == "rebased-raced" {
            checkout.host.before_lease = ["git", "push", "origin", "other:topic"]
                .map(String::from)
                .to_vec();
        }
        checkout.git(&source, &["checkout", "topic"])?;
        if rewrite {
            checkout.git(&source, &["rebase", "main"])?;
        }
        let fixed = if scenario == "unfinished" {
            assert!(checkout.git(&source, &["rebase", "main"]).is_err());
            checkout.git(&source, &["rev-parse", "HEAD"])?
        } else {
            std::fs::write(source.join("shared"), "ours")?;
            checkout.commit("fix")?
        };
        checkout.host.turn =
            serde_json::json!({"ok":true,"data":{"last_message":"RESOLUTION: fixed"}}).to_string();
        let unit = checkout.host.root.join("unit");
        std::fs::create_dir(&unit)?;
        std::fs::write(unit.join("prompt.md"), "Synthetic")?;
        let result = airship_framework_default::native::runner(
            "default.resolve",
            serde_json::json!({"unit":"lane","unit_id":"u-lane","launch_id":"first",
                "base":head,"branch":"topic","ref":"7","cwd":source,
                "worktree":{"head":head},"prompt_file":unit.join("prompt.md")}),
            &unit,
            &mut checkout.host,
        )?;
        assert_eq!(result["status"], status, "{scenario}: {result}");
        assert!(
            result["summary"]
                .as_str()
                .is_some_and(|summary| summary.contains(reason)),
            "{scenario}: {result}"
        );
        let expected = match scenario {
            "rebased" => fixed.clone(),
            "unfinished" => head.clone(),
            _ => checkout.git(&source, &["rev-parse", "other"])?,
        };
        let remote = checkout.git(&source, &["ls-remote", "origin", "refs/heads/topic"])?;
        assert!(remote.starts_with(&expected), "{scenario}: {remote}");
        assert_eq!(checkout.git(&source, &["rev-parse", "HEAD"])?, fixed);
        assert_eq!(
            source.join(".git/rebase-merge").exists(),
            scenario == "unfinished",
            "{scenario}"
        );
        assert_eq!(
            checkout.git(&source, &["branch", "--show-current"])?,
            if scenario == "unfinished" {
                ""
            } else {
                "topic"
            }
        );
    }
    Ok(())
}
