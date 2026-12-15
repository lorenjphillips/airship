use super::start_tests::{Fixture, TestResult, failure, local, run, service};
use super::*;
use airship_engine::{
    delivery as outbox,
    observations::{Fence, Projection},
    units::{Unit, steps},
};
use airship_framework_default::native;

fn operator(service: &Service) -> TestResult<VerifiedCaller> {
    Ok(identity::verify_local(
        PeerCredentials {
            uid: service.uid,
            gid: service.uid,
            pid: Some(42),
        },
        &super::super::status_tests::Inspector(service.uid),
        &scope(&service.host, service.uid, &[]),
    )?)
}

async fn launch(service: &Service, name: &str, parent: Option<&str>, pid: u32) -> TestResult<Unit> {
    let caller = operator(service)?;
    let spec = serde_json::from_value(json!({
        "role":if parent.is_some() {"lane"} else {"orchestrator"},
        "runtime":"stub","cwd":service.home,"permissions":"ask","framework":"default",
        "parent":parent,"tags":{},"capabilities":[],"oneshot":parent.is_some(),
        "runner":parent.map(|_|json!({"argv":["fixture"],"directory":service.home,"specification":{"kind":"lane","role":"build"}})),
        "launch":{"unit":name,"cwd":service.home,"unit_dir":service.home.join(name),
            "mode":"tui","permission":"ask","allow":[],"extra_dirs":[],"env":{}}
    }))?;
    let Reply::Accepted { unit, .. } = units::request(
        &service.writer,
        Request::Begin(Box::new(Begin {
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
        })),
    )
    .await?
    else {
        return Err("missing unit".into());
    };
    units::request(
        &service.writer,
        Request::Receipt {
            launch: unit.launch_id.clone(),
            pane: format!("%{pid}"),
            root: storage::LaunchRoot {
                launch_id: unit.launch_id.clone(),
                unit_id: unit.id.clone(),
                pid,
                native_start: "ticks:1".into(),
                boot_id: "fixture-boot".into(),
                uid: service.uid,
                gid: service.uid,
                capabilities: None,
                oneshot: parent.is_some(),
                read_only: false,
                created_at: now(),
            },
        },
    )
    .await?;
    Ok(snapshot(service)
        .await
        .map_err(failure)?
        .units
        .iter()
        .find(|saved| saved.id == unit.id)
        .ok_or("missing launch")?
        .clone())
}

async fn finish(service: &Service, lane: &Unit, result: Value) -> TestResult {
    let mut caller = local(service.uid, &service.host, &lane.id, &lane.launch_id)?;
    let dir = service.home.join("units").join(&lane.name);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("result.json");
    std::fs::write(&path, result.to_string())?;
    let command = Invocation {
        command: CommandId::InternalFinish,
        arguments: serde_json::Map::from_iter([("unit".into(), json!(lane.name))]),
        options: serde_json::Map::from_iter([("dry_run".into(), json!(false))]),
    };
    super::super::runners::dispatch(service, &mut caller, &command)
        .await
        .map_err(failure)?;
    std::fs::write(path, r#"{"status":"done","summary":"untrusted file"}"#)?;
    Ok(())
}

fn hook(service: &Service, id: &str, input: Value) -> TestResult<Value> {
    let framework = crate::framework_builtin::loader(&service.home, &json!({}), false)
        .load("default", &Value::Null)?;
    let checks = framework.document["ticks"]["checks"]
        .as_array()
        .ok_or("no checks")?;
    let index = checks
        .iter()
        .position(|check| check["id"] == id)
        .ok_or("no tick")?;
    assert_eq!(native::completion_check(&checks[index]), id == "lane-done");
    let entry = framework
        .entry_point(&format!("/ticks/checks/{index}/exec"))?
        .ok_or("no entry")?;
    let context =
        super::super::framework::context(&service.home, &service.host, None).map_err(failure)?;
    let request = json!({"api":1,"hook":"tick.check","id":id,"now":10000,"settings":framework.values,"state":{},
        "input":input});
    let reply = crate::framework_builtin::dispatch(
        &entry,
        "tick.check",
        &request,
        &context,
        Duration::from_secs(5),
    )
    .map_err(|e| e.failure)?;
    Ok(reply.response["result"]["actions"].clone())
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
        assert!(owner.id.starts_with("u-"));
        let stale_result = json!({"launch_id":"different","status":"done","summary":"old"});
        assert!(finish(&service, &build, stale_result).await.is_err());
        finish(
            &service,
            &build,
            json!({"launch_id":build.launch_id,"status":"done","summary":"PR #42","data":{"private":"details".repeat(50000)}}),
        )
        .await?;
        let caller = local(service.uid, &service.host, &failed.id, &failed.launch_id)?;
        let intent = json!({"key":"agent","revision":0,"unit_id":failed.id,"launch_id":failed.launch_id,
            "runtime":"stub","session_id":"","phase":"intent"});
        steps::request(
            &service.writer,
            steps::Request::Begin {
                authorization: Authorization::for_caller(&caller, false, None)?,
                step: Box::new(serde_json::from_value(intent)?),
                again: false,
            },
        )
        .await?;
        finish(
            &service,
            &failed,
            json!({"status":"failed","summary":"checks failed"}),
        )
        .await?;
        let blocked = json!({"status":"blocked","summary":"other scope","blocked":[{"question":"Which?","recommend":"A"}]});
        finish(&service, &foreign, blocked).await?;
        let mut stale = build.clone();
        stale.launch_id = units::new_launch_id()?;
        let mut closed = build.clone();
        closed.closed = Some(now());
        let mut unavailable = build.clone();
        unavailable.id = "u-missing".into();
        unavailable.name = "missing".into();
        unavailable.spec.runner.as_mut().ok_or("no runner")?.failure =
            Some(json!({"status":"failed","summary":"missing interpreter"}));
        let stale_rows =
            session_cmds::completion_input(&service, &[stale, closed, unavailable], &[&owner])
                .await
                .map_err(failure)?;
        let stale_rows = &stale_rows["all"]["hosts"][0]["units"];
        assert_eq!(stale_rows.as_array().map(Vec::len), Some(1));
        assert_eq!(stale_rows[0]["result"]["summary"], "missing interpreter");

        let lanes = [build, failed, foreign];
        let rows = session_cmds::completion_input(&service, &lanes, &[&owner, &other])
            .await
            .map_err(failure)?;
        assert!(serde_json::to_vec(&rows)?.len() < 2048);
        let projection = Projection {
            fence: Fence {
                unit: owner.id.clone(),
                launch: owner.launch_id.clone(),
                session: owner.session_id.clone(),
                unit_revision: owner.revision,
                revision: 1,
            },
            runtime: "stub".into(),
            data: json!({"observation":{"activity":"idle","since":2000,"last_message":"private transcript"}}),
        };
        let candidate = session_cmds::tick_candidate(&owner, &projection);
        assert_eq!(candidate["id"], "destination:planner");
        assert_eq!(candidate["unit_id"], owner.id);
        assert_eq!(candidate["last_message"], "");
        let idle = hook(
            &service,
            "idle",
            json!({"units":[candidate],"all":{"hosts":[]},"last_sent":{}}),
        )?;
        assert_eq!(idle[0]["unit"], owner.name);
        let actions = hook(&service, "lane-done", rows)?;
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

        let text = airship_engine::tick::framework::message(
            action["text"].as_str().ok_or("missing text")?,
            "09:30",
            "lane-done",
        )
        .ok_or("invalid tick")?;
        let caller = operator(&service)?;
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
        let retry = session_cmds::completion_input(&service, &lanes, &[&owner])
            .await
            .map_err(failure)?;
        assert_eq!(
            retry["all"]["hosts"][0]["units"].as_array().map(Vec::len),
            Some(2)
        );
        assert!(!json!(retry).to_string().contains("other scope"));
        outbox::request(writer, send(&owner, 0)?).await?;
        let mut throttled = send(&owner, 0)?;
        if let outbox::Request::FrameworkSend(_, message) = &mut throttled {
            message.min_gap = 1200;
            message.completions.clear();
        }
        assert!(outbox::request(writer, throttled).await.is_err());
        assert!(outbox::request(writer, send(&owner, 0)?).await.is_err());
        assert!(
            session_cmds::completion_input(&service, &lanes, &[&owner])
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
