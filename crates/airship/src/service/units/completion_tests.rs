use super::start_tests::{Fixture, TestResult, failure, local, run, service};
use super::*;
use airship_engine::{
    delivery as outbox,
    units::{Unit, steps},
};
use airship_framework_default::native;

async fn launch(service: &Service, name: &str, parent: Option<&str>, pid: u32) -> TestResult<Unit> {
    launch_with(service, name, parent, pid, |_| {}).await
}

async fn launch_with(
    service: &Service,
    name: &str,
    parent: Option<&str>,
    pid: u32,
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
        heavy_slots: 20,
        dry_run: false,
    }));
    let Reply::Accepted { unit, .. } = units::request(&service.writer, begin).await? else {
        return Err("missing unit".into());
    };
    let receipt = Request::Receipt {
        launch: unit.launch_id.clone(),
        pane: format!("%{pid}"),
        root: serde_json::from_value(json!({
            "launch_id":unit.launch_id,"unit_id":unit.id,"pid":pid,"native_start":"ticks:1",
            "boot_id":"fixture-boot","uid":service.uid,"gid":service.uid,
            "oneshot":parent.is_some(),"read_only":false,"created_at":now()
        }))?,
    };
    units::request(&service.writer, receipt).await?;
    Ok(*unit)
}

struct MergedAt(u64);

impl native::Host for MergedAt {
    fn run(&mut self, argv: &[String], _: Option<&Path>) -> native::Result<native::Output> {
        assert_eq!(&argv[..5], ["gh", "pr", "list", "--state", "merged"]);
        Ok(native::Output {
            code: 0,
            stdout: json!([{"mergedAt":self.0}]).to_string(),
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
        let gate = |spec: &mut Value| {
            let head = "a".repeat(40);
            let path = first.home.join("worktrees").join("gate");
            spec["worktree"] = json!({"source":first.home,"path":path,"base":head,"branch":"",
                "compare":head,"detach":true,"disposable":true,"git":"/fixture/git",
                "common":first.home.join(".git"),"common_identity":[1,2]});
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
        for (lane, status) in [(&red, "failed"), (&green, "done"), (&prefix, "done")] {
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
        assert_eq!(input["main_gates"], json!({&owner.id:green.started}));
        let mut request = json!({"hook":"tick.check","id":"gate-due","now":green.started+60,
            "settings":{"gate.every_merges":1},"input":input});
        let tick =
            |request: &Value, merged| native::hook("default.ticks", request, &mut MergedAt(merged));
        let first = tick(&request, green.started - 1)?;
        assert_eq!(first["result"]["actions"][0]["unit"], "other");
        assert_eq!(first["result"]["actions"].as_array().map(Vec::len), Some(1));
        request["state"] = first["state"].clone();
        request["input"]["main_gates"] = json!({});
        let next = tick(&request, green.started + 1)?;
        assert_eq!(next["result"]["actions"][0]["unit"], "planner");
        assert_eq!(next["result"]["actions"].as_array().map(Vec::len), Some(1));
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
        let live = session_cmds::gate_input(
            &service,
            &[green],
            &[&worktree_owner],
            &framework,
            &json!({}),
        )
        .await
        .map_err(failure)?;
        assert_eq!(live["main_gates"], input["main_gates"]);
        let mut unrelated = owner.clone();
        unrelated.spec.cwd = fixture.0.join("different").display().to_string();
        for (lanes, planner) in [
            (&[stale, foreign][..], &owner),
            (saved.units.as_slice(), &unrelated),
        ] {
            assert_eq!(
                session_cmds::gate_input(&service, lanes, &[planner], &framework, &json!({}))
                    .await
                    .map_err(failure)?["main_gates"],
                json!({})
            );
        }
        Ok(())
    })
}

async fn finish(service: &Service, lane: &Unit, result: Value) -> TestResult {
    let mut caller = local(service.uid, &service.host, &lane.id, &lane.launch_id)?;
    let dir = service.home.join("units").join(&lane.name);
    std::fs::create_dir_all(&dir)?;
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
        let build = launch(&service, "build", Some(&owner.id), 73).await?;
        let failed = launch(&service, "review", Some(&owner.id), 74).await?;
        let foreign = launch(&service, "private", Some(&other.id), 75).await?;
        let stale_result = json!({"launch_id":"different","status":"done","summary":"old"});
        assert!(finish(&service, &build, stale_result).await.is_err());
        let success = json!({"launch_id":build.launch_id,"status":"done","summary":"PR #42",
            "data":{"private":"details".repeat(50000)}});
        finish(&service, &build, success).await?;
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
        let mut closed = build.clone();
        closed.closed = Some(now());
        let mut lanes = vec![stale; 128];
        lanes.extend([closed, build, failed, foreign]);
        let mut cursor = 0;
        let owners = [&owner, &other];
        let skipped = session_cmds::completion_input(&service, &lanes, &owners, &mut cursor)
            .await
            .map_err(failure)?;
        assert_eq!(skipped["units"], json!([]));

        assert_eq!(cursor, 128);
        let rows = session_cmds::completion_input(&service, &lanes, &owners, &mut cursor)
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
            "build done: PR #42\nreview failed: checks failed"
        );
        assert_eq!(
            actions[1]["text"],
            "private blocked: other scope; Which? — recommend A"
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
                    min_gap: 0,
                    completions: serde_json::from_value(action["completions"].clone())?,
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
            session_cmds::completion_input(&service, &lanes[128..], &[&owner], &mut 0)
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
        Ok(())
    })
}
