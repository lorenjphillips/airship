use super::*;
use airship_engine::doctor::probe::Output;

struct OfflineRunner;
impl Runner for OfflineRunner {
    fn run(
        &self,
        _executable: &str,
        _arguments: &[String],
        _timeout: Duration,
    ) -> io::Result<Output> {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "fixture probe unavailable",
        ))
    }
}

#[test]
fn local_rows_with_no_installation_keep_all_findings_and_make_no_native_calls()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "airship-doctor-{}",
        RequestKey::generate(SystemClock.now())?.random
    ));
    std::fs::create_dir(&root)?;
    let uid = std::fs::metadata(&root)?.uid();
    let paths = Paths::resolve(&root.join("home"), uid)?;
    let rows = local_files(paths.home(), "local", uid, &OfflineRunner);
    let report = Report::new(rows, false);
    assert_eq!(report.verdict, "fail");
    assert!(report.checks.iter().any(|row| row.id == "init.missing"));
    assert!(report.checks.iter().any(|row| row.id == "tmux.version"));
    assert!(
        report
            .checks
            .iter()
            .any(|row| row.id == "storage.home" && row.level == Level::Pass)
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn synthetic_canary_steps_keep_failures_and_cleanup_outcomes() -> Result<(), ErrorRecord> {
    let rows = canary_rows(
        "synthetic",
        &json!({"steps":[{"name":"Start unit","ok":true,"ms":2},{"name":"Send input","ok":false,"ms":3,"detail":"fixture refusal"},{"name":"Cleanup","ok":true,"ms":4}]}),
    )?;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].id, "canary.synthetic.start-unit");
    assert_eq!(rows[1].level, Level::Fail);
    assert_eq!(rows[1].detail, "fixture refusal");
    assert_eq!(rows[2].level, Level::Pass);
    assert!(canary_rows("synthetic", &json!({"steps":[]})).is_err());
    assert!(canary_rows("synthetic", &json!({"steps":[{"name":"Unknown","ms":1}]})).is_err());
    Ok(())
}

fn receipt_service(home: &Path, uid: u32) -> Result<Service, Box<dyn std::error::Error>> {
    let paths = Paths::resolve(home, uid)?;
    let writer = Writer::open(
        paths,
        "local".into(),
        Arc::new(SystemClock),
        DecisionLimits::default(),
    )?;
    let (stop, _) = watch::channel(false);
    Ok(Service {
        writer: Arc::new(writer),
        home: home.into(),
        host: "local".into(),
        uid,
        roots: Arc::new(std::sync::RwLock::new(Vec::new())),
        units: None,
        generation: "fixture-generation".into(),
        stop,
        ingress: Arc::new(Semaphore::new(1024)),
        jobs: Default::default(),
        tick_gate: Default::default(),
        completion_schedule: Default::default(),
        maintenance: std::sync::atomic::AtomicBool::new(false),
        maintenance_owner: false,
        identity_maintenance: std::sync::atomic::AtomicBool::new(false),
        upgrade_maintenance: std::sync::atomic::AtomicBool::new(false),
        connections: Default::default(),
        uninstall: std::sync::Mutex::new(None),
    })
}

#[tokio::test]
async fn doctor_canary_receipts_resume_after_writer_restart_and_rerun_without_effects()
-> Result<(), Box<dyn std::error::Error>> {
    use storage::canary::Request;
    let root = std::env::temp_dir().join(format!(
        "airship-doctor-{}",
        RequestKey::generate(SystemClock.now())?.random
    ));
    std::fs::create_dir(&root)?;
    let uid = std::fs::metadata(&root)?.uid();
    let home = root.join("home");
    let service = receipt_service(&home, uid)?;
    let run = canary_store(
        &service,
        Request::Begin {
            runtime: "synthetic".into(),
            position: 0,
        },
    )
    .await
    .map_err(|failure| io::Error::other(failure.message))?;
    let key = run.steps[0].key.clone();
    let id = run.id;
    let first =
        json!({"name":"start","ok":true,"ms":1,"data":{"unit":{"session_id":"fixture-session"}}});
    canary_store(
        &service,
        Request::Complete {
            runtime: "synthetic".into(),
            position: 0,
            result: first.clone(),
        },
    )
    .await
    .map_err(|failure| io::Error::other(failure.message))?;
    canary_store(
        &service,
        Request::Begin {
            runtime: "synthetic".into(),
            position: 1,
        },
    )
    .await
    .map_err(|failure| io::Error::other(failure.message))?;
    drop(service);
    let service = receipt_service(&home, uid)?;
    let restored = canary_store(
        &service,
        Request::Begin {
            runtime: "synthetic".into(),
            position: 0,
        },
    )
    .await
    .map_err(|failure| io::Error::other(failure.message))?;
    assert_eq!(restored.id, id);
    assert_eq!(restored.steps[0].key, key);
    assert_eq!(restored.steps[0].result.as_ref(), Some(&first));
    assert!(restored.steps[1].result.is_none());
    let conflict = canary_store(
        &service,
        Request::Complete {
            runtime: "synthetic".into(),
            position: 0,
            result: json!({"ok":false}),
        },
    )
    .await;
    assert!(conflict.is_err());
    for (position, name) in [
        "start",
        "wait-ready",
        "send",
        "wait-reply",
        "receipt",
        "peek",
        "ls",
        "stop",
        "cleanup",
    ]
    .into_iter()
    .enumerate()
    .take(7)
    .skip(1)
    {
        canary_store(
            &service,
            Request::Begin {
                runtime: "synthetic".into(),
                position,
            },
        )
        .await
        .map_err(|failure| io::Error::other(failure.message))?;
        canary_store(
            &service,
            Request::Complete {
                runtime: "synthetic".into(),
                position,
                result: json!({"name":name,"ok":position != 2,"ms":2,"detail":"saved outcome"}),
            },
        )
        .await
        .map_err(|failure| io::Error::other(failure.message))?;
    }
    drop(service);
    let service = receipt_service(&home, uid)?;
    let mut caller = identity::verify_local(
        PeerCredentials {
            uid,
            gid: uid,
            pid: None,
        },
        &NativeProcessInspector,
        &scope("local", uid, &[]),
    )?;
    let rows = canary_run(&service, &mut caller, "synthetic")
        .await
        .map_err(|failure| io::Error::other(failure.message))?;
    let repeated = canary_run(&service, &mut caller, "synthetic")
        .await
        .map_err(|failure| io::Error::other(failure.message))?;
    assert_eq!(rows.len(), 9);
    assert_eq!(rows[2].level, Level::Fail);
    assert_eq!(rows[8].id, "canary.synthetic.cleanup");
    assert_eq!(rows[8].level, Level::Fail);
    let completed = canary_store(
        &service,
        Request::Load {
            runtime: "synthetic".into(),
        },
    )
    .await
    .map_err(|failure| io::Error::other(failure.message))?;
    assert_eq!(completed.steps.len(), 9);
    assert_eq!(completed.steps[0].key, key);
    assert_eq!(completed.steps[0].result.as_ref(), Some(&first));
    assert_eq!(
        serde_json::to_value(&rows)?,
        serde_json::to_value(&repeated)?
    );
    drop(service);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn canary_recovers_a_committed_close_after_restart() -> units::start_tests::TestResult {
    use storage::canary::Request;
    use units::{
        completion_tests::{launch_with, quiet},
        start_tests::{Fixture, failure},
    };
    let root = Fixture::new()?;
    let service = quiet(&root.0).await?;
    let begin = |position| Request::Begin {
        runtime: "stub".into(),
        position,
    };
    for position in 0..8 {
        canary_store(&service, begin(position))
            .await
            .map_err(failure)?;
        let saved = Request::Complete {
            runtime: "stub".into(),
            position,
            result: json!({"name":"saved","ok":true,"ms":1}),
        };
        canary_store(&service, saved).await.map_err(failure)?;
    }
    let run = canary_store(&service, begin(8)).await.map_err(failure)?;
    launch_with(&service, &run.id, None, 71, |spec| {
        spec["tags"]["tour"] = json!(run.id)
    })
    .await?;
    let mut caller = session_cmds::service_caller(&service).map_err(failure)?;
    let close = units::lanes::targeting(CommandId::Close, &run.id);
    let result = canary_command(&service, &mut caller, &close, &run.steps[8])
        .await
        .map_err(failure)?;
    drop(service);
    let service = quiet(&root.0).await?;
    let rows = canary_run(&service, &mut caller, "stub")
        .await
        .map_err(failure)?;
    assert_eq!(rows[8].level, Level::Pass);
    let load = Request::Load {
        runtime: "stub".into(),
    };
    let saved = canary_store(&service, load).await.map_err(failure)?;
    assert_eq!(
        saved.steps[8].result.as_ref().ok_or("missing cleanup")?["data"],
        result
    );
    Ok(())
}

#[test]
fn doctor_canary_completion_uses_saved_operation_results_and_refuses_unknown_effects()
-> Result<(), Box<dyn std::error::Error>> {
    let mut operation = Operation {
        id: "op-fixture".into(),
        principal_key: "external:fixture".into(),
        phase: "succeeded".into(),
        outcome: "confirmed".into(),
        revision: 1,
        result: Some(
            json!({"command":"start","result":{"unit":{"session_id":"saved-session"}}}).to_string(),
        ),
        created_at: 1,
        updated_at: 1,
        policy_revision: 0,
    };
    assert_eq!(
        canary_completion(&operation).map_err(|failure| io::Error::other(failure.message))?,
        Some(json!({"unit":{"session_id":"saved-session"}}))
    );
    operation.result = Some(json!({"sent":true}).to_string());
    assert_eq!(
        canary_completion(&operation).map_err(|failure| io::Error::other(failure.message))?,
        Some(json!({"sent":true}))
    );
    operation.outcome = "unknown".into();
    let failure = canary_completion(&operation)
        .err()
        .ok_or("unknown effect accepted")?;
    assert_eq!(failure.code, "operation_outcome_unknown");
    assert_eq!(failure.details["operation_id"], "op-fixture");
    operation.outcome = "confirmed".into();
    operation.phase = "accepted".into();
    assert!(
        canary_completion(&operation)
            .map_err(|failure| io::Error::other(failure.message))?
            .is_none()
    );
    operation.phase = "failed".into();
    assert!(canary_completion(&operation).is_err());
    Ok(())
}

#[test]
fn doctor_canary_native_receipt_requires_exact_session_and_untruncated_user_event() {
    let data = json!({"session_id":"fixture-session","events":[{"kind":"user","text":"λ --literal","truncated":false}]});
    assert!(canary_received(&data, "fixture-session", "λ --literal"));
    assert!(!canary_received(&data, "other-session", "λ --literal"));
    assert!(!canary_received(&data, "fixture-session", "literal"));
    let mut truncated = data;
    truncated["events"][0]["truncated"] = json!(true);
    assert!(!canary_received(
        &truncated,
        "fixture-session",
        "λ --literal"
    ));
}

#[test]
fn failed_doctor_envelope_keeps_every_check() -> Result<(), ErrorRecord> {
    let data = Report::new(
        vec![
            Check::new("service", Level::Fail, "Service unavailable"),
            Check::new("config", Level::Pass, "Valid configuration"),
        ],
        false,
    )
    .value()?;
    let response = envelope("box-a", data.clone());
    assert_eq!(response.exit_code(), 6);
    assert_eq!(response.data, data);
    Ok(())
}

#[test]
fn unowned_worktrees_report_closed_reasons_and_skip_open_owners_and_links()
-> units::start_tests::TestResult {
    use airship_engine::units::{self as engine, Request};
    use std::fs;
    use units::start_tests::{Fixture, run, service};
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let root = Paths::worktrees_in(&service.home);
        let retained = root.join("repo/retained");
        let plain = root.join("plain-probe");
        let outside = fixture.0.join("outside");
        for tree in [&retained, &plain, &outside] {
            fs::create_dir_all(tree)?;
            fs::write(tree.join(".git"), "fixture")?;
        }
        std::os::unix::fs::symlink(&outside, root.join("link"))?;
        let owner = units::completion_tests::begin(&service, "planner", None, |spec| {
            spec["worktree"] = json!({"source":outside,"path":retained,"branch":"topic",
                "base":"main","git":"/usr/bin/false","common":outside,"common_identity":[1,2]});
        })
        .await?;
        let check = worktrees::check(&service).await.ok_or("missing warning")?;
        assert_eq!(check.level, Level::Warn);
        assert!(check.remedy.is_some());
        assert_eq!(check.detail, plain.display().to_string());
        engine::request(
            &service.writer,
            Request::Transition {
                unit: owner.id,
                operation: owner.operation_id,
                phase: "closed".into(),
                diagnostic: Some("draft-42".into()),
            },
        )
        .await?;
        let check = worktrees::check(&service)
            .await
            .ok_or("missing closed worktree")?;
        let history = units::history(&service, Some(&owner.launch_id))
            .await
            .map_err(units::start_tests::failure)?;
        assert_eq!(history[0].record["reason"], "draft-42");
        assert!(check.detail.contains("draft-42"));
        assert!(check.detail.contains(&retained.display().to_string()));
        for index in 0..40 {
            let tree = root.join(format!("extra-{index}"));
            fs::create_dir(&tree)?;
            fs::write(tree.join(".git"), "fixture")?;
        }
        let check = worktrees::check(&service)
            .await
            .ok_or("missing capped warning")?;
        assert!(check.detail.lines().count() <= 33);
        Ok(())
    })
}
