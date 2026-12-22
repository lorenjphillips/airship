use super::completion_tests::{launch, launch_with, quiet, transition};
use super::start_tests::{Fixture, TestResult, failure, run};
use super::*;
use airship_engine::{
    framework::jobs::{self, Intent},
    units::Unit,
};

async fn report(service: &Service, lane: &Unit, pr: Value) -> TestResult {
    let framework = session_cmds::load_framework(service, Some("default")).map_err(failure)?;
    let id = units::new_launch_id()?;
    let intent = Intent {
        id: id.clone(),
        framework: framework.identity,
        hook: "status.collect".into(),
        hook_id: "status".into(),
        scope: identity::CallbackScope {
            framework_label: "fixture".into(),
            served: None,
        },
        policy_revision: super::super::framework::policy(service)
            .await
            .map_err(failure)?,
        deadline: now() + 60,
    };
    jobs::request(&service.writer, jobs::Request::Begin(intent)).await?;
    let units = json!({&lane.name:{"chips":[],"data":{"unit_id":lane.id,"pr":pr}}});
    let complete = jobs::Request::Complete {
        job: id,
        response: Some(json!({"result":{"units":units,"host":{}}})),
        failure: None,
        logs: vec![],
    };
    jobs::request(&service.writer, complete).await?;
    Ok(())
}

async fn shown(service: &Service, lane: &Unit) -> TestResult<Value> {
    let saved = snapshot(service).await.map_err(failure)?;
    let lane = saved.units.iter().find(|unit| unit.id == lane.id);
    let lane = lane.ok_or("missing lane")?;
    let unit = super::super::observations::public_unit(service, lane).await;
    Ok(unit.map_err(failure)?["lane"].clone())
}

#[test]
fn a_merged_lane_settles_and_is_swept_an_hour_later_unless_its_work_is_unsaved() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = quiet(&fixture.0).await?;
        let owner = launch(&service, "planner", None, 71).await?;
        let lane = launch(&service, "build-7", Some(&owner.id), 72).await?;
        let unsaved = launch_with(&service, "build-8", Some(&owner.id), 73, |spec| {
            spec["worktree"] = json!({"source":service.home,"path":service.home,"branch":"topic",
                "base":"main","disposable":true,"git":"/usr/bin/false","common":service.home,"common_identity":[1,2]});
        })
        .await?;
        transition(&service, &lane, "stopped").await?;
        transition(&service, &unsaved, "stopped").await?;
        let merged = json!({"url":"pr/7","state":"MERGED","closed":now()});
        for (lane, settled) in [(&unsaved, false), (&lane, true)] {
            report(&service, lane, merged.clone()).await?;
            assert!(shown(&service, lane).await?["settled"].is_null());
            let context = service.units.as_ref().ok_or("missing context")?;
            *context.workspaces.lock().map_err(|_| "poisoned")? = Default::default();
            settle::check(&service).await.map_err(failure)?;
            let state = shown(&service, lane).await?;
            assert_eq!(state["status"], "idle");
            assert_eq!(state["settled"]["reason"] == "merged", settled, "{state}");
            for (wait, reaped) in [(0, false), (3700, settled)] {
                let names = session_cmds::sweep(&service, now() + wait).await;
                assert_eq!(names.map_err(failure)?.contains(&lane.name), reaped);
            }
        }
        Ok(())
    })
}
