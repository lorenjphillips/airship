use super::*;
use crate::service::units::start_tests::{Fixture, TestResult, failure, run, service};
use airship_engine::framework::jobs::{self, Intent};

async fn collect(service: &Service, identity: &str, result: Option<Value>) -> TestResult {
    let jobs::Reply::Policy(policy_revision) =
        jobs::request(&service.writer, jobs::Request::Policy).await?
    else {
        return Err("missing policy".into());
    };
    let job = engine_units::new_launch_id()?;
    jobs::request(
        &service.writer,
        jobs::Request::Begin(Intent {
            id: job.clone(),
            framework: identity.into(),
            hook: "status.collect".into(),
            hook_id: "status".into(),
            scope: identity::CallbackScope {
                framework_label: "fixture".into(),
                served: None,
            },
            policy_revision,
            deadline: now() + 120,
        }),
    )
    .await?;
    jobs::request(
        &service.writer,
        jobs::Request::Complete {
            job,
            failure: result.is_none().then(|| "collection_failed".into()),
            response: result.map(|result| json!({"result":result})),
            logs: Vec::new(),
        },
    )
    .await?;
    Ok(())
}

async fn start(service: &Service, name: &str, framework: &str) -> TestResult<String> {
    let uid = service.uid;
    let caller = identity::verify_local(
        PeerCredentials {
            uid,
            gid: uid,
            pid: Some(42),
        },
        &Inspector(uid),
        &scope(&service.host, uid, &[]),
    )?;
    let spec = serde_json::from_value(json!({
        "role":"lane","runtime":"stub","cwd":service.home,"permissions":"ask",
        "framework":framework,"tags":{},"capabilities":[],"oneshot":false,
        "launch":{"unit":name,"cwd":service.home,"unit_dir":service.home.join(name),
            "mode":"tui","permission":"ask","allow":[],"extra_dirs":[],"env":{}}
    }))?;
    let Reply::Accepted { unit, .. } = engine_units::request(
        &service.writer,
        Request::Begin(Box::new(Begin {
            authorization: Authorization::for_caller(&caller, false, Some("fixture"))?,
            generation: service.generation.clone(),
            key: RequestKey::generate(now())?,
            command: "start".into(),
            payload: json!({"name":name}),
            name: name.into(),
            spec: Some(Box::new(spec)),
            launch_id: engine_units::new_launch_id()?,
            slots: 20,
            settled: None,
            dry_run: false,
        })),
    )
    .await?
    else {
        return Err("missing unit".into());
    };
    Ok(unit.id)
}

fn row<'a>(host: &'a Value, name: &str) -> TestResult<&'a Value> {
    host["units"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|unit| unit["name"] == name)
        .ok_or_else(|| "missing unit".into())
}

#[test]
fn status_and_ls_share_each_resolved_framework_and_keep_failures_local() -> TestResult {
    run(FRAMEWORK_READS.scope(Default::default(), mixed_status()))
}

async fn mixed_status() -> TestResult {
    let fixture = Fixture::new()?;
    let mut service = service(&fixture.0).await?;
    service.units.as_mut().ok_or("missing context")?.framework = "default".into();
    let primary = session_cmds::load_framework(&service, None).map_err(failure)?;
    let other = session_cmds::load_framework(&service, Some("none")).map_err(failure)?;
    let alpha = start(&service, "alpha", "default@old").await?;
    start(&service, "beta", "none@old").await?;
    start(&service, "gamma", &other.identity).await?;
    start(&service, "delta", "absent@old").await?;
    let result = json!({
        "host":{"chips":[{"text":"main"}],"data":{"count":3}},
        "units":{
            "alpha":{"chips":[{"text":"a"}],"data":{"unit_id":alpha,"pr":{"state":"OPEN","checks":"failed"}}},
            "beta":{"chips":[{"text":"wrong"}]},"delta":{"data":{"wrong":true}}
        }
    });
    collect(&service, &primary.identity, Some(result)).await?;
    collect(&service, &primary.identity, None).await?;
    collect(
        &service,
        &other.identity,
        Some(json!({
            "host":{"chips":[{"text":"secondary"}]},
            "units":{"beta":{"chips":[{"text":"b"}]},"gamma":{"data":{"count":2}}}
        })),
    )
    .await?;
    let [first, second, ..] = primary.ticks.as_slice() else {
        return Err("missing checks".into());
    };
    for (framework, check, code) in [
        (&primary.identity, second.id.as_str(), "second"),
        (&primary.identity, "retired-check", "stale"),
        (&primary.identity, first.id.as_str(), "first"),
        (&other.identity, first.id.as_str(), "other"),
    ] {
        jobs::request(
            &service.writer,
            jobs::Request::CheckFailure {
                framework: framework.clone(),
                check: check.into(),
                code: code.into(),
            },
        )
        .await?;
    }
    let status = service.read_status().await.map_err(failure)?;
    let host = delivery::host_status(&service, &status, false)
        .await
        .map_err(failure)?;
    assert_eq!(FRAMEWORK_READS.with(std::cell::Cell::get), 2);
    assert_eq!(host["framework"]["identity"], primary.identity);
    assert_eq!(host["framework"]["chips"][0]["text"], "main");
    assert_eq!(host["framework"]["data"]["count"], 3);
    assert!(host["framework"].get("units").is_none());
    assert_eq!(
        host["framework"]["errors"],
        json!([
            {"hook":"status.collect","error":"collection_failed"},
            {"hook":"tick.check","check":first.id,"error":"first"},
            {"hook":"tick.check","check":second.id,"error":"second"}
        ])
    );
    assert_eq!(row(&host, "alpha")?["framework"]["chips"][0]["text"], "a");
    assert_eq!(row(&host, "alpha")?["lane"]["status"], "ci_failed");
    assert_eq!(row(&host, "beta")?["framework"]["chips"][0]["text"], "b");
    assert_eq!(row(&host, "gamma")?["framework"]["data"]["count"], 2);
    assert!(row(&host, "delta")?["framework"].is_null());
    let brief = delivery::host_status(&service, &status, true)
        .await
        .map_err(failure)?;
    assert_eq!(FRAMEWORK_READS.with(std::cell::Cell::get), 3);
    assert!(brief.get("units").is_none());
    assert_eq!(brief["framework"], host["framework"]);

    assert_eq!(list(&service).await?["units"], host["units"]);

    collect(
        &service,
        &other.identity,
        Some(json!({"units":{"beta":{"data":{"new":true}}}})),
    )
    .await?;
    service.units.as_mut().ok_or("missing context")?.framework = "absent".into();
    let view = Arc::new(units::view(&service).await.map_err(failure)?);
    let updated = delivery::host_status_with_view(&service, &status, false, Some(view))
        .await
        .map_err(failure)?;
    assert_eq!(FRAMEWORK_READS.with(std::cell::Cell::get), 7);
    assert!(updated["framework"]["identity"].is_null());
    assert_eq!(
        updated["framework"]["errors"][0]["code"],
        "framework_missing"
    );
    assert_eq!(
        row(&updated, "alpha")?["framework"]["chips"][0]["text"],
        "a"
    );
    assert_eq!(row(&updated, "beta")?["framework"]["data"]["new"], true);
    assert!(row(&updated, "gamma")?["framework"].is_null());
    assert_eq!(list(&service).await?["units"], updated["units"]);
    Ok(())
}

async fn list(service: &Service) -> TestResult<Value> {
    let mut caller = units::start_tests::local(service.uid, &service.host, "fixture", "launch")?;
    let invocation = Invocation {
        command: CommandId::Ls,
        arguments: Default::default(),
        options: Default::default(),
    };
    let before = FRAMEWORK_READS.with(std::cell::Cell::get);
    let (data, _) = units::dispatch(service, &mut caller, &invocation, None)
        .await
        .map_err(failure)?;
    assert_eq!(FRAMEWORK_READS.with(std::cell::Cell::get) - before, 2);
    Ok(data)
}
