use super::*;
use crate::identity::{ManagedRoot, NativeStartIdentity, ProcessIdentity, Restrictions};
fn database() -> Result<Connection> {
    let connection = crate::storage::open_connection(":memory:", rusqlite::OpenFlags::default())?;
    connection.execute_batch(storage::SCHEMA)?;
    connection.execute_batch(crate::notifications::SCHEMA)?;
    connection.execute_batch(crate::units::store::SCHEMA)?;
    connection.execute_batch(SCHEMA)?;
    connection.execute(
        "INSERT INTO meta VALUES(1,2,'local','generation',0,0,0,1000,7)",
        [],
    )?;
    Ok(connection)
}
fn intent(id: &str, hook: &str) -> Intent {
    Intent {
        id: id.into(),
        framework: "fixture@1".into(),
        hook: hook.into(),
        hook_id: "fixture".into(),
        scope: CallbackScope {
            framework_label: "fixture".into(),
            served: None,
        },
        policy_revision: 7,
        deadline: 1060,
    }
}
fn root() -> LaunchRoot {
    LaunchRoot::from_managed(
        &ManagedRoot {
            process: ProcessIdentity {
                boot_id: "fixture-boot".into(),
                pid: 120,
                start: NativeStartIdentity::LinuxTicks(100),
                uid: 501,
            },
            unit_id: "fixture".into(),
            launch_id: "fixture-job".into(),
            restrictions: Restrictions::default(),
            known_descendants: vec![],
        },
        20,
        1000,
    )
}
#[test]
fn completion_commits_state_event_and_revocation_and_failure_keeps_cache() -> Result<()> {
    let mut connection = database()?;
    for (index, response, failure) in [
        (
            "first",
            Some(serde_json::json!({"result":{"cached":true},"state":{"token":1}})),
            None,
        ),
        ("second", None, Some("framework_hook_failed".into())),
    ] {
        apply(
            &mut connection,
            Request::Begin(intent(index, "status.collect")),
            1000,
        )?;
        apply(
            &mut connection,
            Request::Bind {
                job: index.into(),
                root: root(),
            },
            1001,
        )?;
        let Reply::Roots(roots) = apply(&mut connection, Request::Roots, 1001)? else {
            return Err(Error::Closed);
        };
        assert!(roots.iter().any(|root| root.job_id == index && root.active));
        apply(
            &mut connection,
            Request::Complete {
                job: index.into(),
                response,
                failure,
                logs: vec!["[framework output redacted]".into()],
            },
            1002,
        )?;
        let Reply::Roots(roots) = apply(&mut connection, Request::Roots, 1002)? else {
            return Err(Error::Closed);
        };
        assert!(roots.iter().all(|root| !root.active));
    }
    let Reply::Cached {
        state,
        result,
        updated_at,
        failure,
    } = apply(
        &mut connection,
        Request::Cached {
            framework: "fixture@1".into(),
            hook: "status.collect".into(),
            hook_id: "fixture".into(),
        },
        1003,
    )?
    else {
        return Err(Error::Closed);
    };
    assert_eq!(state, serde_json::json!({"token":1}));
    assert_eq!(result, serde_json::json!({"cached":true}));
    assert_eq!(updated_at, 1002);
    assert_eq!(failure.as_deref(), Some("framework_hook_failed"));
    assert_eq!(
        connection.query_row("SELECT count(*) FROM events", [], |row| row
            .get::<_, i64>(0))?,
        6
    );
    Ok(())
}
#[test]
fn recovery_never_replays_and_policy_changes_fence_release_and_state() -> Result<()> {
    let mut connection = database()?;
    apply(
        &mut connection,
        Request::Begin(intent("old", "role.resolve")),
        1000,
    )?;
    connection.execute("UPDATE meta SET policy_revision=8", [])?;
    assert!(matches!(
        apply(
            &mut connection,
            Request::Bind {
                job: "old".into(),
                root: root()
            },
            1001
        ),
        Err(Error::RevisionChanged)
    ));
    assert!(matches!(
        apply(
            &mut connection,
            Request::Begin(intent("stale", "role.resolve")),
            1001
        ),
        Err(Error::RevisionChanged)
    ));
    apply(&mut connection, Request::Recover, 1002)?;
    assert!(
        apply(
            &mut connection,
            Request::Begin(intent("old", "role.resolve")),
            1003
        )
        .is_err()
    );
    assert_eq!(
        connection.query_row(
            "SELECT phase FROM framework_jobs WHERE id='old'",
            [],
            |row| row.get::<_, String>(0)
        )?,
        "unknown"
    );
    let mut fresh = intent("fresh", "tick.check");
    fresh.policy_revision = 8;
    apply(&mut connection, Request::Begin(fresh), 1003)?;
    apply(
        &mut connection,
        Request::Bind {
            job: "fresh".into(),
            root: root(),
        },
        1003,
    )?;
    connection.execute("UPDATE meta SET policy_revision=9", [])?;
    apply(
        &mut connection,
        Request::Complete {
            job: "fresh".into(),
            response: Some(serde_json::json!({"state":{"stale":true}})),
            failure: None,
            logs: vec![],
        },
        1004,
    )?;
    assert_eq!(
        connection.query_row(
            "SELECT state FROM framework_state WHERE hook='tick.check'",
            [],
            |row| row.get::<_, String>(0)
        )?,
        "{}"
    );
    assert_eq!(
        connection.query_row(
            "SELECT failure FROM framework_state WHERE hook='tick.check'",
            [],
            |row| row.get::<_, String>(0)
        )?,
        "policy_changed"
    );
    Ok(())
}

#[test]
fn admission_rejects_expired_keys_and_helper_decisions_cannot_reattribute() -> Result<()> {
    use crate::{
        decisions::Asker,
        operations::{Authorization, InspectionScope, RequestKey},
    };
    let mut connection = database()?;
    let auth = Authorization {
        principal_key: "helper:fixture".into(),
        asker_key: "label:fixture".into(),
        policy_revision: 7,
        inspect: InspectionScope::Unverified,
    };
    assert!(matches!(
        apply(
            &mut connection,
            Request::Admission {
                authorization: auth.clone(),
                generation: "generation".into(),
                key: RequestKey::generate(1000)?
            },
            100000
        ),
        Err(Error::IdempotencyConflict("key_expired"))
    ));
    apply(
        &mut connection,
        Request::Begin(intent("fixture", "role.resolve")),
        1000,
    )?;
    apply(
        &mut connection,
        Request::Bind {
            job: "fixture".into(),
            root: root(),
        },
        1001,
    )?;
    let asker = Asker::External {
        label: "fixture".into(),
        caller_host: "local".into(),
        via_unit: None,
    };
    check_decision(&connection, &auth, &asker, 1001)?;
    assert!(
        check_decision(
            &connection,
            &auth,
            &Asker::Unit {
                unit: "forged".into()
            },
            1001
        )
        .is_err()
    );
    assert!(
        check_decision(
            &connection,
            &auth,
            &Asker::External {
                label: "forged".into(),
                caller_host: "local".into(),
                via_unit: None
            },
            1001
        )
        .is_err()
    );
    apply(
        &mut connection,
        Request::Complete {
            job: "fixture".into(),
            response: None,
            failure: Some("framework_hook_failed".into()),
            logs: vec![],
        },
        1002,
    )?;
    assert!(check_decision(&connection, &auth, &asker, 1003).is_err());
    Ok(())
}

#[test]
fn served_helper_ask_requires_current_inbox_and_ask_capabilities() -> Result<()> {
    use crate::{
        decisions::Asker,
        identity::ServedUnit,
        operations::{Authorization, InspectionScope},
    };
    let mut connection = database()?;
    let mut spec: crate::units::Spec = serde_json::from_value(serde_json::json!({
        "role":"orchestrator","runtime":"fixture","cwd":"/fixture","tier":null,
        "model":null,"effort":null,"permissions":"ask","framework":"fixture",
        "parent":null,"tags":{},"capabilities":["ask","inbox"],"oneshot":false,
        "launch":{"unit":"served","cwd":"/fixture","unit_dir":"/fixture/unit","mode":"tui",
            "model":null,"effort":null,"permission":"ask","allow":[],"brief":null,
            "prompt":null,"session_id":"fixture-session","resume_id":null,"skills_dir":null,
            "extra_dirs":[],"env":{}}
    }))?;
    connection.execute("INSERT INTO units VALUES('served','served','local',?1,'launch',NULL,NULL,'running',NULL,1,1000,NULL,'operation')",[serde_json::to_string(&spec)?])?;
    let mut intent = intent("served-job", "role.resolve");
    intent.scope.served = Some(ServedUnit {
        origin_host: None,
        unit_id: "served".into(),
        launch_id: "launch".into(),
        parent: None,
    });
    apply(&mut connection, Request::Begin(intent), 1000)?;
    let mut root = root();
    root.capabilities = Some(["ask".into(), "inbox".into()].into());
    apply(
        &mut connection,
        Request::Bind {
            job: "served-job".into(),
            root: root.clone(),
        },
        1001,
    )?;
    let authorization = Authorization {
        principal_key: "helper:served-job".into(),
        asker_key: "unit:served".into(),
        policy_revision: 7,
        inspect: InspectionScope::Unverified,
    };
    let asker = Asker::Unit {
        unit: "served".into(),
    };
    check_decision(&connection, &authorization, &asker, 1001)?;
    for (oneshot, capabilities) in [
        (false, ["ask"].as_slice()),
        (false, ["inbox"].as_slice()),
        (true, ["ask", "inbox"].as_slice()),
        (false, ["ask", "inbox"].as_slice()),
    ] {
        spec.oneshot = oneshot;
        spec.capabilities = capabilities.iter().map(|cap| String::from(*cap)).collect();
        connection.execute(
            "UPDATE units SET spec=?1 WHERE id='served'",
            [serde_json::to_string(&spec)?],
        )?;
        assert_eq!(
            check_decision(&connection, &authorization, &asker, 1002).is_ok(),
            !oneshot && capabilities.contains(&"ask") && capabilities.contains(&"inbox")
        );
    }
    root.capabilities = Some(["ask".into()].into());
    connection.execute(
        "UPDATE framework_jobs SET root=?1 WHERE id='served-job'",
        [serde_json::to_string(&root)?],
    )?;
    assert!(check_decision(&connection, &authorization, &asker, 1003).is_err());
    Ok(())
}

#[test]
fn due_uses_attempt_time_even_when_a_check_fails() -> Result<()> {
    let mut connection = database()?;
    let due = || Request::Due {
        framework: "fixture@1".into(),
        hook: "tick.check".into(),
        hook_id: "fixture".into(),
        interval: 60,
    };
    assert!(matches!(
        apply(&mut connection, due(), 1000)?,
        Reply::Due(true)
    ));
    apply(
        &mut connection,
        Request::Begin(intent("check-attempt", "tick.check")),
        1000,
    )?;
    apply(
        &mut connection,
        Request::Complete {
            job: "check-attempt".into(),
            response: None,
            failure: Some("fixture_failure".into()),
            logs: vec![],
        },
        1001,
    )?;
    assert!(matches!(
        apply(&mut connection, due(), 1059)?,
        Reply::Due(false)
    ));
    assert!(matches!(
        apply(&mut connection, due(), 1060)?,
        Reply::Due(true)
    ));
    Ok(())
}

#[test]
fn remote_served_resolver_keeps_origin_and_cannot_gain_local_write_authority() -> Result<()> {
    let mut connection = database()?;
    let mut intent = intent("remote-resolver", "role.resolve");
    intent.scope.served = Some(crate::identity::ServedUnit {
        origin_host: Some("origin".into()),
        unit_id: "remote-unit".into(),
        launch_id: "remote-launch".into(),
        parent: Some("ancestor".into()),
    });
    apply(&mut connection, Request::Begin(intent.clone()), 1000)?;
    apply(
        &mut connection,
        Request::Bind {
            job: intent.id.clone(),
            root: root(),
        },
        1000,
    )?;
    let Reply::Roots(roots) = apply(&mut connection, Request::Roots, 1000)? else {
        return Err(Error::Closed);
    };
    assert_eq!(roots.len(), 1);
    assert!(roots[0].active);
    assert!(roots[0].restrictions.read_only);
    assert_eq!(roots[0].scope, intent.scope);
    let authorization = crate::operations::Authorization {
        principal_key: "helper:remote-resolver".into(),
        asker_key: "unit:remote-unit".into(),
        inspect: crate::operations::InspectionScope::Unverified,
        policy_revision: 7,
    };
    assert!(
        check_decision(
            &connection,
            &authorization,
            &crate::decisions::Asker::Unit {
                unit: "remote-unit".into()
            },
            1000
        )
        .is_err()
    );
    let mut local = intent.scope;
    if let Some(served) = &mut local.served {
        served.origin_host = Some("local".into());
    }
    assert!(check_scope(&connection, &local).is_err());
    Ok(())
}

fn finish(connection: &mut Connection, cache: &mut RootCache, id: &str, now: u64) -> Result<()> {
    cache.apply(
        connection,
        Request::Begin(intent(id, "status.collect")),
        now,
    )?;
    cache.apply(
        connection,
        Request::Bind {
            job: id.into(),
            root: root(),
        },
        now,
    )?;
    cache.apply(
        connection,
        Request::Complete {
            job: id.into(),
            response: None,
            failure: None,
            logs: vec![],
        },
        now,
    )?;
    Ok(())
}

#[test]
fn settled_roots_are_decoded_once_and_running_roots_are_never_cached() -> Result<()> {
    let mut connection = database()?;
    let mut cache = RootCache::default();
    finish(&mut connection, &mut cache, "first", 1000)?;
    let Reply::Roots(first) = cache.apply(&mut connection, Request::Roots, 1001)? else {
        return Err(Error::Closed);
    };
    let Reply::Roots(second) = cache.apply(&mut connection, Request::Roots, 5000)? else {
        return Err(Error::Closed);
    };
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(cache.hits, 1);
    assert!(first.iter().all(|root| !root.active));

    cache.apply(
        &mut connection,
        Request::Begin(intent("second", "status.collect")),
        1002,
    )?;
    cache.apply(
        &mut connection,
        Request::Bind {
            job: "second".into(),
            root: root(),
        },
        1002,
    )?;
    let Reply::Roots(running) = cache.apply(&mut connection, Request::Roots, 1003)? else {
        return Err(Error::Closed);
    };
    assert!(running.iter().any(|root| root.active));
    let Reply::Roots(expired) = cache.apply(&mut connection, Request::Roots, 1061)? else {
        return Err(Error::Closed);
    };
    assert!(expired.iter().all(|root| !root.active));
    assert_eq!(cache.hits, 1);

    cache.apply(
        &mut connection,
        Request::Complete {
            job: "second".into(),
            response: None,
            failure: None,
            logs: vec![],
        },
        1004,
    )?;
    let Reply::Roots(settled) = cache.apply(&mut connection, Request::Roots, 1005)? else {
        return Err(Error::Closed);
    };
    assert_eq!(settled.len(), 2);
    assert!(settled.iter().all(|root| !root.active));
    cache.apply(&mut connection, Request::Roots, 1006)?;
    assert_eq!(cache.hits, 2);
    Ok(())
}

fn count(connection: &Connection, table: &str) -> Result<u64> {
    Ok(
        connection.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            unsigned(row, 0)
        })?,
    )
}

#[test]
fn finished_jobs_are_pruned_so_new_hooks_keep_starting() -> Result<()> {
    let mut connection = database()?;
    let mut cache = RootCache::default();
    connection.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10000) INSERT INTO framework_jobs SELECT 'old-'||i,'fixture@1','tick.check','fixture','{\"framework_label\":\"fixture\",\"served\":null}','completed',?1,7,900,i/100,i/100 FROM n",
        [serde_json::to_string(&root())?],
    )?;
    connection.execute(
        "INSERT INTO framework_logs SELECT id,'[]' FROM framework_jobs",
        [],
    )?;
    finish(&mut connection, &mut cache, "fresh", 1000)?;
    assert_eq!(count(&connection, "framework_jobs")?, RETAINED_JOBS + 1);
    assert_eq!(count(&connection, "framework_logs")?, RETAINED_JOBS + 1);
    cache.apply(&mut connection, Request::Recover, 1001)?;
    assert_eq!(count(&connection, "framework_jobs")?, RETAINED_JOBS);
    let kept: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM framework_jobs WHERE id='fresh') AND EXISTS(SELECT 1 FROM framework_jobs WHERE id='old-10000') AND NOT EXISTS(SELECT 1 FROM framework_jobs WHERE id='old-1')",
        [],
        |row| row.get(0),
    )?;
    assert!(kept);
    let Reply::Roots(roots) = cache.apply(&mut connection, Request::Roots, 1002)? else {
        return Err(Error::Closed);
    };
    assert_eq!(roots.len() as u64, RETAINED_JOBS);
    Ok(())
}

#[test]
fn a_running_hook_admits_no_second_run_until_it_completes() -> Result<()> {
    let mut connection = database()?;
    let begin = |connection: &mut Connection, id: &str| {
        apply(connection, Request::Begin(intent(id, "role.resolve")), 1000)
    };
    connection.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<512)
         INSERT INTO framework_jobs SELECT 'past-'||i,'fixture','hook',i,'{}','finished',NULL,7,1,1,1 FROM n;",
    )?;
    connection.progress_handler(1500, Some(|| true))?;
    begin(&mut connection, "first")?;
    assert!(matches!(
        begin(&mut connection, "second"),
        Err(Error::StoreBusy)
    ));
    assert_eq!(active_jobs(&connection)?, ["first"]);
    connection.progress_handler(0, None::<fn() -> bool>)?;
    apply(
        &mut connection,
        Request::Complete {
            job: "first".into(),
            response: Some(serde_json::json!({"result":{},"state":{"token":1}})),
            failure: None,
            logs: vec![],
        },
        1001,
    )?;
    let Reply::Cached { state, .. } = begin(&mut connection, "second")? else {
        return Err(Error::Closed);
    };
    assert_eq!(state, serde_json::json!({"token":1}));
    Ok(())
}
