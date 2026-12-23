use super::completion_tests::{finish, launch, launch_receipt, transition};
use super::lanes_tests::pair;
use super::start_tests::{Fixture, TestResult, failure, run};
use super::*;
use airship_engine::{delivery as outbox, observations};
use std::{
    os::unix::fs::PermissionsExt,
    process::{Child, Command, Stdio},
};

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn ready(service: &mut Service, root: &Path) -> TestResult<(units::Unit, Process)> {
    let child = Process(
        Command::new("/bin/sleep")
            .arg("120")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let owner = launch_receipt(
        service,
        "planner",
        None,
        child.0.id(),
        |_| {},
        |unit| {
            let process = NativeProcessInspector.inspect(child.0.id())?;
            let managed = ManagedRoot {
                process: process.identity,
                unit_id: unit.id.clone(),
                launch_id: unit.launch_id.clone(),
                restrictions: Default::default(),
                known_descendants: vec![],
            };
            Ok(storage::LaunchRoot::from_managed(
                &managed,
                process.gid,
                now(),
            ))
        },
    )
    .await?;
    let owner = snapshot(service)
        .await
        .map_err(failure)?
        .units
        .iter()
        .find(|unit| unit.id == owner.id)
        .cloned()
        .ok_or("owner missing")?;
    let tmux = root.join("terminal");
    std::fs::write(
        &tmux,
        format!(
            "#!/bin/sh\ncat <<'SCREEN'\n{}|{}|fixture|0||planner|fixture|planner|{}|1|80|24\nairship-screen\nReady\n❯ \nSCREEN\n",
            owner.pane.as_deref().ok_or("missing pane")?,
            child.0.id(),
            owner.launch_id
        ),
    )?;
    std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o700))?;
    let context = service.units.as_mut().ok_or("missing context")?;
    context.launcher.server = Client::new(
        tmux,
        Socket::Path(root.join("private.sock")),
        Default::default(),
    )?
    .managed(Hosting::Unregistered);
    context
        .read_adapters
        .insert("stub".into(), context.runtimes["stub"].read_adapter());
    context.framework = "default".into();
    observations::request(
        &service.writer,
        observations::Request::Commit {
            projection: Box::new(observations::Projection {
                fence: observations::Fence {
                    unit: owner.id.clone(),
                    launch: owner.launch_id.clone(),
                    session: None,
                    unit_revision: owner.revision,
                    revision: 0,
                },
                runtime: "stub".into(),
                data: json!({"first_input_ready":true,"observation":{"activity":"idle","reason":"Ready","last_message":"","draft":"",
                "turn_active":false,"session_id":null,"blocked":null}}),
            }),
            events: vec![],
            retain: None,
            reset: false,
        },
    )
    .await?;
    assert_eq!(
        delivery::gate(service, &owner).await.map_err(failure)?.0,
        ""
    );
    Ok((owner, child))
}

async fn queue(service: &Service, owner: &units::Unit) -> TestResult<outbox::Queue> {
    let outbox::Reply::Queue(queue) =
        outbox::request(&service.writer, outbox::Request::Queue(owner.id.clone())).await?
    else {
        return Err("missing queue".into());
    };
    Ok(queue)
}

#[test]
fn remote_lane_completion_retries_after_outage_and_deduplicates_a_lost_ack() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let mut pair = pair(&fixture.0).await?;
        Arc::get_mut(&mut pair.origin)
            .ok_or("shared origin")?
            .units
            .as_mut()
            .ok_or("missing context")?
            .framework = "default".into();
        let peer = Arc::get_mut(&mut pair.peer).ok_or("shared peer")?;
        let (owner, _process) = ready(peer, &fixture.0).await?;
        let parent = format!("peer:{}", owner.id);
        let lane = launch(&pair.origin, "build", Some(&parent), 71).await?;
        finish(
            &pair.origin,
            &lane,
            json!({"status":"done","summary":"Synthetic completion"}),
        )
        .await?;
        transition(&pair.origin, &lane, "closed").await?;
        let mut source = snapshot(&pair.origin).await.map_err(failure)?;
        let mut actions = vec![];
        let failed = session_cmds::health(&pair.origin, false, false)
            .await
            .map_err(failure)?;
        assert!(
            failed["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|action| action["host"] == "peer" && action["result"] == "deferred")
        );
        assert!(queue(&pair.peer, &owner).await?.messages.is_empty());
        assert_ne!(
            session_cmds::state(&pair.origin, &lane.id)
                .await
                .map_err(failure)?
                .reported_launch,
            Some(lane.launch_id.clone())
        );
        pair = pair.restart().await?;
        pair.connect().await?;
        super::super::bridge::health::retry_now(&pair.origin, "peer").await;
        let waiting = session_cmds::health(&pair.origin, false, false)
            .await
            .map_err(failure)?;
        assert!(
            !waiting["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|action| action["check"] == "lane-done")
        );
        assert!(queue(&pair.peer, &owner).await?.messages.is_empty());
        session_cmds::completions::forward(&pair.origin, &source.units, &mut 0, &mut actions)
            .await
            .map_err(failure)?;
        let messages = queue(&pair.peer, &owner).await?.messages;
        assert_eq!(messages.len(), 1, "{actions:?}");
        assert!(
            messages[0]
                .text
                .contains("build done: Synthetic completion")
        );
        assert_eq!(
            session_cmds::state(&pair.origin, &lane.id)
                .await
                .map_err(failure)?
                .reported_launch,
            Some(lane.launch_id.clone())
        );
        pair = pair.restart().await?;
        pair.connect().await?;
        let offered = json!([{"unit_id":lane.id,"launch_id":lane.launch_id,"name":"build",
            "parent":parent,"result":{"status":"done","summary":"Synthetic completion"}}]);
        let mut caller = session_cmds::service_caller(&pair.origin).map_err(failure)?;
        let request = lanes::targeting(CommandId::InternalLaneDone, &owner.id);
        let ack = super::super::config::remote(
            &pair.origin,
            &mut caller,
            request,
            "peer",
            Some(offered.to_string()),
        )
        .await
        .map_err(failure)?;
        assert_eq!(ack["completions"], json!([[lane.id, lane.launch_id]]));
        assert_eq!(queue(&pair.peer, &owner).await?.messages.len(), 1);
        source = snapshot(&pair.origin).await.map_err(failure)?;
        session_cmds::completions::forward(&pair.origin, &source.units, &mut 0, &mut actions)
            .await
            .map_err(failure)?;
        assert_eq!(queue(&pair.peer, &owner).await?.messages.len(), 1);
        pair.peer.jobs.abort().await;
        Ok(())
    })
}

#[test]
fn remote_lane_completion_uses_the_tick_and_spares_a_closed_owner() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let mut pair = pair(&fixture.0).await?;
        Arc::get_mut(&mut pair.origin)
            .ok_or("shared origin")?
            .units
            .as_mut()
            .ok_or("missing context")?
            .framework = "default".into();
        let (owner, _process) = ready(
            Arc::get_mut(&mut pair.peer).ok_or("shared peer")?,
            &fixture.0,
        )
        .await?;
        pair.connect().await?;
        let parent = format!("peer:{}", owner.id);
        let lane = launch(&pair.origin, "build", Some(&parent), 71).await?;
        finish(
            &pair.origin,
            &lane,
            json!({"status":"done","summary":"Synthetic completion"}),
        )
        .await?;
        transition(&pair.origin, &lane, "closed").await?;
        let moved = launch(&pair.origin, "moved", Some(&parent), 73).await?;
        finish(
            &pair.origin,
            &moved,
            json!({"status":"done","summary":"Moved result"}),
        )
        .await?;
        units::request(
            &pair.origin.writer,
            Request::Transition {
                unit: moved.id,
                operation: moved.operation_id,
                phase: "closed".into(),
                diagnostic: Some("moved to peer".into()),
            },
        )
        .await?;
        session_cmds::health(&pair.origin, false, false)
            .await
            .map_err(failure)?;
        assert_eq!(queue(&pair.peer, &owner).await?.messages.len(), 1);
        assert!(
            !queue(&pair.peer, &owner).await?.messages[0]
                .text
                .contains("Moved result")
        );
        let late = launch(&pair.origin, "late", Some(&parent), 72).await?;
        finish(
            &pair.origin,
            &late,
            json!({"status":"blocked","summary":"Needs input",
            "blocked":[{"question":"Which fixture?","recommend":"A"}]}),
        )
        .await?;
        transition(&pair.peer, &owner, "closed").await?;
        let source = snapshot(&pair.origin).await.map_err(failure)?;
        session_cmds::completions::forward(&pair.origin, &source.units, &mut 0, &mut vec![])
            .await
            .map_err(failure)?;
        assert_ne!(
            session_cmds::state(&pair.origin, &late.id)
                .await
                .map_err(failure)?
                .reported_launch,
            Some(late.launch_id)
        );
        assert_eq!(queue(&pair.peer, &owner).await?.messages.len(), 1);
        pair.peer.stop.send_replace(true);
        pair.peer.jobs.abort().await;
        Ok(())
    })
}
