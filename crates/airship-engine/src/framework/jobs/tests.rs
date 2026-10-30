use super::*;
use crate::identity::{ManagedRoot, NativeStartIdentity, ProcessIdentity, Restrictions};
fn database() -> Result<Connection> {
    let connection = Connection::open_in_memory()?;
    connection.execute_batch(storage::SCHEMA)?;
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
