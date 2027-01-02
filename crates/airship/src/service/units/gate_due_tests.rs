use super::completion_tests::{finish, launch, launch_with};
use super::start_tests::{Fixture, TestResult, failure, local, run, service};
use super::*;
use airship_framework_default::native;

#[derive(Default)]
pub(super) struct Forge {
    merged_at: u64,
    build_label: Option<String>,
}

impl native::Host for Forge {
    fn run(&mut self, argv: &[String], cwd: Option<&Path>) -> native::Result<native::Output> {
        let label = || {
            argv.windows(2)
                .find(|pair| pair[0] == "--label")
                .map(|pair| pair[1].clone())
        };
        let stdout = match argv.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            [
                "git",
                "config",
                "--get-regexp",
                r"^hook\..*\.event$",
                "^commit-msg$",
            ] => {
                return Ok(native::Output {
                    code: 1,
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }
            ["git", "rev-parse", "--show-toplevel", "--git-path", "hooks"] => {
                let tree = cwd.ok_or("missing fixture worktree")?;
                format!("{}\n.git/hooks\n", tree.display())
            }
            ["git", "rev-parse", ..] => "fixture-head".into(),
            ["git", "rev-list", ..] => "1".into(),
            ["git", "ls-remote", "--symref", ..] => "ref: refs/heads/main\tHEAD".into(),
            ["git", ..] | ["gh", "label", "create", ..] => String::new(),
            ["/fixture/airship", "exec", ..] => {
                json!({"ok":true,"data":{"last_message":"SUMMARY: fixture"}}).to_string()
            }
            ["gh", "pr", "create", ..] => {
                self.build_label = label();
                "https://example.invalid/project/pull/7".into()
            }
            ["gh", "pr", "list", "--state", "merged", ..]
                if self.build_label.is_none() || label() == self.build_label =>
            {
                json!([{"number":7,"mergedAt":self.merged_at}]).to_string()
            }
            ["gh", "pr", "list", ..] => "[]".into(),
            _ => return Err("unexpected fixture command".into()),
        };
        Ok(native::Output {
            code: 0,
            stdout,
            stderr: String::new(),
        })
    }
    fn airship_bin(&self) -> &Path {
        Path::new("/fixture/airship")
    }
    fn framework_dir(&self) -> &Path {
        Path::new("/fixture/default")
    }
    fn warning(&mut self, _: &str) {}
}

#[test]
fn gate_due_finds_the_build_runners_parent_label_after_a_gate() -> TestResult {
    let fixture = Fixture::new()?;
    let prompt = fixture.0.join("prompt.md");
    std::fs::write(&prompt, "Synthetic build")?;
    let mut forge = Forge {
        merged_at: 9001,
        build_label: None,
    };
    let build = native::runner(
        "default.build",
        json!({"unit":"build","unit_id":"u-build","launch_id":"first","parent":"origin:u-one","parent_name":"planner",
            "base":"main","branch":"topic","ref":"synthetic","cwd":fixture.0,"prompt_file":prompt}),
        &fixture.0,
        &mut forge,
    )?;
    assert_eq!(build["status"], "done", "{build}");
    assert_eq!(forge.build_label.as_deref(), Some("airship:planner"));
    let request = json!({"hook":"tick.check","id":"gate-due","now":10000,
        "settings":{"gate.every_merges":1},"input":{"main_gates":{"u-one":9000},
        "units":[{"unit_id":"u-one","name":"planner","role":"orchestrator","started":8000,"common_identity":[1,2]}]}});
    let reply = native::hook("default.ticks", &request, &mut forge)?;
    assert_eq!(reply["result"]["actions"][0]["unit"], "planner");
    Ok(())
}

#[test]
fn gate_due_recovers_only_verified_owned_main_gates_after_close_before_tick() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let first = service(&fixture.0).await?;
        let framework = crate::framework_builtin::loader(&first.home, &json!({}), false)
            .load("default", &Value::Null)?;
        assert!(
            framework.document["ticks"]["checks"]
                .as_array()
                .is_some_and(|checks| checks.iter().any(native::gate_check))
        );
        let mut owner = launch(&first, "planner", None, 71).await?;
        let mut other = launch(&first, "other", None, 72).await?;
        let root = first.home.clone();
        let identity = tokio::task::spawn_blocking(move || -> TestResult<_> {
            let git = executable("git");
            units::plain::git(&git, &root, &["init", "-b", "main"])?;
            units::plain::git(&git, &root, &["init", "-b", "main", "nested"])?;
            std::fs::create_dir(root.join("src"))?;
            Ok(units::worktree::common_identity(&git, &root)?)
        })
        .await??;
        let fetched = now() - 60;
        let gate = |spec: &mut Value| {
            let head = "a".repeat(40);
            let path = first.home.join("worktrees").join("gate");
            spec["worktree"] = json!({"source":first.home,"path":path,"base":head,"branch":"",
                "compare":head,"detach":true,"disposable":true,"git":"/fixture/git",
                "common":first.home.join(".git"),"common_identity":identity,"default_fetch_started":fetched});
            spec["tags"] = json!({"role":"gate"});
            spec["runner"]["argv"] =
                json!(["/fixture/airship", "--framework-builtin", "default.gate"]);
            spec["runner"]["specification"] = json!({"kind":"lane","role":"gate","ref":"","framework":framework.identity,
                "flags":{"role":"gate"},"base":head,"worktree":{"path":path,"head":head,"detach":true}});
        };
        let green = launch_with(&first, "green", Some(&owner.id), 73, gate).await?;
        let red = launch_with(&first, "red", Some(&other.id), 74, gate).await?;
        let prefix = launch_with(&first, "prefix", Some(&other.id), 75, |spec| {
            gate(spec);
            spec["runner"]["specification"]["flags"]["prs"] = json!("12,13");
        })
        .await?;
        let _running = launch_with(&first, "running", Some(&other.id), 76, gate).await?;
        let named_fetch = fetched - 1;
        let named = launch_with(&first, "named", Some(&owner.id), 77, |spec| {
            gate(spec);
            spec["worktree"]["default_fetch_started"] = json!(named_fetch);
            let runner = &mut spec["runner"]["specification"];
            runner["ref"] = json!("main");
            runner["vars"] = json!({"default_branch":"main"});
        })
        .await?;
        for (lane, status) in [(&red, "failed"), (&prefix, "done"), (&named, "done")] {
            finish(
                &first,
                lane,
                json!({"launch_id":lane.launch_id,"status":status,"summary":"gate passed"}),
            )
            .await?;
            units::request(
                &first.writer,
                Request::Transition {
                    unit: lane.id.clone(),
                    operation: lane.operation_id.clone(),
                    phase: "closed".into(),
                    diagnostic: None,
                },
            )
            .await?;
        }
        finish(
            &first,
            &green,
            json!({"launch_id":green.launch_id,"status":"done","summary":"passed"}),
        )
        .await?;
        let paths = &first
            .units
            .as_ref()
            .ok_or("missing context")?
            .launcher
            .paths;
        paths.test_connection()?.execute(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<256)
             INSERT INTO units SELECT 'pr-'||i,'pr-'||i,host,json_set(spec,'$.parent',?1),
                'pr-'||i,NULL,NULL,phase,NULL,1,started,closed,operation_id
             FROM units CROSS JOIN n WHERE id=?2",
            [&owner.id, &prefix.id],
        )?;
        drop(first);
        let service = service(&fixture.0).await?;
        let saved = snapshot(&service).await.map_err(failure)?;
        owner.started -= 3600;
        other.started -= 3600;
        let owners = [&owner, &other];
        let input =
            session_cmds::gate_input(&service, &saved.units, &owners, &framework, &json!({}))
                .await
                .map_err(failure)?;
        assert_eq!(input["main_gates"], json!({&owner.id:fetched}));
        let mut request = json!({"hook":"tick.check","id":"gate-due","now":green.started+60,
            "settings":{"gate.every_merges":1},"input":input});
        let tick = |request: &Value, merged_at| {
            native::hook(
                "default.ticks",
                request,
                &mut Forge {
                    merged_at,
                    build_label: None,
                },
            )
        };
        let first = tick(&request, fetched - 1)?;
        assert_eq!(first["result"]["actions"][0]["unit"], "other");
        assert_eq!(first["result"]["actions"].as_array().map(Vec::len), Some(1));
        request["state"] = first["state"].clone();
        request["state"][&other.id] = first["result"]["actions"][0]["seen"].clone();
        request["input"]["main_gates"] = json!({});
        assert_eq!(tick(&request, fetched - 1)?["result"]["actions"], json!([]));
        assert!(fetched + 1 < green.started);
        for merged in [fetched, fetched + 1, green.started, green.started + 1] {
            let next = tick(&request, merged)?;
            assert_eq!(next["result"]["actions"][0]["unit"], "planner");
            assert_eq!(next["result"]["actions"].as_array().map(Vec::len), Some(1));
        }
        let mut stale = green.clone();
        stale.launch_id = units::new_launch_id()?;
        let mut foreign = green.clone();
        foreign
            .spec
            .runner
            .as_mut()
            .ok_or("missing runner")?
            .specification["framework"] = json!("custom");
        let mut worktree_owner = owner.clone();
        worktree_owner.spec.worktree = green.spec.worktree.clone();
        let mut subdir = owner.clone();
        subdir.spec.cwd = service.home.join("src").display().to_string();
        for planner in [&worktree_owner, &subdir] {
            let live = session_cmds::gate_input(
                &service,
                std::slice::from_ref(&green),
                &[planner],
                &framework,
                &json!({}),
            )
            .await
            .map_err(failure)?;
            assert_eq!(live["main_gates"], input["main_gates"]);
        }
        let eligible = [(
            owner.id.clone(),
            units::FetchOwner {
                since: owner.started,
                common_identity: identity,
            },
        )]
        .into();
        let closed = session_cmds::gate_input(&service, &[], &[&owner], &framework, &json!({}))
            .await
            .map_err(failure)?;
        assert_eq!(closed["main_gates"], json!({&owner.id:named_fetch}));
        let mut legacy = green.clone();
        let mut unverified = named.clone();
        for lane in [&mut legacy, &mut unverified] {
            lane.spec
                .worktree
                .as_mut()
                .ok_or("intent")?
                .default_fetch_started = None;
        }
        let mut late = green.clone();
        late.spec
            .worktree
            .as_mut()
            .ok_or("intent")?
            .default_fetch_started = Some(green.started + 1);
        let invalid = session_cmds::verified_gates(
            &service,
            [stale, foreign, legacy, late, unverified].iter(),
            &eligible,
            &framework,
            now(),
        )
        .await
        .map_err(failure)?;
        assert_eq!(invalid, json!({}));
        let mut nested = owner.clone();
        nested.spec.cwd = service.home.join("nested").display().to_string();
        let mut unrelated = owner.clone();
        unrelated.spec.cwd = fixture.0.join("different").display().to_string();
        worktree_owner
            .spec
            .worktree
            .as_mut()
            .ok_or("intent")?
            .common_identity = (0, 0);
        for planner in [&nested, &unrelated, &worktree_owner] {
            request["input"] = session_cmds::gate_input(
                &service,
                &saved.units,
                &[planner],
                &framework,
                &json!({}),
            )
            .await
            .map_err(failure)?;
            assert_eq!(request["input"]["main_gates"], json!({}));
            assert_eq!(
                tick(&request, fetched - 1)?["result"]["actions"][0]["unit"],
                "planner"
            );
        }
        Ok(())
    })
}

#[test]
fn gate_due_keeps_a_renamed_owners_former_label() -> TestResult {
    use airship_engine::units::session_ops::{self, Action, Mutation};
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let framework = crate::framework_builtin::loader(&service.home, &json!({}), false)
            .load("default", &Value::Null)?;
        launch(&service, "planner", None, 71).await?;
        let owner = snapshot(&service).await.map_err(failure)?.units[0].clone();
        let caller = local(service.uid, &service.host, "fixture", "launch")?;
        let mut spec = owner.spec.clone();
        spec.launch.unit = "lead".into();
        let rename = session_ops::Request::Mutate(Box::new(Mutation {
            authorization: Authorization::for_caller(&caller, false, Some("fixture"))?,
            generation: service.generation.clone(),
            key: RequestKey::generate(now())?,
            command: "rename".into(),
            payload: json!({}),
            unit: Some(owner.id.clone()),
            revision: owner.revision,
            action: Action::Rename {
                name: "lead".into(),
                spec: Box::new(spec),
            },
            dry_run: false,
        }));
        let session_ops::Reply::Intent(operation) =
            session_ops::request(&service.writer, rename).await?
        else {
            return Err("missing rename intent".into());
        };
        let finish = session_ops::Request::Finish {
            operation,
            result: json!({}),
        };
        session_ops::request(&service.writer, finish).await?;
        for (reused, expected) in [(false, json!(["planner"])), (true, json!([]))] {
            if reused {
                launch(&service, "planner", None, 72).await?;
            }
            let saved = snapshot(&service).await.map_err(failure)?;
            let lead = saved
                .units
                .iter()
                .find(|unit| unit.id == owner.id)
                .ok_or("missing owner")?;
            let input =
                session_cmds::gate_input(&service, &saved.units, &[lead], &framework, &json!({}))
                    .await
                    .map_err(failure)?;
            assert_eq!(input["units"][0]["name"], "lead");
            assert_eq!(input["units"][0]["former_names"], expected);
        }
        Ok(())
    })
}
