use super::super::audit::Background;
use super::lanes_tests::{Pair, pair};
use super::remote_completion_tests::{Process, completed, queue, ready};
use super::start_tests::{Fixture, TestResult, failure, local, run, service};
use super::*;
use airship_engine::{
    delivery as outbox,
    units::{Unit, steps},
};
use airship_framework_default::native;
use session_cmds::completions::Schedule;
use std::os::unix::fs::DirBuilderExt;

pub(super) async fn launch(
    service: &Service,
    name: &str,
    parent: Option<&str>,
    pid: u32,
) -> TestResult<Unit> {
    launch_with(service, name, parent, pid, |_| {}).await
}

pub(in crate::service) async fn launch_with(
    service: &Service,
    name: &str,
    parent: Option<&str>,
    pid: u32,
    configure: impl FnOnce(&mut Value),
) -> TestResult<Unit> {
    launch_receipt(service, name, parent, pid, configure, |unit| {
        Ok(serde_json::from_value(json!({
            "launch_id":unit.launch_id,"unit_id":unit.id,"pid":pid,"native_start":"ticks:1",
            "boot_id":"fixture-boot","uid":service.uid,"gid":service.uid,
            "oneshot":parent.is_some(),"read_only":false,"created_at":now()
        }))?)
    })
    .await
}

pub(super) async fn launch_receipt(
    service: &Service,
    name: &str,
    parent: Option<&str>,
    pid: u32,
    configure: impl FnOnce(&mut Value),
    root: impl FnOnce(&Unit) -> TestResult<storage::LaunchRoot>,
) -> TestResult<Unit> {
    let unit = begin(service, name, parent, configure).await?;
    let receipt = Request::Receipt {
        launch: unit.launch_id.clone(),
        pane: format!("%{pid}"),
        root: root(&unit)?,
    };
    units::request(&service.writer, receipt).await?;
    Ok(unit)
}

pub(in crate::service) async fn begin(
    service: &Service,
    name: &str,
    parent: Option<&str>,
    configure: impl FnOnce(&mut Value),
) -> TestResult<Unit> {
    let caller = local(service.uid, &service.host, "fixture", "launch")?;
    let mut spec = json!({
        "role":if parent.is_some() {"lane"} else {"orchestrator"},
        "runtime":"stub","cwd":service.home,"permissions":"ask","framework":"default",
        "parent":parent,"tags":{},"capabilities":[],"oneshot":parent.is_some(),
        "runner":parent.map(|_|json!({"argv":["fixture"],"directory":service.home,"specification":{"kind":"lane","role":"build"}})),
        "launch":{"unit":name,"cwd":service.home,"unit_dir":service.home.join(name),
            "mode":"tui","permission":"ask","allow":[],"extra_dirs":[],"env":{}}
    });
    configure(&mut spec);
    let spec = serde_json::from_value(spec)?;
    let begin = Request::Begin(Box::new(Begin {
        authorization: Authorization::for_caller(&caller, false, Some("fixture"))?,
        generation: service.generation.clone(),
        key: RequestKey::generate(now())?,
        command: "start".into(),
        payload: json!({"name":name}),
        name: name.into(),
        spec: Some(Box::new(spec)),
        launch_id: units::new_launch_id()?,
        slots: 20,
        settled: None,
        dry_run: false,
    }));
    let Reply::Accepted { unit, .. } = units::request(&service.writer, begin).await? else {
        return Err("missing unit".into());
    };
    Ok(*unit)
}

struct Forge {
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
        for (lane, status) in [
            (&red, "failed"),
            (&green, "done"),
            (&prefix, "done"),
            (&named, "done"),
        ] {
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
        drop(first);
        let service = service(&fixture.0).await?;
        let saved = snapshot(&service).await.map_err(failure)?;
        assert!(
            saved
                .units
                .iter()
                .any(|u| u.id == green.id && u.closed.is_some())
        );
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
        let named = saved
            .units
            .iter()
            .find(|unit| unit.id == named.id)
            .ok_or("missing named gate")?;
        let counted = session_cmds::gate_input(
            &service,
            std::slice::from_ref(named),
            &[&owner],
            &framework,
            &json!({}),
        )
        .await
        .map_err(failure)?;
        assert_eq!(counted["main_gates"], json!({&owner.id:named_fetch}));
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
        let invalid = session_cmds::gate_input(
            &service,
            &[stale, foreign, legacy, late, unverified],
            &[&owner],
            &framework,
            &json!({}),
        )
        .await
        .map_err(failure)?;
        assert_eq!(invalid["main_gates"], json!({}));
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

pub(super) fn unit_dir(service: &Service, name: &str) -> TestResult<std::path::PathBuf> {
    let dir = service.home.join("units").join(name);
    let mut private = std::fs::DirBuilder::new();
    private.recursive(true).mode(0o700).create(&dir)?;
    Ok(dir)
}

pub(super) async fn finish(service: &Service, lane: &Unit, result: Value) -> TestResult {
    let mut caller = local(service.uid, &service.host, &lane.id, &lane.launch_id)?;
    let dir = unit_dir(service, &lane.name)?;
    let path = dir.join("result.json");
    std::fs::write(&path, result.to_string())?;
    let command = Invocation {
        command: CommandId::InternalFinish,
        arguments: serde_json::Map::from_iter([("unit".into(), json!(lane.id))]),
        options: serde_json::Map::from_iter([("dry_run".into(), json!(false))]),
    };
    super::super::runners::dispatch(service, &mut caller, &command)
        .await
        .map_err(failure)?;
    std::fs::write(path, r#"{"status":"done","summary":"untrusted file"}"#)?;
    Ok(())
}

#[test]
fn lane_done_uses_current_runner_receipts_and_commits_once_with_the_owner_send() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let owner = launch(&service, "planner", None, 71).await?;
        let other = launch(&service, "other", None, 72).await?;
        let build = launch_with(&service, "lane-build", Some(&owner.id), 73, |spec| {
            spec["runner"]["specification"]["ref"] = json!("34");
        })
        .await?;
        let review = launch_with(&service, "lane-review", Some(&owner.id), 74, |spec| {
            spec["runner"]["specification"] = json!({"kind":"lane","role":"review","ref":"12"});
        })
        .await?;
        let failed = launch(&service, "failed", Some(&owner.id), 77).await?;
        finish(
            &service,
            &review,
            json!({"status":"done","summary":"1 MAJOR","data":{"verdict":"changes-needed"}}),
        )
        .await?;
        let resolve = launch_with(&service, "lane-resolve", Some(&owner.id), 76, |spec| {
            spec["runner"]["specification"] = json!({"kind":"lane","role":"resolve","ref":"12"});
        })
        .await?;
        finish(
            &service,
            &resolve,
            json!({"status":"done","summary":"PR #12"}),
        )
        .await?;
        let foreign = launch(&service, "private", Some(&other.id), 75).await?;
        let stale_result = json!({"launch_id":"different","status":"done","summary":"old"});
        assert!(finish(&service, &build, stale_result).await.is_err());
        let success = json!({"launch_id":build.launch_id,"status":"done","summary":"PR #42",
            "data":{"private":"details".repeat(50000)}});
        finish(&service, &build, success).await?;
        transition(&service, &build, "closed").await?;
        let caller = local(service.uid, &service.host, &failed.id, &failed.launch_id)?;
        let intent = json!({"key":"agent","revision":0,"unit_id":failed.id,"launch_id":failed.launch_id,
            "runtime":"stub","session_id":"unfinished","phase":"intent"});
        let begin = steps::Request::Begin {
            authorization: Authorization::for_caller(&caller, false, None)?,
            step: Box::new(serde_json::from_value(intent)?),
            again: false,
        };
        let intent = steps::request(&service.writer, begin)
            .await?
            .ok_or("missing intent")?;
        let id = units::new_launch_id()?;
        let execution = json!({"id":id,"directory":fixture.0,"window":format!("step-{id}"),
            "members":[],"dispatching":true,"stopped":false});
        let dispatching = steps::Request::Execution {
            runner: None,
            evidence_only: false,
            unit: failed.id.clone(),
            launch: failed.launch_id.clone(),
            key: intent.key,
            revision: intent.revision,
            execution: serde_json::from_value(execution)?,
        };
        let saved = steps::request(&service.writer, dispatching).await?;
        let failure_result = json!({"status":"failed","summary":"checks failed"});
        finish(&service, &failed, failure_result).await?;
        let current = steps::Request::Current {
            unit: failed.id.clone(),
        };
        let pending = steps::request(&service.writer, current).await?;
        assert_eq!(json!(pending), json!(saved));
        let blocked = json!({"status":"blocked","summary":"other scope","blocked":[{"question":"Which?","recommend":"A"}]});
        finish(&service, &foreign, blocked).await?;
        let mut stale = failed.clone();
        stale.launch_id = units::new_launch_id()?;
        let snapshot = snapshot(&service).await.map_err(failure)?;
        let closed = snapshot
            .units
            .iter()
            .find(|unit| unit.id == build.id && unit.closed.is_some())
            .ok_or("missing closed lane")?
            .clone();
        let mut lanes = vec![stale; 128];
        lanes.extend([closed, failed, foreign, resolve, review]);
        let owners = [&owner, &other];
        let rows = session_cmds::completion_input(&service, &lanes, &owners)
            .await
            .map_err(failure)?;
        assert!(serde_json::to_vec(&rows)?.len() < 2048);
        let framework = crate::framework_builtin::loader(&service.home, &json!({}), false)
            .load("default", &Value::Null)?;
        assert!(native::completion_check(
            &framework.document["ticks"]["checks"][0]
        ));
        let entry = framework
            .entry_point("/ticks/checks/0/exec")?
            .ok_or("no tick")?;
        let context = super::super::framework::context(&service.home, &service.host, None)
            .map_err(failure)?;
        let request = json!({"hook":"tick.check","id":"lane-done","input":rows});
        let reply = crate::framework_builtin::dispatch(
            &entry,
            "tick.check",
            &request,
            &context,
            Duration::from_secs(5),
        )
        .map_err(|e| e.failure)?;
        let actions = &reply.response["result"]["actions"];
        assert_eq!(actions.as_array().map(Vec::len), Some(2));
        let action = &actions[0];
        assert_eq!(action["unit_id"], owner.id);
        assert_eq!(
            action["text"],
            "build failed: checks failed [failed]\nresolve 12 done: PR #12 [lane-resolve]\nreview 12 done: 1 MAJOR, changes-needed [lane-review]\nbuild 34 done: PR #42 [lane-build]"
        );
        assert_eq!(
            actions[1]["text"],
            "build blocked: other scope [private]; Which? — recommend A"
        );

        let body = action["text"].as_str().ok_or("missing text")?;
        let text = airship_engine::tick::framework::message(body, "09:30", "lane-done")
            .ok_or("invalid tick")?;
        let caller = local(service.uid, &service.host, "fixture", "launch")?;
        let send = |target: &Unit, revision: u64| -> TestResult<outbox::Request> {
            Ok(outbox::Request::FrameworkSend(
                Box::new(outbox::Mutation {
                    authorization: Authorization::for_caller(&caller, false, None)?,
                    generation: service.generation.clone(),
                    key: RequestKey::generate(now())?,
                    action: outbox::Action::Send {
                        unit: target.id.clone(),
                        launch: Some(target.launch_id.clone()),
                        conversation_revision: Some(revision),
                        text: text.clone(),
                        draft: false,
                        attachments: vec![],
                    },
                    dry_run: false,
                    answered_by: None,
                }),
                outbox::FrameworkMessage {
                    check: "orch-done".into(),
                    min_gap: 0,
                    completions: serde_json::from_value(action["completions"].clone())?,
                    nudge: None,
                    finding: None,
                },
            ))
        };
        let writer = &service.writer;
        assert!(outbox::request(writer, send(&other, 0)?).await.is_err());
        assert!(outbox::request(writer, send(&owner, 1)?).await.is_err());
        outbox::request(writer, send(&owner, 0)?).await?;
        let mut throttled = send(&owner, 0)?;
        if let outbox::Request::FrameworkSend(_, message) = &mut throttled {
            message.min_gap = 1200;
            message.completions.clear();
        }
        assert!(outbox::request(writer, throttled).await.is_err());
        assert!(outbox::request(writer, send(&owner, 0)?).await.is_err());
        assert!(
            session_cmds::completion_input(&service, &lanes[128..], &[&owner])
                .await
                .map_err(failure)?["units"]
                == json!([])
        );
        let outbox::Reply::Queue(queue) =
            outbox::request(writer, outbox::Request::Queue(owner.id.clone())).await?
        else {
            return Err("no queue".into());
        };
        assert_eq!(queue.messages.len(), 1);
        assert_eq!(queue.messages[0].text, text);
        assert_eq!(queue.messages[0].status, "pending");
        let remote_launch = units::new_launch_id()?;
        let remote = |revision| -> TestResult<outbox::Request> {
            let mut request = send(&owner, revision)?;
            if let outbox::Request::FrameworkSend(_, message) = &mut request {
                message.completions = vec![("peer:u-synthetic".into(), remote_launch.clone())];
            }
            Ok(request)
        };
        assert!(outbox::request(writer, remote(1)?).await.is_err());
        assert!(
            session_cmds::state(&service, &owner.id)
                .await
                .map_err(failure)?
                .remote_reported
                .is_empty()
        );
        outbox::request(writer, remote(0)?).await?;
        assert!(outbox::request(writer, remote(0)?).await.is_err());
        let outbox::Reply::Queue(queue) =
            outbox::request(writer, outbox::Request::Queue(owner.id.clone())).await?
        else {
            return Err("no queue".into());
        };
        assert_eq!(queue.messages.len(), 2);
        Ok(())
    })
}

#[tokio::test(start_paused = true)]
async fn completion_checks_follow_changes_and_keep_a_floor() {
    let advance = |seconds| tokio::time::advance(Duration::from_secs(seconds));
    let mut schedule = Schedule::default();
    let gate = Default::default();
    let due = |schedule: &mut Schedule, revision| {
        schedule.observe(revision);
        schedule.take_due(&gate).is_some()
    };
    assert!(!due(&mut schedule, 1));
    advance(59).await;
    assert!(!due(&mut schedule, 2));
    advance(1).await;
    assert!(due(&mut schedule, 3));
    advance(3600).await;
    assert!(!due(&mut schedule, 3));
    assert!(!due(&mut schedule, 4));
    advance(60).await;
    assert!(due(&mut schedule, 4));
    for (wait, seconds) in [(20, 20), (1200, 1200), (0, 1)] {
        schedule.retry(wait);
        assert!(!due(&mut schedule, 4));
        advance(seconds - 1).await;
        assert!(!due(&mut schedule, 4));
        advance(1).await;
        assert!(due(&mut schedule, 4));
        assert!(!due(&mut schedule, 4));
    }
    assert!(!due(&mut schedule, 5));
    advance(30).await;
    schedule.retry(180);
    advance(30).await;
    assert!(due(&mut schedule, 5));
}

async fn report(background: &mut Background, service: &Arc<Service>, seconds: u64) -> TestResult {
    if !background.completions(service).await.map_err(failure)? {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::time::resume();
    }
    super::start_tests::guarded(async {
        while background.completions(service).await.map_err(failure)? {
            tokio::task::yield_now().await;
        }
        Ok(())
    })
    .await
}

async fn reporting(root: &Path) -> TestResult<Arc<Service>> {
    let mut service = quiet(root).await?;
    let context = service.units.as_mut().ok_or("missing context")?;
    context.framework = "default".into();
    context
        .read_adapters
        .insert("stub".into(), context.runtimes["stub"].read_adapter());
    Ok(Arc::new(service))
}

async fn passed(background: &mut Background, service: &Arc<Service>) -> TestResult<bool> {
    assert!(!background.completions(service).await.map_err(failure)?);
    tokio::time::advance(Duration::from_secs(60)).await;
    let ran = background.completions(service).await.map_err(failure)?;
    service.jobs.drain().await;
    Ok(ran)
}

#[tokio::test(start_paused = true)]
async fn completion_pass_sleeps_through_upkeep_and_wakes_on_any_unit_write() -> TestResult {
    let fixture = Fixture::new()?;
    let service = reporting(&fixture.0).await?;
    let mut background = Background::default();
    let owner = launch(&service, "planner", None, 71).await?;
    let lane = launch(&service, "work", Some(&owner.id), 72).await?;
    assert!(passed(&mut background, &service).await?);
    let saved = snapshot(&service).await.map_err(failure)?;
    let current = saved.units.iter().find(|unit| unit.id == owner.id);
    let mut state = session_cmds::state(&service, &owner.id)
        .await
        .map_err(failure)?;
    state.exited_seen = Some(now());
    let health = units::session_ops::Request::Health {
        unit: owner.id.clone(),
        launch: owner.launch_id.clone(),
        revision: current.ok_or("missing owner")?.revision,
        state: Box::new(state),
    };
    units::session_ops::request(&service.writer, health).await?;
    for _ in 0..6 {
        service.writer.submit(DbRequest::Maintain).await?;
        assert!(!passed(&mut background, &service).await?);
    }
    assert!(queue(&service, &owner).await?.messages.is_empty());
    let gate = service.tick_gate.lock().await;
    finish(&service, &lane, json!({"status":"done","summary":"done"})).await?;
    let busy = background.completions(&service).await.map_err(failure)?;
    tokio::time::advance(Duration::from_secs(60)).await;
    let still_busy = background.completions(&service).await.map_err(failure)?;
    drop(gate);
    assert!(background.completions(&service).await.map_err(failure)?);
    service.jobs.drain().await;
    assert!(!busy && !still_busy);
    assert_eq!(queue(&service, &owner).await?.messages.len(), 1);
    assert!(!passed(&mut background, &service).await?);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_launch_that_never_ran_and_an_expired_stop_each_wake_the_completion_pass() -> TestResult {
    let fixture = Fixture::new()?;
    let service = reporting(&fixture.0).await?;
    let planner = launch(&service, "planner", None, 71).await?;
    let stopping = launch(&service, "stopping", None, 72).await?;
    let ghost = begin(&service, "ghost", Some(&planner.id), |_| {}).await?;
    let work = completed(&service, "work", &stopping.id).await?;
    transition(&service, &work, "closed").await?;
    let mut caller = session_cmds::service_caller(&service).map_err(failure)?;
    let mut stop = lanes::targeting(CommandId::Stop, "stopping");
    stop.arguments.insert("with_lanes".into(), json!(false));
    let key = super::start_tests::request_key()?;
    let accepted = dispatch(&service, &mut caller, &stop, Some(key)).await;
    let operation = accepted
        .map_err(failure)?
        .1
        .and_then(|receipt| receipt.job)
        .ok_or("missing stop job")?;
    let mut background = Background::default();
    assert!(passed(&mut background, &service).await?);
    assert!(!passed(&mut background, &service).await?);
    for owner in [&planner, &stopping] {
        assert!(queue(&service, owner).await?.messages.is_empty());
    }

    let never = Request::NotAttempted {
        unit: ghost.id.clone(),
        launch: ghost.launch_id.clone(),
        revision: ghost.revision,
        client: None,
    };
    units::request(&service.writer, never).await?;
    session_cmds::sweep(&service, now() + 40)
        .await
        .map_err(failure)?;
    assert!(passed(&mut background, &service).await?);
    assert_eq!(queue(&service, &planner).await?.messages.len(), 1);
    units::request(&service.writer, Request::ExpireAccepted).await?;
    assert!(!passed(&mut background, &service).await?);

    rusqlite::Connection::open(service.home.join("state/control.sqlite3"))?.execute(
        "UPDATE operations SET issued_at=issued_at-90000 WHERE phase='accepted'",
        [],
    )?;
    units::request(&service.writer, Request::ExpireAccepted).await?;
    assert!(passed(&mut background, &service).await?);
    assert_eq!(queue(&service, &stopping).await?.messages.len(), 1);
    let expired = execute_job(&service, &operation).await;
    assert!(expired.is_err_and(|failure| failure.code == "busy"));
    Ok(())
}

pub(super) fn copy_finished_lane(
    tx: &rusqlite::Transaction<'_>,
    template: &Unit,
    name: &str,
    parent: &str,
) -> TestResult<(String, String)> {
    let unit = format!("u-{}", units::new_launch_id()?);
    let launch = units::new_launch_id()?;
    tx.execute("INSERT INTO units SELECT ?1,?2,host,json_set(spec,'$.parent',?3,'$.launch.unit',?2),?4,NULL,NULL,'closed',NULL,1,started,started,operation_id
        FROM units WHERE id=?5", (&unit,name,parent,&launch,&template.id))?;
    tx.execute(
        "INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at)
         SELECT ?1,operation_id,?2,'released',started FROM units WHERE id=?2",
        (&launch, &unit),
    )?;
    tx.execute(
        "INSERT INTO runner_steps SELECT ?1,key,revision,?2,unfinished,payload,created_at
        FROM runner_steps WHERE unit=?3 AND key='_finish'",
        (&unit, &launch, &template.id),
    )?;
    tx.execute("INSERT INTO unit_history SELECT ?1,?2,?3,?4,host,role,runtime,cwd,session_id,started,closed,model,tags
        FROM unit_history WHERE unit_id=?5", (format!("h-{launch}"),&unit,&launch,name,&template.id))?;
    Ok((unit, launch))
}

#[tokio::test(start_paused = true)]
async fn completion_backlog_larger_than_one_hook_reaches_every_owner_after_restart() -> TestResult {
    let fixture = Fixture::new()?;
    let service = quiet(&fixture.0).await?;
    let owner = launch(&service, "planner", None, 71).await?;
    let template = launch(&service, "template", Some(&owner.id), 72).await?;
    let question = json!({"question":"Q".repeat(160),"recommend":"A".repeat(160)});
    let blocked = json!({"status":"blocked","summary":"\"".repeat(512),
        "blocked":[question,question]});
    finish(&service, &template, blocked).await?;
    let path = service.home.join("state/control.sqlite3");
    drop(service);
    {
        let mut db = rusqlite::Connection::open(path)?;
        let tx = db.transaction()?;
        for index in 0..64 {
            let id = format!("u-{}", units::new_launch_id()?);
            tx.execute("INSERT INTO units SELECT ?1,?2,host,spec,?3,NULL,NULL,'live',NULL,1,started,NULL,operation_id
                FROM units WHERE id=?4", (&id,format!("owner-{index}"),units::new_launch_id()?,&owner.id))?;
            for row in 0..12 {
                copy_finished_lane(&tx, &template, &format!("lane-{index}-{row}"), &id)?;
            }
        }
        tx.commit()?;
    }
    let service = reporting(&fixture.0).await?;
    let mut background = Background::default();
    assert!(passed(&mut background, &service).await?);
    let saved = snapshot(&service).await.map_err(failure)?;
    let owners = saved
        .units
        .iter()
        .filter(|unit| unit.name.starts_with("owner-"))
        .collect::<Vec<_>>();
    assert_eq!(owners.len(), 64);
    for owner in owners {
        let messages = queue(&service, owner).await?.messages;
        assert_eq!(messages.len(), 1, "{}", owner.name);
        assert_eq!(messages[0].text.lines().count(), 12);
    }
    assert!(!background.completions(&service).await.map_err(failure)?);
    tokio::time::advance(Duration::from_secs(600)).await;
    assert!(!background.completions(&service).await.map_err(failure)?);
    Ok(())
}

async fn rewrite(
    service: &Service,
    unit: &str,
    change: impl FnOnce(&mut units::session_ops::State),
) -> TestResult {
    let mut state = session_cmds::state(service, unit).await.map_err(failure)?;
    change(&mut state);
    rusqlite::Connection::open(service.home.join("state/control.sqlite3"))?.execute(
        "INSERT INTO unit_session_state VALUES(?1,?2)
         ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload",
        (unit, serde_json::to_string(&state)?),
    )?;
    Ok(())
}

async fn remote_owner(root: &Path) -> TestResult<(Pair, Unit, Process)> {
    let mut pair = pair(root).await?;
    Arc::get_mut(&mut pair.origin)
        .and_then(|service| service.units.as_mut())
        .ok_or("shared origin")?
        .framework = "default".into();
    let peer = Arc::get_mut(&mut pair.peer).ok_or("shared peer")?;
    let (owner, process) = ready(peer, root).await?;
    Ok((pair, owner, process))
}

async fn waiting_for_full_tick(pair: &Pair, owner: &Unit) -> TestResult<Background> {
    let mut origin = Background::default();
    let lane = completed(&pair.origin, "build", &format!("peer:{}", owner.id)).await?;
    transition(&pair.origin, &lane, "closed").await?;
    let config = pair.origin.home.join("config.json");
    let original = std::fs::read(&config)?;
    let mut disabled: Value = serde_json::from_slice(&original)?;
    disabled["framework_overrides"] =
        json!({"ticks":{"checks":[{"id":"lane-done","enabled":false}]}});
    std::fs::write(&config, serde_json::to_vec(&disabled)?)?;
    report(&mut origin, &pair.origin, 60).await?;
    std::fs::write(&config, original)?;
    Ok(origin)
}

#[tokio::test]
async fn a_full_tick_retries_an_unreachable_host_without_another_write() -> TestResult {
    for fail_status in [false, true] {
        let fixture = Fixture::new()?;
        let (pair, owner, _process) = remote_owner(&fixture.0).await?;
        let mut origin = waiting_for_full_tick(&pair, &owner).await?;
        if fail_status {
            let framework = session_cmds::load_framework(&pair.origin, None).map_err(failure)?;
            let db = rusqlite::Connection::open(pair.origin.home.join("state/control.sqlite3"))?;
            db.execute(
                "INSERT INTO framework_jobs(
                    id,framework,hook,hook_id,scope,phase,policy_revision,deadline,created_at,updated_at
                 ) VALUES('broken',?1,'status.collect','status','{}','failed',1,0,'invalid',0)",
                [framework.identity],
            )?;
        }
        let tick = session_cmds::health(&pair.origin, false, false).await;
        assert_eq!(tick.is_err(), fail_status);
        pair.connect().await?;
        super::super::bridge::health::retry_now(&pair.origin, "peer").await;
        report(&mut origin, &pair.origin, 60).await?;
        assert_eq!(queue(&pair.peer, &owner).await?.messages.len(), 1);
        pair.peer.jobs.abort().await;
    }
    Ok(())
}

#[tokio::test]
async fn a_full_tick_retries_when_the_remote_gap_ends_without_another_write() -> TestResult {
    let fixture = Fixture::new()?;
    let (pair, owner, _process) = remote_owner(&fixture.0).await?;
    let mut origin = waiting_for_full_tick(&pair, &owner).await?;
    pair.connect().await?;
    let config = pair.peer.home.join("config.json");
    let mut longer: Value = serde_json::from_slice(&std::fs::read(&config)?)?;
    longer["framework_overrides"] = json!({"ticks":{"completion_gap_seconds":180}});
    std::fs::write(config, serde_json::to_vec(&longer)?)?;
    rewrite(&pair.peer, &owner.id, |state| {
        state.framework_sent_at = now()
    })
    .await?;
    session_cmds::health(&pair.origin, false, false)
        .await
        .map_err(failure)?;
    rewrite(&pair.peer, &owner.id, |state| state.framework_sent_at = 0).await?;
    report(&mut origin, &pair.origin, 60).await?;
    assert!(queue(&pair.peer, &owner).await?.messages.is_empty());
    report(&mut origin, &pair.origin, 120).await?;
    assert_eq!(queue(&pair.peer, &owner).await?.messages.len(), 1);
    pair.peer.jobs.abort().await;
    Ok(())
}

#[tokio::test]
async fn a_remote_owner_that_resumes_or_reopens_is_served_without_a_restart() -> TestResult {
    let fixture = Fixture::new()?;
    let (pair, owner, _process) = remote_owner(&fixture.0).await?;
    pair.connect().await?;
    let parent = format!("peer:{}", owner.id);
    let finished = async |name: &str| -> TestResult {
        let lane = completed(&pair.origin, name, &parent).await?;
        transition(&pair.origin, &lane, "closed").await
    };
    let sent = async || -> TestResult<Vec<usize>> {
        let messages = queue(&pair.peer, &owner).await?.messages;
        Ok(messages
            .iter()
            .map(|sent| sent.text.lines().count())
            .collect())
    };
    let mut origin = Background::default();

    rewrite(&pair.peer, &owner.id, |state| state.disabled = true).await?;
    for index in 0..13 {
        finished(&format!("paused-{index}")).await?;
    }
    report(&mut origin, &pair.origin, 60).await?;
    rewrite(&pair.peer, &owner.id, |state| state.disabled = false).await?;
    let other = launch(&pair.origin, "unrelated", None, 73).await?;
    transition(&pair.origin, &other, "closed").await?;
    report(&mut origin, &pair.origin, 3600).await?;
    assert!(sent().await?.is_empty());
    session_cmds::health(&pair.origin, false, false)
        .await
        .map_err(failure)?;
    assert_eq!(sent().await?, [12]);
    rewrite(&pair.peer, &owner.id, |state| state.framework_sent_at = 0).await?;
    report(&mut origin, &pair.origin, 60).await?;
    assert_eq!(sent().await?, [12, 1]);

    transition(&pair.peer, &owner, "closed").await?;
    finished("closed").await?;
    report(&mut origin, &pair.origin, 60).await?;
    let store = rusqlite::Connection::open(pair.peer.home.join("state/control.sqlite3"))?;
    store.execute(
        "UPDATE units SET closed=NULL,phase='live' WHERE id=?1",
        [&owner.id],
    )?;
    launch(&pair.peer, "bystander", None, 73).await?;
    rewrite(&pair.peer, &owner.id, |state| state.framework_sent_at = 0).await?;
    report(&mut origin, &pair.origin, 3600).await?;
    assert_eq!(sent().await?, [12, 1]);
    finished("reopened").await?;
    report(&mut origin, &pair.origin, 60).await?;
    assert_eq!(sent().await?, [12, 1, 2]);
    pair.peer.jobs.abort().await;
    Ok(())
}

async fn settling_behind_a_held_owner(check: Value) -> TestResult {
    let fixture = Fixture::new()?;
    let (pair, owner, _process) = remote_owner(&fixture.0).await?;
    pair.connect().await?;
    let mut origin = Background::default();
    let parent = format!("peer:{}", owner.id);
    let config = pair.peer.home.join("config.json");
    let original = std::fs::read(&config)?;
    let mut overrides: Value = serde_json::from_slice(&original)?;
    overrides["framework_overrides"] = json!({"ticks":{"checks":[check]}});
    std::fs::write(&config, serde_json::to_vec(&overrides)?)?;
    let done = completed(&pair.origin, "done", &parent).await?;
    transition(&pair.origin, &done, "closed").await?;
    let lane = launch(&pair.origin, "unfinished", Some(&parent), 72).await?;
    transition(&pair.origin, &lane, "stopped").await?;
    report(&mut origin, &pair.origin, 60).await?;
    assert!(queue(&pair.peer, &owner).await?.messages.is_empty());
    std::fs::write(&config, original)?;
    report(&mut origin, &pair.origin, 60).await?;
    assert!(queue(&pair.peer, &owner).await?.messages.is_empty());
    session_cmds::sweep(&pair.origin, now() + 40)
        .await
        .map_err(failure)?;
    report(&mut origin, &pair.origin, 60).await?;
    let sent = queue(&pair.peer, &owner).await?.messages;
    assert_eq!(sent.len(), 1);
    assert!(sent[0].text.contains("[done]"));
    assert!(sent[0].text.contains("[unfinished]"));
    assert!(sent[0].text.contains("interrupted:"));
    pair.peer.jobs.abort().await;
    Ok(())
}

#[tokio::test]
async fn a_settling_lane_wakes_an_owner_after_the_check_is_reenabled() -> TestResult {
    settling_behind_a_held_owner(json!({"id":"lane-done","enabled":false})).await
}

#[tokio::test]
async fn a_settling_lane_wakes_an_owner_after_its_role_is_included() -> TestResult {
    settling_behind_a_held_owner(json!({"id":"lane-done","applies_to":"lane"})).await
}

#[tokio::test]
async fn completions_reach_a_recently_ticked_owner_within_the_completion_gap() -> TestResult {
    let fixture = Fixture::new()?;
    let (pair, owner, _process) = remote_owner(&fixture.0).await?;
    std::fs::write(fixture.0.join("screen"), "❯ unfinished draft\n")?;
    pair.connect().await?;
    let ticked = async |seconds: u64| {
        let sent = now().saturating_sub(seconds);
        rewrite(&pair.peer, &owner.id, |state| {
            state.framework_sent_at = sent
        })
        .await
    };
    let sent = async || -> TestResult<Vec<String>> {
        let messages = queue(&pair.peer, &owner).await?.messages;
        Ok(messages.into_iter().map(|message| message.text).collect())
    };
    let (mut origin, mut peer) = (Background::default(), Background::default());
    let config = pair.peer.home.join("config.json");
    let original = std::fs::read(&config)?;
    let mut longer: Value = serde_json::from_slice(&original)?;
    longer["framework_overrides"] = json!({"ticks":{"completion_gap_seconds":180}});
    std::fs::write(&config, serde_json::to_vec(&longer)?)?;
    completed(&pair.origin, "far", &format!("peer:{}", owner.id)).await?;
    ticked(0).await?;
    report(&mut origin, &pair.origin, 60).await?;
    assert!(sent().await?.is_empty());
    ticked(240).await?;
    completed(&pair.origin, "other", "peer:u-missing").await?;
    report(&mut origin, &pair.origin, 60).await?;
    assert!(sent().await?.is_empty());
    report(&mut origin, &pair.origin, 120).await?;
    std::fs::write(&config, original)?;
    let first = sent().await?;
    assert_eq!(first.len(), 1);
    assert!(first[0].contains("[far]"), "{}", first[0]);

    for index in 0..13 {
        completed(&pair.peer, &format!("near-{index}"), &owner.id).await?;
    }
    report(&mut peer, &pair.peer, 59).await?;
    ticked(60).await?;
    assert_eq!(sent().await?.len(), 1);
    report(&mut peer, &pair.peer, 1).await?;
    assert_eq!(sent().await?.len(), 2);
    report(&mut peer, &pair.peer, 60).await?;
    assert_eq!(sent().await?.len(), 2);
    ticked(60).await?;
    report(&mut peer, &pair.peer, 60).await?;
    assert_eq!(sent().await?.len(), 3);
    let parent = format!("peer:{}", owner.id);
    for index in 0..13 {
        completed(&pair.origin, &format!("remote-{index}"), &parent).await?;
    }
    for expected in [4, 5] {
        ticked(60).await?;
        report(&mut origin, &pair.origin, 60).await?;
        assert_eq!(sent().await?.len(), expected);
    }
    for (background, service) in [(&mut origin, &pair.origin), (&mut peer, &pair.peer)] {
        ticked(60).await?;
        report(background, service, 60).await?;
    }
    let messages = sent().await?;
    let lines: Vec<_> = messages.iter().map(|text| text.lines().count()).collect();
    assert_eq!(lines, [1, 12, 1, 12, 1], "{messages:?}");
    pair.peer.jobs.abort().await;
    Ok(())
}

#[test]
fn only_other_messages_and_owned_lanes_count_as_a_change_between_nudges() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let owner = launch(&service, "planner", None, 71).await?;
        let other = launch(&service, "other", None, 72).await?;
        let read = async || -> TestResult<Value> {
            let saved = snapshot(&service).await.map_err(failure)?;
            let owners = [(&owner, None)];
            let mut found =
                session_cmds::nudge_activity(&service, &saved.units, &owners, &json!({}))
                    .await
                    .map_err(failure)?;
            Ok(found[&owner.id].take())
        };
        let quiet = read().await?;
        assert_eq!(quiet["changed_at"], 0);
        launch(&service, "foreign", Some(&other.id), 73).await?;
        assert_eq!(read().await?, quiet);
        let lane = launch(&service, "lane", Some(&owner.id), 74).await?;
        let started = read().await?;
        assert_ne!(started["lanes"], quiet["lanes"]);
        assert_eq!(read().await?, started);
        finish(&service, &lane, json!({"status":"done","summary":"done"})).await?;
        transition(&service, &lane, "stopped").await?;
        let finished = read().await?;
        assert_ne!(finished["lanes"], started["lanes"]);
        transition(&service, &lane, "closed").await?;
        assert_eq!(read().await?, finished);

        let changed = |tick: Value, status: &str, asker: &str, submitted| -> TestResult<u64> {
            let queue = serde_json::from_value(json!({"unit":owner.id,"revision":1,"messages":[
                {"id":"m-1","text":"nudge","attachments":[],"status":"delivered","created":1,
                    "delivered_at":1000,"tick":"idle","operation":"one","draft":false},
                {"id":"m-2","text":"message","attachments":[],"status":status,"created":1,
                    "delivered_at":2000,"tick":tick,"operation":"two","draft":false}]}))?;
            let decision = serde_json::from_value(json!({"id":"d-1","host":"destination",
                "input":{"asker":{"kind":"unit","unit":asker},"question":"Which?",
                    "recommendation":"A","options":[],"context":""},
                "status":"answered","revision":1,"created_at":1,"updated_at":1,"delivery":"queue",
                "delivered":true,"delivered_at":3000}))?;
            Ok(session_cmds::changed_at(
                &owner,
                &queue,
                &[decision],
                submitted,
                900,
            ))
        };
        for tick in ["idle", "stall", "gate-due"] {
            assert_eq!(changed(json!(tick), "delivered", "other", None)?, 0);
        }
        for tick in [
            json!(null),
            json!("completion"),
            json!("pr-feedback ci pr/7"),
        ] {
            assert_eq!(changed(tick.clone(), "delivered", "other", None)?, 2000);
            assert_eq!(changed(tick, "pending", "other", None)?, 0);
        }
        assert_eq!(changed(json!("idle"), "delivered", &owner.id, None)?, 3000);
        assert_eq!(changed(json!("idle"), "delivered", "other", Some(2001))?, 0);
        let typed = changed(json!("idle"), "delivered", "other", Some(2500))?;
        assert_eq!(typed, 2500);
        Ok(())
    })
}

#[test]
fn named_lane_reap_closes_only_the_selected_finished_lane() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let mut service = service(&fixture.0).await?;
        let context = service.units.as_mut().ok_or("missing context")?;
        context.launcher.server = Client::new(
            "/usr/bin/true".into(),
            Socket::Path(fixture.0.join("empty.sock")),
            Default::default(),
        )?
        .managed(Hosting::Unregistered);
        let launcher = context.launcher.clone();
        let owner = launch(&service, "planner", None, 71).await?;
        let mut caller = identity::verify_local(
            PeerCredentials {
                uid: service.uid,
                gid: NativeProcessInspector.inspect(std::process::id())?.gid,
                pid: Some(std::process::id()),
            },
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &[]),
        )?;
        let selected = owner.id.as_str();
        for (name, pid) in [(selected, 72), ("worker-two", 73)] {
            let lane = launch(&service, name, Some(&owner.id), pid).await?;
            finish(&service, &lane, json!({"status":"done","summary":"done"})).await?;
            let released = Request::Released {
                launch: lane.launch_id,
            };
            units::request(&service.writer, released).await?;
            units::request(
                &service.writer,
                Request::Complete {
                    unit: lane.id,
                    operation: lane.operation_id,
                    command: "start".into(),
                    result: json!({}),
                },
            )
            .await?;
        }
        tokio::task::spawn_blocking(move || launcher.reconcile()).await??;
        let spec = airship_protocol::catalog::find("lane reap").ok_or("missing command")?;
        for (args, expected) in [
            (vec!["unknown", "--dry-run"], json!([])),
            (
                vec![selected, "--dry-run"],
                json!([format!("destination:{selected}")]),
            ),
            (vec![selected], json!([format!("destination:{selected}")])),
            (vec!["--dry-run"], json!(["destination:worker-two"])),
        ] {
            let matches = crate::cli::command_parser(spec).try_get_matches_from(args)?;
            let command = crate::cli::invocation(spec, &matches);
            let command = crate::cli::validate_invocation(&command).map_err(failure)?;
            let (result, _) = session_cmds::dispatch(
                &service,
                &mut caller,
                &command,
                Some(super::start_tests::request_key()?),
            )
            .await
            .map_err(failure)?;
            assert_eq!(result["reaped"], expected);
        }
        let saved = snapshot(&service).await.map_err(failure)?;
        assert!(
            saved
                .units
                .iter()
                .any(|u| u.id == owner.id && u.closed.is_none())
        );
        assert!(
            saved
                .units
                .iter()
                .any(|u| u.name == selected && u.closed.is_some())
        );
        Ok(())
    })
}

pub(super) async fn quiet(root: &Path) -> TestResult<Service> {
    quieted(service(root).await?, root)
}

pub(super) fn quieted(mut service: Service, root: &Path) -> TestResult<Service> {
    let context = service.units.as_mut().ok_or("missing context")?;
    context.launcher.server = Client::new(
        "/usr/bin/true".into(),
        Socket::Path(root.join("empty.sock")),
        Default::default(),
    )?
    .managed(Hosting::Unregistered);
    Ok(service)
}

pub(in crate::service) async fn transition(
    service: &Service,
    unit: &Unit,
    phase: &str,
) -> TestResult {
    let request = Request::Transition {
        unit: unit.id.clone(),
        operation: unit.operation_id.clone(),
        phase: phase.into(),
        diagnostic: None,
    };
    units::request(&service.writer, request).await?;
    Ok(())
}

#[test]
fn orchestrator_close_reports_its_lanes_then_stops_and_reaps_them() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = quiet(&fixture.0).await?;
        let owner = launch(&service, "planner", None, 71).await?;
        let dirty = super::settle_tests::dirty(&service, "dirty", &owner.id, 75).await?;
        transition(&service, &dirty, "stopped").await?;
        let mut lanes = vec![dirty];
        for (name, pid) in [("one", 72), ("two", 73), ("three", 74)] {
            lanes.push(launch(&service, name, Some(&owner.id), pid).await?);
        }
        for lane in lanes {
            let started = Request::Complete {
                unit: lane.id,
                operation: lane.operation_id,
                command: "start".into(),
                result: json!({}),
            };
            units::request(&service.writer, started).await?;
        }
        let mut caller = session_cmds::service_caller(&service).map_err(failure)?;
        let saved = snapshot(&service).await.map_err(failure)?;
        let lane = saved.units.iter().find(|unit| unit.name == "one");
        let mut spec = lane.ok_or("missing lane")?.spec.clone();
        assert!(lanes::admit_depth(&service, &caller, &spec).await.is_ok());
        spec.parent = lane.map(|lane| lane.id.clone());
        let nested = lanes::admit_depth(&service, &caller, &spec).await;
        assert!(nested.is_err_and(|refused| refused.code == "role_refused"));
        let mut close = lanes::targeting(CommandId::Close, "planner");
        let key = || super::start_tests::request_key().map(Some);
        let refused = dispatch(&service, &mut caller, &close, key()?).await;
        let refused = refused.err().ok_or("close was not refused")?;
        assert_eq!(refused.code, "confirmation_required");
        assert_eq!(refused.details["running_lanes"], 3);
        close.options.insert("dry_run".into(), json!(true));
        let plan = dispatch(&service, &mut caller, &close, key()?).await;
        assert_eq!(plan.map_err(failure)?.0["running_lanes"], 3);
        close.options.clear();
        close.arguments.insert("with_lanes".into(), json!(true));
        let accepted = dispatch(&service, &mut caller, &close, key()?).await;
        let receipt = accepted.map_err(failure)?.1.ok_or("missing receipt")?;
        let job = receipt.job.ok_or("missing job")?;
        let ready = Request::JobPhase {
            operation: job.clone(),
            from: "accepted".into(),
            phase: "ready".into(),
        };
        units::request(&service.writer, ready).await?;
        let result = run_job(&service, &job).await.map_err(failure)?;
        assert_eq!(result["stopped_lanes"].as_array().map(Vec::len), Some(3));
        assert_eq!(result["reaped_lanes"].as_array().map(Vec::len), Some(4));
        assert_eq!(result["kept_lanes"][0]["unit"], "destination:dirty");
        assert_eq!(result["kept_lanes"].as_array().map(Vec::len), Some(1));
        let saved = snapshot(&service).await.map_err(failure)?;
        assert!(saved.units.iter().all(|unit| unit.closed.is_some()));
        assert_eq!(run_job(&service, &job).await.map_err(failure)?, result);
        Ok(())
    })
}

#[test]
fn an_interrupted_lane_keeps_its_published_result_and_resumes_only_without_one() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = quiet(&fixture.0).await?;
        let owner = launch(&service, "planner", None, 71).await?;
        let lanes = [("reported", 72), ("unreported", 73), ("cancelled", 74)];
        let mut saved = Vec::new();
        for (name, pid) in lanes {
            let lane = launch(&service, name, Some(&owner.id), pid).await?;
            let dir = unit_dir(&service, name)?;
            std::fs::write(dir.join(INTERRUPTED), &lane.launch_id)?;
            let author = if name == "reported" {
                lane.launch_id.as_str()
            } else {
                "previous"
            };
            let result = json!({"launch_id":author,"status":"failed","summary":"turn failed"});
            std::fs::write(dir.join("result.json"), result.to_string())?;
            transition(&service, &lane, "stopped").await?;
            saved.push(lane);
        }
        super::super::runners::forget_interruption(&service, &saved[2]).map_err(failure)?;
        super::super::runners::forget_interruption(&service, &saved[2]).map_err(failure)?;
        assert!(super::super::runners::any_marked(&service).await);
        session_cmds::sweep(&service, now() + 40)
            .await
            .map_err(failure)?;
        let mut shown = json!({"role":"lane","name":"unreported","phase":"stopped",
            "activity":"stopped","launch_id":saved[1].launch_id});
        settle::decorate(&service, &mut shown, &Default::default()).map_err(failure)?;
        assert_eq!(shown["reason"], airship_engine::units::lane::RESUMING);
        assert_eq!(shown["lane"]["status"], "working");
        assert!(shown["lane"]["held"].is_null());
        let mut resumed = Vec::new();
        for _ in 0..2 {
            let health = session_cmds::health(&service, true, false).await;
            let health = health.map_err(failure)?;
            let steps = health["actions"].as_array().ok_or("missing actions")?;
            resumed.extend(
                steps
                    .iter()
                    .filter(|row| row["step"] == "resume")
                    .map(|row| json!([row["unit"], row["result"]])),
            );
        }
        assert_eq!(resumed, [json!(["destination:unreported", "restart"])]);
        let current = snapshot(&service).await.map_err(failure)?;
        for lane in &saved {
            let unit = current.units.iter().find(|unit| unit.id == lane.id);
            let unit = unit.ok_or("missing lane")?;
            assert_eq!(unit.launch_id != lane.launch_id, lane.name == "unreported");
            let completion = super::super::runners::completion(&service, unit).await;
            let completion = completion.map_err(failure)?;
            assert_eq!(completion.is_some(), lane.name == "reported");
        }
        Ok(())
    })
}

#[test]
fn an_admitted_interrupt_is_refused_after_the_conversation_changes() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        launch(&service, "planner", None, 71).await?;
        let bind = async |session: &str, evidence| -> TestResult {
            let saved = snapshot(&service).await.map_err(failure)?;
            let unit = saved.units.first().ok_or("missing unit")?;
            let root = saved.launches.first().and_then(|row| row.root.clone());
            let request = Request::BindSession {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                revision: unit.revision,
                expected: unit.session_id.clone(),
                session: session.into(),
                runtime: unit.spec.runtime.clone(),
                pane: unit.pane.clone().ok_or("missing pane")?,
                root: root.ok_or("missing root")?,
                evidence,
            };
            units::request(&service.writer, request).await?;
            Ok(())
        };
        let started = units::SessionEvidence::StartingTranscript {
            path: "/fixture/first.jsonl".into(),
            device: 1,
            inode: 2,
        };
        bind("first", started).await?;
        let saved = snapshot(&service).await.map_err(failure)?;
        let unit = saved.units.first().ok_or("missing unit")?;
        let caller = local(service.uid, &service.host, "fixture", "launch")?;
        let interrupt = outbox::Mutation {
            authorization: Authorization::for_caller(&caller, false, None)?,
            generation: service.generation.clone(),
            key: RequestKey::generate(now())?,
            action: outbox::Action::Control {
                unit: unit.id.clone(),
                conversation_revision: Some(unit.conversation_revision),
                kind: "interrupt".into(),
                choice: None,
                fingerprint: Some("turn".into()),
                launch: unit.launch_id.clone(),
                session: unit.session_id.clone(),
            },
            dry_run: false,
            answered_by: None,
        };
        let request = outbox::Request::Mutate(Box::new(interrupt));
        let outbox::Reply::Accepted { operation, .. } =
            outbox::request(&service.writer, request).await?
        else {
            return Err("interrupt was not admitted".into());
        };
        bind("second", units::SessionEvidence::ClearingHook).await?;
        bind("first", units::SessionEvidence::ClearingHook).await?;
        let refused = super::super::delivery::run_job(&service, &operation)
            .await
            .err()
            .ok_or("stale interrupt ran")?;
        assert_eq!(refused.message, live_conversation_changed().message);
        Ok(())
    })
}
