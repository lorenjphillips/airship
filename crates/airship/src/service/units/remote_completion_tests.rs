use super::completion_tests::{finish, launch, launch_receipt, launch_with, transition};
use super::lanes_tests::pair;
use super::start_tests::{Fixture, TestResult, failure, run};
use super::*;
use airship_engine::{delivery as outbox, observations, units::session_ops};
use std::{
    os::unix::fs::PermissionsExt,
    process::{Child, Command, Stdio},
};

pub(super) struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) async fn ready(
    service: &mut Service,
    root: &Path,
) -> TestResult<(units::Unit, Process)> {
    let child = Process(
        Command::new("/bin/sleep")
            .arg("120")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    launch_receipt(
        service,
        "planner",
        None,
        child.0.id(),
        |spec| spec["launch"]["env"]["HOME"] = json!(root),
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
    let saved = snapshot(service).await.map_err(failure)?;
    let owner = saved.units.first().ok_or("owner missing")?.clone();
    let tmux = root.join("terminal");
    std::fs::write(root.join("screen"), "Ready\n❯ \n")?;
    std::fs::write(
        &tmux,
        format!(
            r#"#!/bin/sh
cd "${{0%/*}}" || exit 1
case " $* " in
*" list-panes "*)
    echo '{}|{}|fixture|0||planner|fixture|planner|{launch}|1|80|24'
    case " $* " in
    *" capture-pane "*) echo airship-screen; cat screen ;;
    *" show-environment "*) echo AIRSHIP_LAUNCH={launch} ;;
    esac ;;
*" capture-pane "*) cat screen ;;
*" load-buffer "*) cat > buffer ;;
*" paste-buffer "*) printf '❯ %s\n' "$(cat buffer)" > screen ;;
*" send-keys "*" Enter "*) cat buffer >> received; printf '❯ \n' > screen; exit 1 ;;
*) exit 1 ;;
esac
"#,
            owner.pane.as_deref().ok_or("missing pane")?,
            child.0.id(),
            launch = owner.launch_id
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
            projection: Box::new(serde_json::from_value(json!({
                "fence":{"unit":owner.id,"launch":owner.launch_id,"session":null,
                    "unit_revision":owner.revision,"revision":0},
                "runtime":"stub","data":{"first_input_ready":true,"observation":{
                    "activity":"idle","reason":"Ready","last_message":"","draft":"",
                    "turn_active":false,"session_id":null,"blocked":null}}
            }))?),
            events: vec![],
            retain: None,
            reset: false,
        },
    )
    .await?;
    Ok((owner, child))
}

pub(super) async fn queue(service: &Service, owner: &units::Unit) -> TestResult<outbox::Queue> {
    Ok(delivery::queue(service, &owner.id).await.map_err(failure)?)
}

pub(super) async fn completed(
    service: &Service,
    name: &str,
    parent: &str,
) -> TestResult<units::Unit> {
    let lane = launch(service, name, Some(parent), 71).await?;
    finish(service, &lane, json!({"status":"done","summary":name})).await?;
    Ok(lane)
}

#[test]
fn remote_lane_completion_retries_after_outage_and_deduplicates_a_lost_ack() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let mut pair = pair(&fixture.0).await?;
        Arc::get_mut(&mut pair.origin)
            .and_then(|service| service.units.as_mut())
            .ok_or("shared origin")?
            .framework = "default".into();
        let peer = Arc::get_mut(&mut pair.peer).ok_or("shared peer")?;
        let (owner, _process) = ready(peer, &fixture.0).await?;
        let screen = fixture.0.join("screen");
        std::fs::write(&screen, "unknown input")?;
        let plan = session_cmds::health(peer, false, true)
            .await
            .map_err(failure)?;
        let planned: Vec<_> = plan["actions"]
            .as_array()
            .ok_or("missing tick actions")?
            .iter()
            .filter(|action| action["units"] == json!([owner.name]))
            .map(|action| &action["check"])
            .collect();
        assert_eq!(planned, ["lane-done"]);
        std::fs::write(&screen, "❯ unfinished draft\n")?;
        let parent = format!("peer:{}", owner.id);
        let lane = launch_with(&pair.origin, "lane-review", Some(&parent), 71, |spec| {
            spec["runner"]["specification"] = json!({"kind":"lane","role":"review","ref":"12"});
        })
        .await?;
        finish(
            &pair.origin,
            &lane,
            json!({"status":"done","summary":"1 MAJOR","data":{"verdict":"changes-needed"}}),
        )
        .await?;
        transition(&pair.origin, &lane, "closed").await?;
        session_cmds::health(&pair.origin, false, false)
            .await
            .map_err(failure)?;
        assert!(queue(&pair.peer, &owner).await?.messages.is_empty());
        pair = pair.restart().await?;
        pair.connect().await?;
        super::super::bridge::health::retry_now(&pair.origin, "peer").await;
        session_cmds::health(&pair.origin, false, false)
            .await
            .map_err(failure)?;
        let messages = queue(&pair.peer, &owner).await?.messages;
        assert_eq!(messages.len(), 1);
        assert!(
            messages[0]
                .text
                .contains("review 12 done: 1 MAJOR, changes-needed [lane-review]")
        );
        pair = pair.restart().await?;
        pair.connect().await?;
        let offered = json!([{"unit_id":lane.id,"launch_id":lane.launch_id,"name":"build",
            "parent":parent,"result":{"status":"done","summary":"build"}}]);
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
        delivery::poll(&pair.peer).await.map_err(failure)?;
        let pending = queue(&pair.peer, &owner).await?.messages;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].status, "pending");
        assert_eq!(pending[0].operation, messages[0].operation);
        assert!(!fixture.0.join("buffer").exists());
        assert_eq!(std::fs::read_to_string(&screen)?, "❯ unfinished draft\n");
        std::fs::write(&screen, "Ready\n❯ \n")?;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::time::resume();
        delivery::poll(&pair.peer).await.map_err(failure)?;
        let received = fixture.0.join("received");
        assert_eq!(std::fs::read_to_string(&received)?, messages[0].text);
        pair = pair.restart().await?;
        delivery::poll(&pair.peer).await.map_err(failure)?;
        let recovered = queue(&pair.peer, &owner).await?.messages;
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].operation, messages[0].operation);
        assert_eq!(recovered[0].status, "delivery_unknown");
        assert_eq!(std::fs::read_to_string(received)?, messages[0].text);
        pair.peer.jobs.abort().await;
        Ok(())
    })
}

#[tokio::test]
async fn remote_lane_completion_uses_the_tick_and_spares_a_closed_owner() -> TestResult {
    let fixture = Fixture::new()?;
    let mut pair = pair(&fixture.0).await?;
    Arc::get_mut(&mut pair.origin)
        .and_then(|service| service.units.as_mut())
        .ok_or("shared origin")?
        .framework = "default".into();
    let (owner, _process) = ready(
        Arc::get_mut(&mut pair.peer).ok_or("shared peer")?,
        &fixture.0,
    )
    .await?;
    pair.connect().await?;
    let parent = format!("peer:{}", owner.id);
    let lane = completed(&pair.origin, "build", &parent).await?;
    transition(&pair.origin, &lane, "closed").await?;
    let moved = completed(&pair.origin, "moved", &parent).await?;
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
    let messages = queue(&pair.peer, &owner).await?.messages;
    assert_eq!(messages.len(), 1);
    assert!(!messages[0].text.contains("moved done"));
    let late = launch(&pair.origin, "late", Some(&parent), 72).await?;
    finish(
        &pair.origin,
        &late,
        json!({"status":"blocked","summary":"Needs input",
            "blocked":[{"question":"Which fixture?","recommend":"A"}]}),
    )
    .await?;
    for index in 0..12 {
        completed(&pair.origin, &format!("extra-{index}"), &parent).await?;
    }
    transition(&pair.origin, &late, "stopped").await?;
    transition(&pair.peer, &owner, "closed").await?;
    let source = session_cmds::completions::candidates(&pair.origin)
        .await
        .map_err(failure)?;
    let mut forwarding = Default::default();
    let mut actions = Vec::new();
    let started = tokio::time::Instant::now();
    let retry =
        session_cmds::completions::forward(&pair.origin, &source, &mut forwarding, &mut actions)
            .await
            .map_err(failure)?;
    assert_eq!(actions[0]["error"]["code"], "unit_not_found");
    let due = retry.ok_or("missing settling retry")?;
    assert!(due >= started + Duration::from_secs(60));
    assert!(due <= tokio::time::Instant::now() + Duration::from_secs(60));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::time::resume();
    session_cmds::sweep(&pair.origin, now() + 60)
        .await
        .map_err(failure)?;
    actions.clear();
    let retry =
        session_cmds::completions::forward(&pair.origin, &source, &mut forwarding, &mut actions)
            .await
            .map_err(failure)?;
    assert_eq!(retry, None);
    assert!(actions.is_empty(), "{actions:?}");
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
}

#[test]
fn remote_completion_reaches_closed_lanes_beyond_the_history_limit() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let pair = pair(&fixture.0).await?;
        let owner = launch(&pair.peer, "planner", None, 72).await?;
        let parent = format!("peer:{}", owner.id);
        let template = completed(&pair.origin, "build-0", &parent).await?;
        transition(&pair.origin, &template, "closed").await?;
        let mut lanes =
            std::collections::BTreeSet::from([(template.id.clone(), template.launch_id.clone())]);
        let path = pair.origin.home.join("state/control.sqlite3");
        drop(pair);
        {
            let mut db = rusqlite::Connection::open(path)?;
            let tx = db.transaction()?;
            for index in 1..129 {
                lanes.insert(super::completion_tests::copy_finished_lane(
                    &tx,
                    &template,
                    &format!("build-{index}"),
                    &parent,
                )?);
            }
            tx.commit()?;
        }
        assert_eq!(lanes.len(), 129);
        let origin = super::start_tests::service_on(&fixture.0.join("origin"), "origin").await?;
        let source = session_cmds::completions::candidates(&origin)
            .await
            .map_err(failure)?;
        let mut reported = std::collections::BTreeSet::new();
        while reported.len() < lanes.len() {
            let input = session_cmds::completion_input(&origin, &source.units, &[&owner])
                .await
                .map_err(failure)?;
            let rows = input["all"]["hosts"][0]["units"]
                .as_array()
                .ok_or("missing completions")?;
            assert!(rows.iter().all(|row| row["parent"] == owner.id));
            let receipts: Vec<(String, String)> = rows
                .iter()
                .map(|row| serde_json::from_value(json!([row["unit_id"], row["launch_id"]])))
                .collect::<Result<_, _>>()?;
            assert!(!receipts.is_empty());
            session_ops::request(
                &origin.writer,
                session_ops::Request::Reported(receipts.clone()),
            )
            .await?;
            for receipt in receipts {
                assert!(reported.insert(receipt), "duplicate completion");
            }
        }
        assert_eq!(reported, lanes);
        Ok(())
    })
}

fn age(service: &Service, lane: &units::Unit, seconds: u64) -> TestResult {
    let at = i64::try_from(now().saturating_sub(seconds))?;
    let db = rusqlite::Connection::open(service.home.join("state/control.sqlite3"))?;
    db.execute(
        "UPDATE units SET closed=?1 WHERE id=?2 AND closed IS NOT NULL",
        (at, &lane.id),
    )?;
    let steps = db.execute(
        "UPDATE runner_steps SET created_at=?1 WHERE unit=?2 AND key='_finish'",
        (at, &lane.id),
    )?;
    assert_eq!(steps, 1);
    Ok(())
}

#[test]
fn remote_lanes_are_reported_once_and_never_from_before_forwarding() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let mut pair = pair(&fixture.0).await?;
        let (owner, _process) = ready(
            Arc::get_mut(&mut pair.peer).ok_or("shared peer")?,
            &fixture.0,
        )
        .await?;
        let parent = format!("peer:{}", owner.id);
        for index in 0..13 {
            let lane = completed(&pair.origin, &format!("old-{index}"), &parent).await?;
            transition(&pair.origin, &lane, "closed").await?;
            age(&pair.origin, &lane, 4 * 3600)?;
        }
        let held = completed(&pair.origin, "held", &parent).await?;
        age(&pair.origin, &held, 4 * 3600)?;
        let store = |service: &Service| {
            rusqlite::Connection::open(service.home.join("state/control.sqlite3"))
        };
        store(&pair.origin)?.execute_batch("DROP TABLE completion_forwarding")?;
        pair = pair.restart().await?;

        transition(&pair.origin, &held, "closed").await?;
        let slow = completed(&pair.origin, "slow", &parent).await?;
        transition(&pair.origin, &slow, "closed").await?;
        age(&pair.origin, &slow, 2 * 3600)?;
        store(&pair.origin)?.execute(
            "UPDATE completion_forwarding SET since=since-?1",
            [2 * 3600],
        )?;
        store(&pair.origin)?.execute(
            "UPDATE units SET closed=(SELECT since FROM completion_forwarding) WHERE name='old-0'",
            [],
        )?;
        let open = completed(&pair.origin, "open", &parent).await?;
        pair = pair.restart().await?;
        pair.connect().await?;
        let forward =
            async |pair: &super::lanes_tests::Pair, expected: usize| -> TestResult<Vec<String>> {
                let reads = super::completion_cost::Reads::observe(&pair.origin, true)?;
                let source = session_cmds::completions::candidates(&pair.origin)
                    .await
                    .map_err(failure)?;
                assert_eq!(source.units.len(), expected);
                let mut actions = Vec::new();
                session_cmds::completions::forward(
                    &pair.origin,
                    &source,
                    &mut Default::default(),
                    &mut actions,
                )
                .await
                .map_err(failure)?;
                reads.check_batch(expected);
                assert_eq!(actions, Vec::<Value>::new());
                let messages = queue(&pair.peer, &owner).await?.messages;
                Ok(messages.into_iter().map(|message| message.text).collect())
            };
        let sent = forward(&pair, 3).await?;
        assert_eq!(sent.len(), 1);
        for name in ["[held]", "[slow]", "[open]"] {
            assert!(sent[0].contains(name), "{name}: {}", sent[0]);
        }
        assert!(!sent[0].contains("[old-"), "{}", sent[0]);

        transition(&pair.origin, &open, "closed").await?;
        let cycle = session_ops::Cycle {
            id: "refresh".into(),
            launch: owner.launch_id.clone(),
            phase: "handoff".into(),
            ..Default::default()
        };
        for (expected, cycle) in [(None, Some(cycle)), (Some("refresh:handoff".into()), None)] {
            session_ops::request(
                &pair.peer.writer,
                session_ops::Request::Refresh(Box::new(session_ops::Transition {
                    unit: owner.id.clone(),
                    launch: owner.launch_id.clone(),
                    expected,
                    cycle,
                    ..Default::default()
                })),
            )
            .await?;
        }
        store(&pair.peer)?.execute_batch(
            "UPDATE unit_session_state SET payload=json_set(payload,'$.framework_sent_at',0);
             UPDATE delivery_queues SET payload=json_set(payload,'$.messages[0].status','delivered');",
        )?;
        pair = pair.restart().await?;
        pair.connect().await?;
        let next = completed(&pair.origin, "next", &parent).await?;
        let sent = forward(&pair, 1).await?;
        assert_eq!(sent.len(), 2);
        assert!(sent[1].contains("[next]"));
        assert_eq!(sent[1].lines().count(), 1, "{}", sent[1]);
        assert_eq!(
            session_cmds::state(&pair.origin, &next.id)
                .await
                .map_err(failure)?
                .reported_launch,
            Some(next.launch_id)
        );
        pair.peer.jobs.abort().await;
        Ok(())
    })
}

#[test]
fn remote_completion_reaches_a_healthy_host_after_eight_stalled_peers() -> TestResult {
    use airship_engine::transport::{Enrollment, ServiceIdentity, inventory};
    run(async {
        let fixture = Fixture::new()?;
        let mut pair = pair(&fixture.0).await?;
        let (owner, _process) = ready(
            Arc::get_mut(&mut pair.peer).ok_or("shared peer")?,
            &fixture.0,
        )
        .await?;
        let ssh = fixture.0.join("bin/ssh");
        let connected = std::fs::read_to_string(&ssh)?;
        std::fs::write(
            &ssh,
            connected.replace(
                "exec /usr/bin/nc",
                "case \"$*\" in *away-*) exec /bin/sleep 30 ;; esac\nexec /usr/bin/nc",
            ),
        )?;
        let mut config: Value =
            serde_json::from_slice(&std::fs::read(pair.origin.home.join("config.json"))?)?;
        for index in 0..8 {
            let host = format!("away-{index}");
            let identity = ServiceIdentity::generate(
                &Paths::resolve(&fixture.0.join(&host), pair.origin.uid)?,
                &host,
                "fixture",
            )?;
            inventory::request(
                &pair.origin.writer,
                inventory::Request::Enroll(Enrollment {
                    endpoint: identity.endpoint().clone(),
                    certificate: identity.certificate(),
                }),
            )
            .await?;
            config["hosts"][&host] = json!({"ssh":host});
            completed(
                &pair.origin,
                &format!("blocked-{index}"),
                &format!("{host}:u-owner"),
            )
            .await?;
        }
        std::fs::write(
            pair.origin.home.join("config.json"),
            serde_json::to_vec(&config)?,
        )?;
        let lane = completed(&pair.origin, "healthy", &format!("peer:{}", owner.id)).await?;
        pair.connect().await?;
        let source = session_cmds::completions::candidates(&pair.origin)
            .await
            .map_err(failure)?;
        let mut forwarding = Default::default();
        let mut actions = Vec::new();
        session_cmds::completions::forward(&pair.origin, &source, &mut forwarding, &mut actions)
            .await
            .map_err(failure)?;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(9)).await;
        tokio::time::resume();
        for index in 0..8 {
            super::super::bridge::health::retry_now(&pair.origin, &format!("away-{index}")).await;
        }
        session_cmds::completions::forward(&pair.origin, &source, &mut forwarding, &mut actions)
            .await
            .map_err(failure)?;
        assert_eq!(
            queue(&pair.peer, &owner).await?.messages.len(),
            1,
            "{actions:?}"
        );
        assert_eq!(
            session_cmds::state(&pair.origin, &lane.id)
                .await
                .map_err(failure)?
                .reported_launch,
            Some(lane.launch_id)
        );
        pair.peer.jobs.abort().await;
        Ok(())
    })
}
