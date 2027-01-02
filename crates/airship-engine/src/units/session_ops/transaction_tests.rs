use super::*;
fn database() -> Result<(Connection, Unit)> {
    let mut connection =
        crate::storage::open_connection(":memory:", rusqlite::OpenFlags::default())?;
    connection.execute_batch(storage::SCHEMA)?;
    connection.execute_batch(crate::notifications::SCHEMA)?;
    connection.execute_batch(super::super::store::SCHEMA)?;
    connection.execute_batch(crate::delivery::store::SCHEMA)?;
    connection.execute_batch(super::super::move_hooks::SCHEMA)?;
    connection.execute(
        "INSERT INTO meta VALUES(1,2,'local','generation',0,0,0,1000,0)",
        [],
    )?;
    let spec: Spec = serde_json::from_value(
        serde_json::json!({"role":"agent","runtime":"fixture","cwd":"/fixture","tier":null,"model":null,"effort":null,"permissions":"ask","framework":"none","parent":null,"tags":{},"capabilities":[],"oneshot":false,"launch":{"unit":"fixture","cwd":"/fixture","unit_dir":"/fixture/unit","mode":"tui","model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,"session_id":"fixture-session","resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}}}),
    )?;
    let begin = Begin {
        authorization: authorization(),
        generation: "generation".into(),
        key: RequestKey::generate(1000)?,
        command: "start".into(),
        payload: serde_json::json!({}),
        name: "fixture".into(),
        spec: Some(Box::new(spec)),
        launch_id: super::super::new_launch_id()?,
        slots: 2,
        settled: None,
        dry_run: false,
    };
    super::super::store::apply(
        &mut connection,
        super::super::Request::Begin(Box::new(begin)),
        1000,
    )?;
    connection.execute("UPDATE units SET phase='live'", [])?;
    let unit = super::super::store::snapshot(&connection)?
        .units
        .into_iter()
        .next()
        .ok_or(Error::Closed)?;
    Ok((connection, unit))
}

#[test]
fn owner_changes_and_completion_reads_skip_unrelated_history() -> Result<()> {
    let (mut db, owner) = database()?;
    db.execute_batch(
        "INSERT INTO units SELECT 'retired','retired',host,spec,'past',NULL,NULL,
            'closed',NULL,1,1,2,operation_id FROM units;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10001)
         INSERT INTO units SELECT 'old-'||i,'old',host,
            json_set(spec,'$.role','lane','$.parent','retired','$.runner',
                json_object('argv',json_array(),'directory','/fixture',
                    'specification',json_object('kind','command'))),
            'launch-'||i,NULL,NULL,'closed',NULL,1,1,2,operation_id
         FROM n CROSS JOIN units WHERE id='retired';",
    )?;
    assert!(!initialize_completions(&db)?);
    db.progress_handler(10000, Some(|| true))?;
    db.execute(
        "INSERT INTO units SELECT 'current','current',host,json_set(spec,'$.parent',?1),
            'current-launch',NULL,NULL,'closed',NULL,1,1,2,operation_id
         FROM units WHERE id='old-1'",
        [&owner.id],
    )?;
    let pending = |connection: &Connection| -> Result<bool> {
        Ok(candidates::read(connection)?.pending.contains("current"))
    };
    assert!(pending(&db)?);
    let tx = db.transaction()?;
    tx.execute("UPDATE units SET closed=3 WHERE id=?1", [&owner.id])?;
    assert!(!pending(&tx)?);
    tx.execute(
        "UPDATE units SET diagnostic='moved to peer' WHERE id=?1",
        [&owner.id],
    )?;
    assert!(pending(&tx)?);
    tx.execute(
        "UPDATE units SET diagnostic='closed' WHERE id=?1",
        [&owner.id],
    )?;
    assert!(!pending(&tx)?);
    tx.rollback()?;
    assert!(pending(&db)?);
    Ok(())
}

#[test]
fn adoption_binds_runtime_identity_and_release_removes_authority() -> Result<()> {
    use crate::{
        host::{
            process::{NativeStartIdentity, ProcessIdentity},
            tmux::{Adoption, Socket},
        },
        identity::{ManagedRoot, Restrictions},
        storage::LaunchRoot,
    };
    let (mut connection, fixture) = database()?;
    let launch = super::super::new_launch_id()?;
    let mut spec = fixture.spec.clone();
    spec.socket = "foreign-fixture".into();
    spec.launch.unit = "adopted-fixture".into();
    spec.launch.session_id = None;
    let reply = super::super::store::apply(
        &mut connection,
        super::super::Request::Begin(Box::new(Begin {
            authorization: authorization(),
            generation: "generation".into(),
            key: RequestKey::generate(1000)?,
            command: "adopt".into(),
            payload: serde_json::json!({}),
            name: "adopted-fixture".into(),
            spec: Some(Box::new(spec)),
            launch_id: launch.clone(),
            slots: 2,
            settled: None,
            dry_run: false,
        })),
        1000,
    )?;
    let super::super::Reply::Accepted { unit, .. } = reply else {
        return Err(Error::Closed);
    };
    let pane_root = ProcessIdentity {
        boot_id: "fixture-boot".into(),
        pid: 41,
        start: NativeStartIdentity::LinuxTicks(1),
        uid: 1000,
    };
    let runtime = ProcessIdentity {
        pid: 42,
        ..pane_root.clone()
    };
    let adoption = Adoption {
        socket: Socket::Name("foreign-fixture".into()),
        pane: "%9".into(),
        pane_root,
        runtime: runtime.clone(),
    };
    apply(
        &mut connection,
        Request::Adopted {
            unit: unit.id.clone(),
            launch: launch.clone(),
            adoption: adoption.clone(),
        },
        1001,
    )?;
    assert!(matches!(
        apply(
            &mut connection,
            Request::Adopted {
                unit: unit.id.clone(),
                launch: launch.clone(),
                adoption
            },
            1001
        ),
        Err(Error::RevisionChanged)
    ));
    let root = LaunchRoot::from_managed(
        &ManagedRoot {
            process: runtime.clone(),
            unit_id: unit.id.clone(),
            launch_id: launch.clone(),
            restrictions: Restrictions::default(),
            known_descendants: Vec::new(),
        },
        1000,
        1001,
    );
    super::super::store::apply(
        &mut connection,
        super::super::Request::Receipt {
            launch: launch.clone(),
            pane: "%9".into(),
            root: root.clone(),
        },
        1001,
    )?;
    let binding = |runtime_pid| super::super::Request::BindSession {
        unit: unit.id.clone(),
        launch: launch.clone(),
        revision: 2,
        expected: None,
        session: "exact-fixture-session".into(),
        runtime: "fixture".into(),
        pane: "%9".into(),
        root: root.clone(),
        evidence: super::super::SessionEvidence::Adopted {
            path: "/fixture/session.json".into(),
            pane_pid: 41,
            runtime_pid,
        },
    };
    assert!(matches!(
        super::super::store::apply(&mut connection, binding(43), 1002),
        Err(Error::InvalidRequest("session_binding"))
    ));
    super::super::store::apply(&mut connection, binding(42), 1002)?;
    let roots = storage::load_launch_roots(&connection)?;
    assert!(
        roots
            .iter()
            .any(|root| root.pid == 42 && root.unit_id == unit.id)
    );
    assert!(!roots.iter().any(|root| root.pid == 41));
    let saved = super::super::store::snapshot(&connection)?
        .units
        .into_iter()
        .find(|row| row.id == unit.id)
        .ok_or(Error::Closed)?;
    assert_eq!(saved.session_id.as_deref(), Some("exact-fixture-session"));
    let mut release = mutation(&saved, Action::Release)?;
    release.command = "release".into();
    let Reply::Intent(operation) =
        apply(&mut connection, Request::Mutate(Box::new(release)), 1003)?
    else {
        return Err(Error::Closed);
    };
    apply(
        &mut connection,
        Request::Finish {
            operation,
            result: serde_json::json!({"released":"adopted-fixture"}),
        },
        1004,
    )?;
    assert!(
        !storage::load_launch_roots(&connection)?
            .iter()
            .any(|root| root.unit_id == unit.id)
    );
    assert!(state(&connection, &unit.id)?.adoption.is_none());
    Ok(())
}

fn authorization() -> Authorization {
    Authorization {
        principal_key: "external:fixture".into(),
        asker_key: "label:fixture".into(),
        policy_revision: 0,
        inspect: crate::operations::InspectionScope::External,
    }
}
fn mutation(unit: &Unit, action: Action) -> Result<Mutation> {
    Ok(Mutation {
        authorization: authorization(),
        generation: "generation".into(),
        key: RequestKey::generate(1000)?,
        command: "auto".into(),
        payload: serde_json::json!({"arguments":{"target":"fixture"}}),
        unit: Some(unit.id.clone()),
        revision: unit.revision,
        action,
        dry_run: false,
    })
}
#[test]
fn guarded_auto_checks_the_current_launch_capability_and_state() -> Result<()> {
    let (mut db, mut unit) = database()?;
    let mut change = mutation(&unit, Action::Auto(false))?;
    change.payload = serde_json::json!({"arguments":{"target":unit.id,"launch_id":unit.launch_id,
        "conversation_revision":unit.conversation_revision.to_string()}});
    let submit = |db: &mut Connection, change: &Mutation| {
        apply(db, Request::Mutate(Box::new(change.clone())), 1000)
    };
    assert!(matches!(
        submit(&mut db, &change),
        Err(Error::InvalidRequest("no_refresh_cap"))
    ));
    unit.spec.capabilities.insert("refresh".into());
    db.execute(
        "UPDATE units SET spec=?1",
        [serde_json::to_string(&unit.spec)?],
    )?;
    let mut stale = change.clone();
    stale.payload["arguments"]["launch_id"] = serde_json::json!("replaced");
    assert!(matches!(
        submit(&mut db, &stale),
        Err(Error::RevisionChanged)
    ));
    let mut identical = change.clone();
    identical.action = Action::Auto(true);
    assert!(matches!(
        submit(&mut db, &identical),
        Err(Error::InvalidRequest("auto_unchanged"))
    ));
    assert!(!state(&db, &unit.id)?.disabled);
    assert!(matches!(submit(&mut db, &change)?, Reply::Complete { .. }));
    assert!(state(&db, &unit.id)?.disabled);
    Ok(())
}

#[test]
fn guarded_refresh_rejects_cooldown_and_active_cycles() -> Result<()> {
    let (mut db, mut unit) = database()?;
    unit.spec.capabilities.insert("refresh".into());
    db.execute(
        "UPDATE units SET spec=?1",
        [serde_json::to_string(&unit.spec)?],
    )?;
    apply(
        &mut db,
        Request::Refresh(Box::new(Transition {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            expected: None,
            cycle: None,
            cooldown_until: 1001,
            ..Default::default()
        })),
        1000,
    )?;
    let submit = |db: &mut Connection, now| {
        let saved = super::super::store::snapshot(db)?.units.remove(0);
        let mut change = mutation(
            &saved,
            Action::Refresh(Cycle {
                id: "fixture".into(),
                launch: saved.launch_id.clone(),
                session: saved.session_id.clone(),
                phase: "handoff_intent".into(),
                started: now,
                operation: None,
                handoff: String::new(),
                handoff_before: None,
                ..Default::default()
            }),
        )?;
        change.command = "refresh".into();
        change.payload = serde_json::json!({"arguments":{"target":saved.id,"launch_id":saved.launch_id,
            "conversation_revision":saved.conversation_revision.to_string()}});
        apply(db, Request::Mutate(Box::new(change)), now)
    };
    assert!(matches!(
        submit(&mut db, 1000),
        Err(Error::InvalidRequest("refresh_cooling"))
    ));
    assert!(state(&db, &unit.id)?.refresh.is_none());
    assert!(matches!(submit(&mut db, 1001)?, Reply::Intent(_)));
    assert!(matches!(
        submit(&mut db, 1002),
        Err(Error::InvalidRequest("refresh_active"))
    ));
    Ok(())
}

#[test]
fn auto_replay_is_atomic_and_dry_run_changes_nothing() -> Result<()> {
    let (mut db, unit) = database()?;
    let mut change = mutation(&unit, Action::Auto(false))?;
    change.dry_run = true;
    assert!(matches!(
        apply(&mut db, Request::Mutate(Box::new(change.clone())), 1000)?,
        Reply::Validated
    ));
    assert!(!state(&db, &unit.id)?.disabled);
    assert_eq!(
        super::super::store::snapshot(&db)?.units[0].revision,
        unit.revision
    );
    change.dry_run = false;
    let first = apply(&mut db, Request::Mutate(Box::new(change.clone())), 1000)?;
    let second = apply(&mut db, Request::Mutate(Box::new(change)), 1001)?;
    let (
        Reply::Complete {
            operation: first, ..
        },
        Reply::Complete {
            operation: second, ..
        },
    ) = (first, second)
    else {
        return Err(Error::Closed);
    };
    assert_eq!(first, second);
    assert!(state(&db, &unit.id)?.disabled);
    assert_eq!(
        super::super::store::snapshot(&db)?.units[0].revision,
        unit.revision + 1
    );
    assert!(matches!(
        apply(
            &mut db,
            Request::Mutate(Box::new(mutation(&unit, Action::Auto(true))?)),
            1001
        ),
        Err(Error::RevisionChanged)
    ));
    Ok(())
}
#[test]
fn upload_claim_refuses_changed_policy_without_consuming_intent() -> Result<()> {
    let (mut db, unit) = database()?;
    let mut change = mutation(&unit, Action::Work(serde_json::json!({"upload":"fixture"})))?;
    change.command = "_upload".into();
    change.unit = None;
    let Reply::Intent(operation) = apply(&mut db, Request::Mutate(Box::new(change)), 1000)? else {
        return Err(Error::Closed);
    };
    db.execute("UPDATE meta SET policy_revision=1", [])?;
    let before = db.total_changes();
    assert!(matches!(
        apply(
            &mut db,
            Request::ClaimAtPolicy {
                operation: operation.clone(),
                policy: 0
            },
            1001
        ),
        Err(Error::RevisionChanged)
    ));
    assert_eq!(db.total_changes(), before);
    let phase: String = db.query_row(
        "SELECT phase FROM unit_session_work WHERE operation=?1",
        [&operation],
        |row| row.get(0),
    )?;
    assert_eq!(phase, "accepted");
    assert!(matches!(
        apply(
            &mut db,
            Request::ClaimAtPolicy {
                operation,
                policy: 1
            },
            1001
        ),
        Err(Error::RevisionChanged)
    ));
    assert_eq!(db.total_changes(), before);
    Ok(())
}

#[test]
fn upload_claim_at_current_policy_is_one_use() -> Result<()> {
    let (mut db, unit) = database()?;
    let payload = serde_json::json!({"upload":"fixture"});
    let mut change = mutation(&unit, Action::Work(payload.clone()))?;
    change.command = "_upload".into();
    change.unit = None;
    let Reply::Intent(operation) = apply(&mut db, Request::Mutate(Box::new(change)), 1000)? else {
        return Err(Error::Closed);
    };
    let Reply::Work(work) = apply(
        &mut db,
        Request::ClaimAtPolicy {
            operation: operation.clone(),
            policy: 0,
        },
        1001,
    )?
    else {
        return Err(Error::Closed);
    };
    assert_eq!(work, payload);
    assert!(matches!(
        apply(
            &mut db,
            Request::ClaimAtPolicy {
                operation,
                policy: 0
            },
            1001
        ),
        Err(Error::InvalidRequest("session_outcome_unknown"))
    ));
    Ok(())
}

#[test]
fn external_intent_fences_unit_and_never_replays_automatically() -> Result<()> {
    let (mut db, unit) = database()?;
    let mut spec = unit.spec.clone();
    spec.launch.unit = "renamed".into();
    let mut change = mutation(
        &unit,
        Action::Rename {
            name: "renamed".into(),
            spec: Box::new(spec),
        },
    )?;
    change.command = "rename".into();
    let Reply::Intent(operation) = apply(&mut db, Request::Mutate(Box::new(change.clone())), 1000)?
    else {
        return Err(Error::Closed);
    };
    let fenced = super::super::store::snapshot(&db)?.units[0].clone();
    assert_eq!(fenced.phase, "session_intent");
    assert!(matches!(
        apply(&mut db, Request::Mutate(Box::new(change)), 1001),
        Err(Error::InvalidRequest("session_outcome_unknown"))
    ));
    apply(
        &mut db,
        Request::Finish {
            operation,
            result: serde_json::json!({"unit":"local:renamed"}),
        },
        1001,
    )?;
    let renamed = super::super::store::snapshot(&db)?.units[0].clone();
    assert_eq!(renamed.phase, "live");
    assert_eq!(renamed.name, "renamed");
    assert_eq!(state(&db, &unit.id)?.aliases, vec!["fixture"]);
    apply(
        &mut db,
        Request::RetireAlias {
            unit: unit.id.clone(),
            alias: "fixture".into(),
            launch: unit.launch_id.clone(),
        },
        1002,
    )?;
    let mut saved = state(&db, &unit.id)?;
    assert!(saved.aliases.is_empty());
    let week = 7 * 24 * 60 * 60;
    let names = |saved: &State, at| saved.former_names(at).map(String::from).collect::<Vec<_>>();
    assert_eq!(names(&saved, 1001 + week), ["fixture"]);
    assert!(names(&saved, 1002 + week).is_empty());
    for (index, name) in ["d", "c", "b", "a"].into_iter().enumerate() {
        saved.remember_name(name, "renamed", 1002 + index as u64);
    }
    assert_eq!(names(&saved, 1005), ["a", "b", "c", "d"]);
    Ok(())
}
fn retitle(unit: &Unit, title: Option<&str>, fence: crate::titles::Fence) -> Result<Request> {
    let title = title.map(String::from);
    let mut change = mutation(unit, Action::Title { title, fence })?;
    change.command = "title".into();
    Ok(Request::Mutate(Box::new(change)))
}
fn shown(db: &Connection, unit: &str) -> Result<Value> {
    crate::titles::read(db, unit, &crate::titles::key(db, unit)?)
}
fn count(db: &Connection, table: &str) -> Result<i64> {
    let sql = format!("SELECT count(*) FROM {table}");
    Ok(db.query_row(&sql, [], |row| row.get(0))?)
}
#[test]
fn title_changes_mid_turn_without_moving_the_unit_revision() -> Result<()> {
    use crate::titles::Fence;
    let (mut db, unit) = database()?;
    let mut spec = unit.spec.clone();
    spec.launch.unit = "renamed".into();
    let mut rename = mutation(
        &unit,
        Action::Rename {
            name: "renamed".into(),
            spec: Box::new(spec),
        },
    )?;
    rename.command = "rename".into();
    let Reply::Intent(intent) = apply(&mut db, Request::Mutate(Box::new(rename)), 1000)? else {
        return Err(Error::Closed);
    };
    let busy = super::super::store::snapshot(&db)?.units[0].clone();
    assert_eq!(busy.phase, "session_intent");
    assert_ne!(busy.revision, unit.revision);
    let events = count(&db, "events")?;
    let request = retitle(&unit, Some("Chosen title"), Fence::default())?;
    let Reply::Complete { result, .. } = apply(&mut db, request.clone(), 1000)? else {
        return Err(Error::Closed);
    };
    assert_eq!(result["unit"]["title"], "Chosen title");
    assert_eq!(result["unit"]["title_source"], "manual");
    assert!(matches!(
        apply(&mut db, request, 1001)?,
        Reply::Complete { .. }
    ));
    assert_eq!(count(&db, "events")?, events + 1);
    assert_eq!(
        db.query_row(
            "SELECT kind||':'||entity_id FROM events ORDER BY rowid DESC LIMIT 1",
            [],
            |row| row.get::<_, String>(0)
        )?,
        format!("unit.title_changed:{}", unit.id)
    );
    assert_eq!(
        super::super::store::snapshot(&db)?.units[0].revision,
        busy.revision
    );
    let result = serde_json::json!({"unit":"local:renamed"});
    apply(
        &mut db,
        Request::Finish {
            operation: intent,
            result,
        },
        1001,
    )?;
    assert_eq!(super::super::store::snapshot(&db)?.units[0].phase, "live");
    crate::titles::input(&db, &unit.id, "Fix search results")?;
    crate::titles::observe(&db, &unit.id, &[], Some("Native name"), 1002)?;
    assert_eq!(shown(&db, &unit.id)?["title"], "Chosen title");
    apply(&mut db, retitle(&unit, None, Fence::default())?, 1003)?;
    assert_eq!(shown(&db, &unit.id)?["title"], "Native name");
    Ok(())
}
#[test]
fn title_fence_follows_the_conversation() -> Result<()> {
    use crate::titles::Fence;
    let (mut db, unit) = database()?;
    let launch = Some(unit.launch_id.clone());
    let fence = |launch: &Option<String>, conversation, session: Option<&str>| Fence {
        launch: launch.clone(),
        conversation,
        session: session.map(String::from),
    };
    let operations = count(&db, "operations")?;
    for stale in [
        fence(&Some("earlier-launch".into()), Some(0), None),
        fence(&launch, Some(1), None),
        fence(&launch, Some(0), Some("replaced-session")),
        fence(&None, None, Some("")),
    ] {
        assert!(matches!(
            apply(&mut db, retitle(&unit, Some("Stale title"), stale)?, 1000),
            Err(Error::InvalidRequest("conversation_changed"))
        ));
    }
    let seen = fence(&launch, Some(0), Some("fixture-session"));
    let Request::Mutate(mut dry) = retitle(&unit, Some("Planned title"), seen.clone())? else {
        return Err(Error::Closed);
    };
    dry.dry_run = true;
    assert!(matches!(
        apply(&mut db, Request::Mutate(dry), 1000)?,
        Reply::Validated
    ));
    assert!(shown(&db, &unit.id)?["title"].is_null());
    assert_eq!(count(&db, "operations")?, operations);
    apply(&mut db, retitle(&unit, Some("Bound title"), seen)?, 1000)?;
    let unbound = fence(&launch, Some(0), Some(""));
    apply(&mut db, retitle(&unit, Some("Named early"), unbound)?, 1001)?;
    assert_eq!(shown(&db, &unit.id)?["title"], "Named early");
    Ok(())
}
#[test]
fn first_prompt_titles_a_thread_inside_its_launch_transaction() -> Result<()> {
    let (mut db, fixture) = database()?;
    let mut spec = fixture.spec.clone();
    spec.launch.unit = "prompted".into();
    spec.launch.session_id = None;
    spec.launch.prompt = Some("Please add keyboard shortcuts for switching threads".into());
    let mut begin = Begin {
        authorization: authorization(),
        generation: "generation".into(),
        key: RequestKey::generate(1000)?,
        command: "start".into(),
        payload: serde_json::json!({}),
        name: "prompted".into(),
        spec: Some(Box::new(spec)),
        launch_id: super::super::new_launch_id()?,
        slots: 3,
        settled: None,
        dry_run: true,
    };
    let start = |db: &mut Connection, begin: &Begin| {
        let request = super::super::Request::Begin(Box::new(begin.clone()));
        super::super::store::apply(db, request, 1000)
    };
    start(&mut db, &begin)?;
    begin.dry_run = false;
    let mut greeting = begin.clone();
    greeting.key = RequestKey::generate(1000)?;
    greeting.launch_id = super::super::new_launch_id()?;
    greeting.name = "greeting".into();
    if let Some(spec) = greeting.spec.as_mut() {
        spec.launch.unit = "greeting".into();
        spec.launch.prompt = Some("Fix this".into());
    }
    start(&mut db, &greeting)?;
    assert_eq!(count(&db, "conversation_titles")?, 0);
    let super::super::Reply::Accepted { unit, .. } = start(&mut db, &begin)? else {
        return Err(Error::Closed);
    };
    let title = shown(&db, &unit.id)?;
    assert_eq!(title["title"], "Keyboard shortcuts for switching threads");
    assert_eq!(title["title_source"], "local");
    let fence = crate::titles::Fence::default();
    apply(&mut db, retitle(&unit, Some("Chosen title"), fence)?, 1001)?;
    crate::titles::input(&db, &unit.id, "Explain the retry policy")?;
    assert_eq!(shown(&db, &unit.id)?["title"], "Chosen title");
    Ok(())
}
