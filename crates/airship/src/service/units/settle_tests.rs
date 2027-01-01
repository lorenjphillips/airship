use super::completion_tests::{finish, launch, launch_with, quiet, transition, unit_dir};
use super::start_tests::{Fixture, TestResult, failure, local, run};
use super::*;
use airship_engine::units::{Unit, lane};

pub(super) async fn dirty(
    service: &Service,
    name: &str,
    parent: &str,
    pid: u32,
) -> TestResult<Unit> {
    launch_with(service, name, Some(parent), pid, |spec| {
        spec["worktree"] = json!({"source":"/fixture/source","path":service.home,"branch":"topic",
            "base":"main","disposable":true,"git":"/usr/bin/false","common":service.home,"common_identity":[1,2]});
    })
    .await
}

async fn read(service: &Service, command: CommandId, args: Value) -> TestResult<Value> {
    let mut caller = local(service.uid, &service.host, "fixture", "launch")?;
    let mut read = lanes::targeting(command, "");
    read.arguments = serde_json::from_value(args)?;
    let (data, _) = dispatch(service, &mut caller, &read, None)
        .await
        .map_err(failure)?;
    Ok(data)
}

async fn ended(service: &Service, lane: &Unit, result: Value) -> TestResult {
    finish(service, lane, result).await?;
    transition(service, lane, "stopped").await
}

fn blocked() -> Value {
    json!({"status":"blocked","summary":"stuck","blocked":[{"question":"Which port?","recommend":"8080"}]})
}

fn done() -> Value {
    json!({"status":"done","summary":"PR #7"})
}

fn forget_checks(service: &Service) -> TestResult {
    let mut checked = settle::checked(service).map_err(failure)?;
    checked.as_mut().ok_or("no checks")?.clear();
    Ok(())
}

async fn held(service: &Service) -> TestResult<Vec<(String, String, String)>> {
    let listed = read(service, CommandId::Ls, json!({})).await?;
    let rows = listed["units"].as_array().into_iter().flatten();
    let rows = rows.filter(|row| row["role"] == "lane").map(|row| {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let reason = text(&row["lane"]["held"]["reason"]);
        (text(&row["name"]), reason, text(&row["reason"]))
    });
    Ok(rows.collect())
}

async fn restart(service: &Service, lane: &Unit) -> TestResult<String> {
    let mut caller = session_cmds::service_caller(service).map_err(failure)?;
    let restart = lanes::targeting(CommandId::Restart, &lane.id);
    let key = super::start_tests::request_key()?;
    let accepted = dispatch(service, &mut caller, &restart, Some(key)).await;
    let receipt = accepted.map_err(failure)?.1.ok_or("missing receipt")?;
    let operation = receipt.job.ok_or("missing job")?;
    let ready = Request::JobPhase {
        operation: operation.clone(),
        from: "accepted".into(),
        phase: "ready".into(),
    };
    units::request(&service.writer, ready).await?;
    let _ = run_job(service, &operation).await;
    let saved = snapshot(service).await.map_err(failure)?;
    let unit = saved.units.iter().find(|unit| unit.id == lane.id);
    let unit = unit.ok_or("missing lane")?;
    assert!(unit.closed.is_none());
    Ok(unit.launch_id.clone())
}

fn names(rows: &Value) -> Vec<&str> {
    let rows = rows.as_array().into_iter().flatten();
    let mut names: Vec<_> = rows.filter_map(|row| row["name"].as_str()).collect();
    names.sort_unstable();
    names
}

async fn sweep(service: &Service, wait: u64) -> TestResult<Vec<String>> {
    let closed = session_cmds::sweep(service, now() + wait).await;
    let mut closed = closed.map_err(failure)?;
    closed.sort_unstable();
    Ok(closed)
}

#[test]
fn finished_lanes_reach_history_alone_unless_work_or_a_question_is_left() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = quiet(&fixture.0).await?;
        let owner = launch(&service, "planner", None, 71).await?;
        let failed = launch(&service, "failed", Some(&owner.id), 72).await?;
        let blocked = launch_with(&service, "blocked", None, 73, |spec| {
            spec["role"] = json!("lane");
            spec["runner"] = json!({"argv":["fixture"],"directory":service.home,"specification":{"kind":"lane","role":"build"}});
        })
        .await?;
        launch(&service, "running", Some(&owner.id), 74).await?;
        let unsaved = dirty(&service, "unsaved", &owner.id, 75).await?;
        let failure_result = json!({"status":"failed","summary":"checks failed"});
        ended(&service, &failed, failure_result).await?;
        ended(&service, &blocked, super::settle_tests::blocked()).await?;
        ended(&service, &unsaved, done()).await?;
        assert!(sweep(&service, 0).await?.is_empty());
        let listed = read(&service, CommandId::Ls, json!({})).await?;
        let shown = ["blocked", "failed", "planner", "running", "unsaved"];
        assert_eq!(names(&listed["units"]), shown);
        assert_eq!(sweep(&service, 40).await?, ["failed"]);

        for all in [false, true] {
            let listed = read(&service, CommandId::Ls, json!({"all":all})).await?;
            let shown = ["blocked", "planner", "running", "unsaved"];
            assert_eq!(names(&listed["units"]), shown);
            assert_eq!(listed["stopped"], json!([]));
            for (name, reason) in [("blocked", "question"), ("unsaved", "unsaved_work")] {
                let mut units = listed["units"].as_array().into_iter().flatten();
                let lane = units.find(|unit| unit["name"] == name).ok_or("not held")?;
                assert_eq!(lane["lane"]["status"], "needs_input");
                assert_eq!(lane["lane"]["held"]["reason"], reason);
                assert_eq!(lane["lane"]["held"]["message"], lane["reason"]);
                let question = &lane["result"]["blocked"][0]["question"];
                assert_eq!(question == "Which port?", reason == "question");
            }
        }
        let mut exited = lanes::targeting(CommandId::Wait, "failed");
        exited.arguments.insert("until".into(), json!("exited"));
        let waited = super::super::terminal::dispatch(&service, &exited).await;
        assert_eq!(waited.map_err(failure)?.0["met"], true);

        transition(&service, &owner, "stopped").await?;
        transition(&service, &owner, "closed").await?;
        let owned = json!({"owner":format!("destination:{}", owner.id)});
        let history = read(&service, CommandId::HistoryLs, owned).await?;
        assert_eq!(names(&history["records"]), ["failed"]);
        let row = &history["records"][0];
        assert_eq!(row["owner"], json!(owner.id));
        assert_eq!(row["owner_title"], "planner");
        let result = json!({"status":"failed","summary":"checks failed","blocked":[]});
        assert_eq!(row["result"], result);
        Ok(())
    })
}

#[test]
fn unsaved_lanes_wait_for_a_silent_owner_but_follow_a_closed_one() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = quiet(&fixture.0).await?;
        let gone = launch(&service, "planner", None, 71).await?;
        for (name, parent, pid) in [("orphan", &*gone.id, 72), ("remote", "absent:u-remote", 73)] {
            let lane = dirty(&service, name, parent, pid).await?;
            ended(&service, &lane, done()).await?;
        }
        transition(&service, &gone, "closed").await?;
        assert!(sweep(&service, 40).await?.is_empty());
        assert_eq!(sweep(&service, 3700).await?, ["orphan"]);
        let history = read(&service, CommandId::HistoryLs, json!({})).await?;
        assert_eq!(names(&history["records"]), ["orphan", "planner"]);
        let mut rows = history["records"].as_array().into_iter().flatten();
        let orphan = rows.find(|row| row["name"] == "orphan").ok_or("no row")?;
        let kept = orphan["reason"].as_str().unwrap_or_default();
        assert!(kept.starts_with("Workspace was kept"), "{orphan}");
        Ok(())
    })
}

#[test]
fn pr_facts_follow_a_closed_lane_while_its_owner_is_open() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = quiet(&fixture.0).await?;
        let owner = launch(&service, "planner", None, 71).await?;
        let lane = dirty(&service, "build-7", &owner.id, 72).await?;
        transition(&service, &lane, "closed").await?;
        let known =
            |state: &str| json!({"build-7":{"data":{"unit_id":lane.id,"pr":{"state":state}}}});
        let saved = snapshot(&service).await.map_err(failure)?;
        for (state, wait, followed) in [
            ("MERGED", 60, true),
            ("OPEN", 7200, true),
            ("MERGED", 7200, false),
        ] {
            let rows = session_cmds::followed(&saved.units, &known(state), now() + wait);
            let row = rows.iter().find(|row| row["name"] == "build-7");
            assert_eq!(row.is_some(), followed, "{state} {wait}");
            if let Some(row) = row {
                assert_eq!(
                    (&row["dir"], &row["branch"]),
                    (&json!("/fixture/source"), &json!("topic"))
                );
            }
        }
        transition(&service, &owner, "closed").await?;
        let saved = snapshot(&service).await.map_err(failure)?;
        let rows = session_cmds::followed(&saved.units, &known("OPEN"), now());
        assert!(rows.is_empty());
        Ok(())
    })
}

#[test]
fn a_lane_cut_off_by_a_reboot_stays_listed_until_it_is_resumed() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = quiet(&fixture.0).await?;
        let owner = launch(&service, "planner", None, 71).await?;
        let lane = launch(&service, "build", Some(&owner.id), 72).await?;
        let late = launch(&service, "late", Some(&owner.id), 73).await?;
        for lane in [&lane, &late] {
            transition(&service, lane, "stopped").await?;
        }
        for wait in [40, 90_000] {
            assert!(sweep(&service, wait).await?.is_empty());
        }
        let shown = held(&service).await?;
        for (row, name) in shown.iter().zip(["build", "late"]) {
            let expected = (name, "interrupted", lane::INTERRUPTED);
            assert_eq!((&*row.0, &*row.1, &*row.2), expected);
        }
        let saved = snapshot(&service).await.map_err(failure)?;
        let owners = [&owner];
        let told = session_cmds::completion_input(&service, &saved.units, &owners);
        let told = told.await.map_err(failure)?;
        let rows = &told["all"]["hosts"][0]["units"];
        assert_eq!(names(rows), ["build", "late"]);
        assert_eq!(rows[0]["result"]["status"], "interrupted");

        forget_checks(&service)?;
        let shown = held(&service).await?;
        assert_eq!(shown.len(), 2);
        assert!(
            shown
                .iter()
                .all(|row| row.1.is_empty() && !row.2.is_empty())
        );

        let path = unit_dir(&service, "late")?;
        let result = json!({"launch_id":late.launch_id,"status":"done","summary":"PR #8"});
        std::fs::write(path.join("result.json"), result.to_string())?;
        assert_eq!(sweep(&service, 40).await?, ["late"]);
        assert_ne!(restart(&service, &lane).await?, lane.launch_id);
        Ok(())
    })
}

#[test]
fn a_lane_restarted_after_the_snapshot_is_not_closed() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = quiet(&fixture.0).await?;
        let owner = launch(&service, "planner", None, 71).await?;
        let replaced = launch(&service, "replaced", Some(&owner.id), 72).await?;
        let revived = launch(&service, "revived", Some(&owner.id), 73).await?;
        for lane in [&replaced, &revived] {
            ended(&service, lane, done()).await?;
        }
        let stale = snapshot(&service).await.map_err(failure)?;
        let launch = restart(&service, &replaced).await?;
        assert_ne!(launch, replaced.launch_id);
        let live = Request::Receipt {
            launch: revived.launch_id.clone(),
            pane: "%73".into(),
            root: serde_json::from_value(json!({
                "launch_id":revived.launch_id,"unit_id":revived.id,"pid":73,"native_start":"ticks:1",
                "boot_id":"fixture-boot","uid":service.uid,"gid":service.uid,
                "oneshot":true,"read_only":false,"created_at":now()
            }))?,
        };
        units::request(&service.writer, live).await?;
        let closed = session_cmds::settle(&service, &stale, now() + 40).await;
        assert!(closed.map_err(failure)?.is_empty());
        let saved = snapshot(&service).await.map_err(failure)?;
        for (lane, launch) in [(&replaced, &launch), (&revived, &revived.launch_id)] {
            let unit = saved.units.iter().find(|unit| unit.id == lane.id);
            let unit = unit.ok_or("missing lane")?;
            assert!(unit.closed.is_none());
            assert_eq!(&unit.launch_id, launch);
            assert_ne!(unit.phase, "stop_intent");
        }
        Ok(())
    })
}

#[test]
fn a_blocked_question_is_held_until_its_owner_has_it() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = quiet(&fixture.0).await?;
        let owner = launch(&service, "planner", None, 71).await?;
        let gone = launch(&service, "gone", None, 72).await?;
        let owners = [&*owner.id, &gone.id, "absent:u-remote"];
        let mut saved = Vec::new();
        for (index, owner) in owners.into_iter().enumerate() {
            let name = format!("lane-{index}");
            let lane = launch(&service, &name, Some(owner), 73 + index as u32).await?;
            ended(&service, &lane, blocked()).await?;
            saved.push(lane);
        }
        transition(&service, &gone, "closed").await?;
        for wait in [40, 90_000] {
            assert!(sweep(&service, wait).await?.is_empty());
        }
        forget_checks(&service)?;
        assert!(sweep(&service, 40).await?.is_empty());
        let shown = held(&service).await?;
        assert_eq!(shown.len(), 3);
        for row in shown {
            assert_eq!((&*row.1, &*row.2), ("question", "Which port?"));
        }

        let caller = local(service.uid, &service.host, "fixture", "launch")?;
        let send = airship_engine::delivery::Mutation {
            authorization: Authorization::for_caller(&caller, false, None)?,
            generation: service.generation.clone(),
            key: RequestKey::generate(now())?,
            action: airship_engine::delivery::Action::Send {
                unit: owner.id.clone(),
                launch: Some(owner.launch_id.clone()),
                conversation_revision: Some(0),
                text: "lane-0 blocked: Which port?".into(),
                draft: false,
                attachments: vec![],
            },
            dry_run: false,
            answered_by: None,
        };
        let told = airship_engine::delivery::FrameworkMessage {
            check: "orch-done".into(),
            min_gap: 0,
            completions: vec![(saved[0].id.clone(), saved[0].launch_id.clone())],
            nudge: None,
            finding: None,
        };
        let send = airship_engine::delivery::Request::FrameworkSend(Box::new(send), told);
        airship_engine::delivery::request(&service.writer, send).await?;
        assert_eq!(sweep(&service, 40).await?, ["lane-0"]);
        let owned = json!({"owner":owner.id});
        let history = read(&service, CommandId::HistoryLs, owned).await?;
        assert_eq!(history["records"][0]["result"], blocked());
        Ok(())
    })
}

#[test]
fn stopping_an_owner_names_open_questions_and_leaves_interrupted_lanes() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = quiet(&fixture.0).await?;
        let owner = launch(&service, "planner", None, 71).await?;
        let asking = launch(&service, "asking", Some(&owner.id), 72).await?;
        let cut = launch(&service, "cut", Some(&owner.id), 73).await?;
        ended(&service, &asking, blocked()).await?;
        transition(&service, &cut, "stopped").await?;
        let started = Request::Complete {
            unit: asking.id,
            operation: asking.operation_id,
            command: "start".into(),
            result: json!({}),
        };
        units::request(&service.writer, started).await?;
        let job = super::lanes_tests::accept(&service, "planner", false).await?;
        let result = run_job(&service, &job).await.map_err(failure)?;
        let asked = json!([{"unit":"destination:asking","reason":"Which port?"}]);
        assert_eq!(result["asking_lanes"], asked, "{result}");
        assert_eq!(result["reaped_lanes"], json!(["asking"]));
        let left = json!([{"unit":"destination:cut","reason":lane::INTERRUPTED}]);
        assert_eq!(result["interrupted_lanes"], left);
        assert_eq!(held(&service).await?.len(), 1);
        let history = read(&service, CommandId::HistoryLs, json!({"name":"asking"})).await?;
        assert_eq!(history["records"][0]["result"], blocked());
        Ok(())
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Cascade,
    Stop,
    Unconfirmed,
    StopCompletion,
    CloseCompletion,
    ParentCompletion,
}

#[derive(Default)]
struct Attempts {
    failed: usize,
    stops: usize,
    closes: usize,
    closed: bool,
    recovering: bool,
}

async fn forget(service: &Service, name: &str) -> TestResult {
    let rows = history(service, Some(name)).await.map_err(failure)?;
    let id = &rows.first().ok_or("missing history")?.record["id"];
    let mut caller = session_cmds::service_caller(service).map_err(failure)?;
    let mut request = lanes::targeting(CommandId::HistoryForget, "");
    request.arguments = serde_json::from_value(json!({"id":id}))?;
    let key = super::start_tests::request_key()?;
    session_cmds::dispatch(service, &mut caller, &request, Some(key))
        .await
        .map_err(failure)?;
    let rows = history(service, Some(name)).await.map_err(failure)?;
    assert!(rows.is_empty());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn retrying_completion_leaves_forgotten_history_absent() -> TestResult {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    for command in [CommandId::Stop, CommandId::Close] {
        let fixture = Fixture::new()?;
        let service = quiet(&fixture.0).await?;
        let unit = launch(&service, "planner", None, 71).await?;
        let job = super::lanes_tests::accept_command(&service, command, "planner", false).await?;
        let refused = AtomicBool::new(false);
        service
            .writer
            .on_submission(Box::new(move |request| match request {
                DbRequest::Units(Request::Complete { .. }) if !refused.swap(true, SeqCst) => {
                    Err(storage::Error::StoreBusy)
                }
                DbRequest::Units(Request::Transition { .. }) if refused.load(SeqCst) => {
                    Err(storage::Error::Refused)
                }
                _ => Ok(()),
            }))?;
        assert!(run_job(&service, &job).await.is_err());
        forget(&service, "planner").await?;
        tokio::time::advance(lifecycle::refusal_delay(lifecycle::tick_period()).next()).await;
        let result = run_job(&service, &job).await.map_err(failure)?;
        if command == CommandId::Stop {
            assert_eq!(result.get("history_id"), Some(&Value::Null));
        } else {
            assert_eq!(result["history"].get("id"), Some(&Value::Null));
            assert_eq!(result["history"]["launch_id"], unit.launch_id);
        }
        let listed = read(&service, CommandId::HistoryLs, json!({})).await?;
        assert_eq!(listed["records"], json!([]));
    }
    Ok(())
}

async fn recover_cascade(fault: Failure) -> TestResult {
    let fixture = Fixture::new()?;
    let service = quiet(&fixture.0).await?;
    let owner = launch(&service, "planner", None, 71).await?;
    let dirty = dirty(&service, "dirty", &owner.id, 72).await?;
    ended(&service, &dirty, done()).await?;
    let running = fault != Failure::CloseCompletion;
    let asking = if running {
        let lane = launch_with(&service, "asking", Some(&owner.id), 73, |spec| {
            spec["runner"] = Value::Null;
            spec["oneshot"] = json!(false);
            spec["capabilities"] = json!(["ask", "inbox"]);
        })
        .await?;
        let caller = local(service.uid, &service.host, &lane.id, &lane.launch_id)?;
        service
            .writer
            .submit(DbRequest::CreateDecision(CreateDecision {
                authorization: Authorization::for_caller(&caller, false, None)?,
                generation: service.generation.clone(),
                key: RequestKey::generate(now())?,
                expected_policy_revision: 0,
                input: DecisionInput {
                    action: None,
                    asker: Asker::Unit {
                        unit: lane.id.clone(),
                    },
                    question: "Which port?".into(),
                    recommendation: "8080".into(),
                    context: String::new(),
                    options: Vec::new(),
                },
            }))
            .await?;
        lane
    } else {
        let lane = launch(&service, "asking", Some(&owner.id), 73).await?;
        ended(&service, &lane, blocked()).await?;
        lane
    };
    for lane in [&dirty, &asking] {
        super::lanes_tests::complete_start(&service, lane).await?;
    }
    let command = if fault == Failure::Cascade {
        CommandId::Close
    } else {
        CommandId::Stop
    };
    let job = super::lanes_tests::accept_command(&service, command, "planner", running).await?;
    let log = Arc::new(std::sync::Mutex::new(Attempts::default()));
    let capture = log.clone();
    let parent = job.clone();
    let probe = move |request: &DbRequest| {
        let DbRequest::Units(request) = request else {
            return Ok(());
        };
        let mut attempts = capture.lock().map_err(|_| storage::Error::Closed)?;
        let fail = match request {
            Request::Transition { unit, phase, .. } if *unit == asking.id && phase == "stopped" => {
                attempts.stops += 1;
                matches!(fault, Failure::Stop | Failure::Unconfirmed)
            }
            Request::Transition { unit, phase, .. } if *unit == asking.id && phase == "closed" => {
                attempts.closes += 1;
                false
            }
            Request::Complete { unit, command, .. } if *unit == asking.id => {
                (command == "stop" && fault == Failure::StopCompletion)
                    || (command == "close" && fault == Failure::CloseCompletion)
            }
            Request::Complete { unit, command, .. } if *unit == dirty.id && command == "close" => {
                attempts.closed = true;
                false
            }
            Request::Cascade { operation, .. } if *operation == parent => {
                attempts.closed && fault == Failure::Cascade
            }
            Request::Complete { operation, .. } if *operation == parent => {
                fault == Failure::ParentCompletion
            }
            _ => false,
        };
        if fail && !attempts.recovering {
            attempts.failed += 1;
            return Err(if fault == Failure::Unconfirmed {
                storage::Error::InvalidRequest("stop_unconfirmed")
            } else {
                storage::Error::StoreBusy
            });
        }
        Ok(())
    };
    service.writer.on_submission(Box::new(probe.clone()))?;
    let lookup = Request::JobResult {
        operation: job.clone(),
    };
    let result = || units::request(&service.writer, lookup.clone());
    let initial = run_job(&service, &job).await;
    assert!(initial.is_err(), "{fault:?}: {initial:?}");
    assert_eq!(log.lock().map_err(|_| "attempts")?.failed, 1);
    assert!(matches!(result().await?, Reply::Missing));
    let tick = lifecycle::tick_period();
    let mut delay = lifecycle::refusal_delay(tick);
    for pass in 1..=3 {
        reconcile(&service).await.map_err(failure)?;
        session_cmds::health(&service, true, false)
            .await
            .map_err(failure)?;
        assert_eq!(log.lock().map_err(|_| "attempts")?.failed, pass);
        assert!(matches!(result().await?, Reply::Missing));
        if pass == 3 {
            break;
        }
        let wait = if fault == Failure::Unconfirmed {
            tick
        } else {
            delay.next()
        };
        tokio::time::advance(wait - Duration::from_millis(1)).await;
        reconcile(&service).await.map_err(failure)?;
        assert_eq!(log.lock().map_err(|_| "attempts")?.failed, pass);
        tokio::time::advance(Duration::from_millis(1)).await;
        let outcome = reconcile(&service).await;
        if fault == Failure::Unconfirmed {
            assert!(outcome.map_err(failure)?);
        } else {
            assert!(outcome.is_err_and(|record| record.code == "store_busy"));
        }
    }
    if matches!(fault, Failure::StopCompletion | Failure::CloseCompletion) {
        forget(&service, "asking").await?;
    }
    let path = Paths::resolve(&service.home, service.uid)?.database();
    drop(service);
    if fault == Failure::CloseCompletion {
        rusqlite::Connection::open(path)?.execute(
            "UPDATE operations SET result='{\"command\":\"stop\",\"result\":null}' WHERE id=?1",
            [&job],
        )?;
    } else if fault == Failure::ParentCompletion {
        rusqlite::Connection::open(path)?.execute_batch(
            "UPDATE decisions SET status='resolved';
             UPDATE operations SET result=NULL,payload=NULL WHERE phase='succeeded' AND kind IN ('stop','close');",
        )?;
    }
    let service = quiet(&fixture.0).await?;
    log.lock().map_err(|_| "attempts")?.recovering = true;
    service.writer.on_submission(Box::new(probe))?;
    lanes::remote_pass(&service, &job).await.map_err(failure)?;
    reconcile(&service).await.map_err(failure)?;
    let Reply::Complete { result, .. } = units::request(&service.writer, lookup).await? else {
        return Err("cascade did not recover".into());
    };
    assert_eq!(result["reaped_lanes"], json!(["asking", "dirty"]));
    let asked = json!([{"unit":"destination:asking","reason":"Which port?"}]);
    assert_eq!(result["asking_lanes"], asked);
    let rows = history(&service, Some("dirty")).await.map_err(failure)?;
    let reason = &rows.first().ok_or("missing closed lane")?.record["reason"];
    assert!(reason.as_str().is_some_and(|reason| !reason.is_empty()));
    let kept = json!([{"unit":"destination:dirty","reason":reason}]);
    assert_eq!(result["kept_lanes"], kept);
    if running {
        assert_eq!(result["stopped_lanes"], json!(["destination:asking"]));
    }
    if fault == Failure::CloseCompletion {
        let rows = history(&service, Some("asking")).await.map_err(failure)?;
        assert!(rows.is_empty());
    }
    assert_eq!(run_job(&service, &job).await.map_err(failure)?, result);
    let attempts = log.lock().map_err(|_| "attempts")?;
    assert_eq!(attempts.closes, 1);
    if fault == Failure::StopCompletion {
        assert_eq!(attempts.stops, 1);
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn refused_reap_after_closing_lanes_recovers_the_whole_result() -> TestResult {
    recover_cascade(Failure::Cascade).await
}

#[tokio::test(start_paused = true)]
async fn refused_lane_stop_runs_once_per_pass() -> TestResult {
    recover_cascade(Failure::Stop).await
}

#[tokio::test(start_paused = true)]
async fn unconfirmed_lane_stop_waits_for_the_next_pass() -> TestResult {
    recover_cascade(Failure::Unconfirmed).await
}

#[tokio::test(start_paused = true)]
async fn refused_lane_stop_completion_does_not_repeat_the_stop() -> TestResult {
    recover_cascade(Failure::StopCompletion).await
}

#[tokio::test(start_paused = true)]
async fn unflagged_parent_waits_for_closed_lane_completion_and_resumes_from_legacy_rows()
-> TestResult {
    recover_cascade(Failure::CloseCompletion).await
}

#[tokio::test(start_paused = true)]
async fn refused_parent_completion_recovers_closed_lane_details() -> TestResult {
    recover_cascade(Failure::ParentCompletion).await
}

#[tokio::test(start_paused = true)]
async fn refused_transition_after_not_attempted_recovers_even_without_legacy_history() -> TestResult
{
    let fixture = Fixture::new()?;
    let service = quiet(&fixture.0).await?;
    let unit = super::completion_tests::begin(&service, "inert", None, |_| {}).await?;
    transition(&service, &unit, "launch_unknown").await?;
    let job = super::lanes_tests::accept(&service, "inert", false).await?;
    let refuse = |request: &DbRequest| {
        if matches!(request, DbRequest::Units(Request::Transition { phase, .. }) if phase == "stopped")
        {
            return Err(storage::Error::StoreBusy);
        }
        Ok(())
    };
    service.writer.on_submission(Box::new(refuse))?;
    assert!(run_job(&service, &job).await.is_err());
    let rows = history(&service, Some("inert")).await.map_err(failure)?;
    assert_eq!(rows.len(), 1);
    let path = Paths::resolve(&service.home, service.uid)?.database();
    drop(service);
    rusqlite::Connection::open(path)?.execute("DELETE FROM unit_history WHERE name='inert'", [])?;
    let service = quiet(&fixture.0).await?;
    service.writer.on_submission(Box::new(refuse))?;
    let result = run_job(&service, &job).await.map_err(failure)?;
    let rows = history(&service, Some("inert")).await.map_err(failure)?;
    assert_eq!(result.get("history_id"), Some(&Value::Null));
    assert!(rows.is_empty());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_workspace_occupied_after_queueing_uses_the_close_diagnostic() -> TestResult {
    let fixture = Fixture::new()?;
    let service = quiet(&fixture.0).await?;
    let owner = launch(&service, "planner", None, 71).await?;
    let path = service.home.join("workspace");
    let lane = launch_with(&service, "build", Some(&owner.id), 72, |spec| {
        spec["worktree"] = json!({"source":"/fixture/source","path":path,"branch":"topic",
            "base":"main","disposable":true,"git":"/usr/bin/false","common":service.home,"common_identity":[1,2]});
    }).await?;
    ended(&service, &lane, done()).await?;
    super::lanes_tests::complete_start(&service, &lane).await?;
    assert!(units::worktree::unsaved(&service.home, &lane)?.is_none());
    let job = super::lanes_tests::accept(&service, "planner", true).await?;
    let note = units::LaneNotes { asking: None };
    let close = Request::Cascade {
        operation: job.clone(),
        reap: Some(BTreeMap::from([(lane.id.clone(), note)])),
    };
    units::request(&service.writer, close).await?;
    drop(service);
    let service = quiet(&fixture.0).await?;
    std::fs::create_dir(&path)?;
    std::fs::write(path.join("draft"), "unsaved")?;
    launch_with(&service, "other", None, 73, |spec| {
        spec["cwd"] = json!(path)
    })
    .await?;
    let result = run_job(&service, &job).await.map_err(failure)?;
    let rows = history(&service, Some("build")).await.map_err(failure)?;
    let reason = &rows.first().ok_or("missing lane history")?.record["reason"];
    assert!(reason.as_str().is_some_and(|reason| !reason.is_empty()));
    assert_eq!(
        result["kept_lanes"],
        json!([{"unit":"destination:build","reason":reason}])
    );
    assert_eq!(std::fs::read_to_string(path.join("draft"))?, "unsaved");
    Ok(())
}
