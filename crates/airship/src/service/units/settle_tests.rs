use super::completion_tests::{finish, launch, launch_with, quiet, transition};
use super::start_tests::{Fixture, TestResult, failure, local, run};
use super::*;
use airship_engine::units::Unit;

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
        let asked = json!([{"question":"Which port?","recommend":"8080"}]);
        let results = [
            (
                &failed,
                json!({"status":"failed","summary":"checks failed"}),
            ),
            (
                &blocked,
                json!({"status":"blocked","summary":"stuck","blocked":asked}),
            ),
        ];
        for (lane, result) in results {
            finish(&service, lane, result).await?;
        }
        for lane in [&failed, &blocked, &unsaved] {
            transition(&service, lane, "stopped").await?;
        }
        assert!(sweep(&service, 0).await?.is_empty());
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
        let result = json!({"status":"failed","summary":"checks failed"});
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
            transition(&service, &lane, "stopped").await?;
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
