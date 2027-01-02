use super::*;
use crate::runtimes::TranscriptEvent;
use crate::storage;
fn database() -> Result<Connection> {
    let db = storage::open_connection(":memory:", rusqlite::OpenFlags::default())?;
    db.execute_batch(storage::SCHEMA)?;
    db.execute_batch(crate::units::store::SCHEMA)?;
    db.execute_batch(crate::units::move_hooks::SCHEMA)?;
    db.execute_batch(crate::delivery::store::SCHEMA)?;
    db.execute_batch(SCHEMA)?;
    db.execute_batch(crate::sessions::SCHEMA)?;
    db.execute_batch(crate::notifications::SCHEMA)?;
    db.execute(
        "INSERT INTO meta VALUES(1,2,'local','generation',0,0,0,1000,0)",
        [],
    )?;
    db.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES('generation','operation','request',1000,'external:fixture','hash',x'7b7d','start','succeeded','confirmed',1,1000,1000,0)",[])?;
    db.execute("INSERT INTO units VALUES('unit','fixture','local','{}','launch','session','%1','live',NULL,2,1000,NULL,'operation')",[])?;
    db.execute("INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at) VALUES('launch','operation','unit','released',1000)",[])?;
    Ok(db)
}
#[test]
fn hook_updates_keep_the_turn_until_a_new_submission_or_idle() -> Result<()> {
    let mut db = database()?;
    let mut observe = |revision, activity, submitted| -> Result<Value> {
        let mut request = commit(revision, "tool");
        if let Request::Commit { projection, .. } = &mut request {
            projection.data = json!({"submitted_at":submitted,"observation":{"activity":activity,"since":1000+revision}});
        }
        apply(&mut db, request, 1000 + revision)?;
        Ok(read(&db, "unit")?.ok_or(Error::NotFound)?.data["turn_id"].clone())
    };
    let first = observe(0, "working", 1)?;
    assert!(first.is_string());
    assert_eq!(observe(1, "working", 1)?, first);
    let second = observe(2, "working", 2)?;
    assert_ne!(second, first);
    assert!(observe(3, "idle", 2)?.is_null());
    assert_ne!(observe(4, "working", 2)?, second);
    Ok(())
}
#[test]
fn an_open_dialog_keeps_its_start_until_it_changes_or_closes() -> Result<()> {
    let mut db = database()?;
    let mut revision = 0;
    let mut observe = |now: u64, blocked: Value| -> Result<(bool, Value)> {
        let mut request = commit(revision, "tool");
        if let Request::Commit { projection, .. } = &mut request {
            projection.data =
                json!({"complete":true,"observation":{"activity":"needs_you","blocked":blocked}});
        }
        let Reply::Committed {
            revision: next,
            changed,
        } = apply(&mut db, request, now)?
        else {
            return Err(Error::NotFound);
        };
        revision = next;
        let saved = read(&db, "unit")?.ok_or(Error::NotFound)?;
        Ok((
            changed,
            saved.data["observation"]["blocked"]["since"].clone(),
        ))
    };
    let dialog = |kind: &str, fingerprint: &str, text: &str, since: u64| json!({"kind":kind,"fingerprint":fingerprint,"text":text,"options":[],"since":since,"source":"screen"});
    assert_eq!(
        observe(1000, dialog("trust", "a", "one", 1000))?,
        (true, json!(1000))
    );
    for (now, blocked, expected) in [
        (1001, dialog("trust", "a", "one", 1001), (false, 1000)),
        (1002, dialog("trust", "a", "one cut", 1002), (true, 1000)),
        (1003, dialog("trust", "b", "one", 1003), (true, 1003)),
        (1004, dialog("question", "b", "one", 1004), (true, 1004)),
        (1005, dialog("question", "", "one", 1005), (true, 1005)),
        (1006, dialog("question", "", "one", 1006), (false, 1005)),
        (1007, dialog("question", "", "two", 1007), (true, 1007)),
    ] {
        assert_eq!(observe(now, blocked)?, (expected.0, json!(expected.1)));
    }
    assert_eq!(observe(1008, Value::Null)?, (true, Value::Null));
    assert_eq!(
        observe(1009, dialog("question", "", "two", 1009))?,
        (true, json!(1009))
    );
    Ok(())
}
#[test]
fn first_input_projection_cannot_reopen_consumed_launch() -> Result<()> {
    let mut connection = database()?;
    crate::units::conversation::record_input(&connection, "launch")?;
    let mut observed = commit(0, "unused");
    if let Request::Commit {
        projection,
        events,
        retain,
        ..
    } = &mut observed
    {
        projection.data["complete"] = json!(false);
        projection.data["first_input_ready"] = json!(true);
        events.clear();
        *retain = None;
    }
    apply(&mut connection, observed, 1000)?;
    assert_eq!(
        read(&connection, "unit")?.ok_or(Error::NotFound)?.data["first_input_ready"],
        false
    );
    Ok(())
}

#[test]
fn bound_header_requires_complete_source_observation() -> Result<()> {
    for (complete, source, continuation, expected) in [
        (false, true, false, false),
        (true, false, false, false),
        (true, true, true, false),
        (true, true, false, true),
    ] {
        let mut connection = database()?;
        crate::units::conversation::initialize(&connection, "launch", 0, None)?;
        crate::units::conversation::record_source(&connection, "launch")?;
        let mut observed = commit(0, "unused");
        if let Request::Commit {
            projection,
            events,
            retain,
            ..
        } = &mut observed
        {
            *retain = None;
            projection.data = json!({"complete":complete,"continuation":continuation,"first_input_ready":true,"observation":{"transcript":source.then_some("/fixture/native.jsonl")}});
            events.clear();
        }
        apply(&mut connection, observed, 1000)?;
        assert_eq!(
            read(&connection, "unit")?.ok_or(Error::NotFound)?.data["first_input_ready"],
            expected
        );
    }
    Ok(())
}

#[test]
fn observed_conversation_survives_transcript_reset_and_event_retention() -> Result<()> {
    let mut connection = database()?;
    let mut observed = commit(0, "manual user input");
    if let Request::Commit { events, .. } = &mut observed {
        events[0].kind = "user".into();
    }
    apply(&mut connection, observed, 1000)?;
    connection.execute("DELETE FROM events", [])?;
    let mut missing = commit(1, "unused");
    if let Request::Commit {
        projection,
        events,
        retain,
        reset,
    } = &mut missing
    {
        projection.data["complete"] = json!(false);
        projection.data["first_input_ready"] = json!(true);
        events.clear();
        *retain = Some(Vec::new());
        *reset = true;
    }
    apply(&mut connection, missing, 1001)?;
    let retained: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM unit_conversation_transcripts WHERE launch='launch') AND EXISTS(SELECT 1 FROM unit_conversation_inputs WHERE launch='launch')", [], |row| row.get(0))?;
    assert!(retained);
    assert_eq!(
        read(&connection, "unit")?.ok_or(Error::NotFound)?.data["first_input_ready"],
        false
    );
    Ok(())
}
#[test]
fn identical_commit_proofs_survive_retention_and_reject_changed_fences() -> Result<()> {
    let mut connection = database()?;
    let mut cache = CommitCache::default();
    assert!(matches!(
        cache.apply(&mut connection, commit(0, "same"), 1000)?,
        Reply::Committed {
            revision: 1,
            changed: true
        }
    ));
    assert!(matches!(
        cache.apply(&mut connection, commit(1, "same"), 1001)?,
        Reply::Committed {
            revision: 1,
            changed: false
        }
    ));
    let before = connection.total_changes();
    assert!(matches!(
        cache.apply(&mut connection, commit(1, "same"), 1002)?,
        Reply::Committed {
            revision: 1,
            changed: false
        }
    ));
    assert_eq!(cache.hits, 1);
    assert_eq!(connection.total_changes(), before);
    let mut notification = commit(1, "same");
    if let Request::Commit { projection, .. } = &mut notification {
        projection.data["notification_event"] = Value::Null;
    }
    assert!(matches!(
        cache.apply(&mut connection, notification, 1002)?,
        Reply::Committed { changed: false, .. }
    ));
    assert_eq!(cache.hits, 1);
    connection.execute("UPDATE meta SET clock_floor=1003 WHERE singleton=1", [])?;
    connection.execute("DELETE FROM events", [])?;
    cache.maintenance(before, connection.total_changes());
    assert!(matches!(
        cache.apply(&mut connection, commit(1, "same"), 1003)?,
        Reply::Committed {
            revision: 1,
            changed: false
        }
    ));
    assert_eq!(cache.hits, 2);
    assert!(matches!(
        cache.apply(&mut connection, commit(1, "changed"), 1004)?,
        Reply::Committed {
            revision: 2,
            changed: true
        }
    ));
    assert!(matches!(
        cache.apply(&mut connection, commit(1, "same"), 1005),
        Err(Error::RevisionChanged)
    ));
    connection.execute("UPDATE units SET revision=3 WHERE id='unit'", [])?;
    assert!(matches!(
        cache.apply(&mut connection, commit(2, "changed"), 1006),
        Err(Error::RevisionChanged)
    ));
    assert_eq!(cache.hits, 2);
    Ok(())
}

#[test]
fn policy_presence_tracks_new_and_removed_work() -> Result<()> {
    let mut connection = database()?;
    let presence = || Request::Policy(super::super::policy::Request::Presence);
    assert!(matches!(
        apply(&mut connection, presence(), 1000)?,
        Reply::Policy(super::super::policy::Reply::Presence(false))
    ));
    connection.execute(
        "INSERT INTO runtime_pending_policy(unit,payload) VALUES('unit','{}')",
        [],
    )?;
    assert!(matches!(
        apply(&mut connection, presence(), 1000)?,
        Reply::Policy(super::super::policy::Reply::Presence(true))
    ));
    connection.execute("DELETE FROM runtime_pending_policy WHERE unit='unit'", [])?;
    assert!(matches!(
        apply(&mut connection, presence(), 1000)?,
        Reply::Policy(super::super::policy::Reply::Presence(false))
    ));
    Ok(())
}

fn commit(revision: u64, text: &str) -> Request {
    Request::Commit {
        projection: Box::new(Projection {
            fence: Fence {
                unit: "unit".into(),
                launch: "launch".into(),
                session: Some("session".into()),
                unit_revision: 2,
                revision,
            },
            runtime: "fixture".into(),
            data: json!({"complete":true}),
        }),
        events: vec![TranscriptEvent {
            id: "event".into(),
            ts: 1.0,
            kind: "assistant".into(),
            text: text.into(),
            truncated: false,
            model: None,
            tool: None,
            attachments: None,
        }],
        retain: Some(vec!["event".into()]),
        reset: false,
    }
}
#[test]
fn replay_is_idempotent_and_rewrite_is_atomic() -> Result<()> {
    let mut db = database()?;
    assert!(matches!(
        apply(&mut db, commit(0, "original"), 1000)?,
        Reply::Committed {
            revision: 1,
            changed: true
        }
    ));
    let count: i64 = db.query_row("SELECT count(*) FROM events", [], |row| row.get(0))?;
    let changes = db.total_changes();
    assert!(matches!(
        apply(&mut db, commit(1, "original"), 1001)?,
        Reply::Committed {
            revision: 1,
            changed: false
        }
    ));
    assert_eq!(db.total_changes(), changes);
    assert_eq!(
        db.query_row("SELECT count(*) FROM events", [], |row| row
            .get::<_, i64>(0))?,
        count
    );
    assert!(matches!(
        apply(&mut db, commit(1, "rewritten"), 1002)?,
        Reply::Committed {
            revision: 2,
            changed: true
        }
    ));
    let Reply::Events(events) = apply(
        &mut db,
        Request::Events {
            unit: "unit".into(),
            launch: "launch".into(),
        },
        1003,
    )?
    else {
        return Err(Error::Closed);
    };
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["text"], "rewritten");
    Ok(())
}
#[test]
fn equal_timestamps_preserve_source_order_across_reconciliation() -> Result<()> {
    let mut db = database()?;
    let mut request = commit(0, "first");
    if let Request::Commit { events, retain, .. } = &mut request {
        events[0].id = "z-first".into();
        let mut second = events[0].clone();
        second.id = "a-second".into();
        second.text = "second".into();
        events.push(second);
        *retain = Some(vec!["z-first".into(), "a-second".into()]);
    }
    apply(&mut db, request, 1000)?;
    let read = || Request::Events {
        unit: "unit".into(),
        launch: "launch".into(),
    };
    let Reply::Events(events) = apply(&mut db, read(), 1001)? else {
        return Err(Error::Closed);
    };
    assert_eq!(events[0]["id"], "z-first");
    assert_eq!(events[1]["id"], "a-second");
    let mut reordered = commit(1, "");
    if let Request::Commit { events, retain, .. } = &mut reordered {
        events.clear();
        *retain = Some(vec!["a-second".into(), "z-first".into()]);
    }
    apply(&mut db, reordered, 1002)?;
    let Reply::Events(events) = apply(&mut db, read(), 1003)? else {
        return Err(Error::Closed);
    };
    assert_eq!(events[0]["id"], "a-second");
    assert_eq!(events[1]["id"], "z-first");
    Ok(())
}

#[test]
fn a_save_of_new_events_keeps_earlier_ones_and_refuses_a_gap() -> Result<()> {
    let mut db = database()?;
    let save = |revision, ids: &[&str], retained: &[&str]| {
        let mut request = commit(revision, "text");
        if let Request::Commit { events, retain, .. } = &mut request {
            let event = events.remove(0);
            events.extend(ids.iter().map(|id| TranscriptEvent {
                id: (*id).into(),
                ..event.clone()
            }));
            *retain = Some(retained.iter().map(|id| (*id).into()).collect());
        }
        request
    };
    let fence = |revision| match commit(revision, "") {
        Request::Commit { projection, .. } => Ok(projection.fence),
        _ => Err(Error::Closed),
    };
    apply(&mut db, save(0, &["z", "b"], &["z", "b"]), 1000)?;
    apply(&mut db, save(1, &["a"], &["b", "a"]), 1001)?;
    assert_eq!(stored_ids(&db, &fence(2)?)?, ["b", "a"]);
    db.execute("DELETE FROM runtime_transcript_events WHERE id='b'", [])?;
    assert!(matches!(
        apply(&mut db, save(2, &["c"], &["b", "a", "c"]), 1002),
        Err(Error::RevisionChanged)
    ));
    assert_eq!(stored_ids(&db, &fence(2)?)?, ["a"]);
    apply(&mut db, save(2, &["b", "a", "c"], &["b", "a", "c"]), 1003)?;
    assert_eq!(stored_ids(&db, &fence(3)?)?, ["b", "a", "c"]);
    Ok(())
}

#[test]
fn reopen_replay_then_append_keeps_exact_native_events() -> Result<()> {
    let root = std::env::temp_dir().join(format!("as-observation-{}", random_hex(16)?));
    std::fs::create_dir(&root)?;
    let result = (|| -> Result<()> {
        let mut initial = database()?;
        apply(&mut initial, commit(0, "before restart"), 1000)?;
        let path = root.join("observations.sqlite3");
        let mut destination = Connection::open(&path)?;
        {
            let backup = rusqlite::backup::Backup::new(&initial, &mut destination)?;
            backup.run_to_completion(100, std::time::Duration::from_millis(1), None)?;
        }
        drop(destination);
        drop(initial);
        let mut reopened = Connection::open(path)?;
        assert!(matches!(
            apply(&mut reopened, commit(1, "before restart"), 1001)?,
            Reply::Committed { changed: false, .. }
        ));
        let mut next = commit(1, "before restart");
        if let Request::Commit { events, retain, .. } = &mut next {
            events.push(TranscriptEvent {
                id: "later".into(),
                ts: 2.0,
                kind: "assistant".into(),
                text: "after restart".into(),
                truncated: false,
                model: None,
                tool: None,
                attachments: None,
            });
            *retain = Some(vec!["event".into(), "later".into()]);
        }
        apply(&mut reopened, next, 1002)?;
        let Reply::Events(events) = apply(
            &mut reopened,
            Request::Events {
                unit: "unit".into(),
                launch: "launch".into(),
            },
            1003,
        )?
        else {
            return Err(Error::Closed);
        };
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["text"], "before restart");
        assert_eq!(events[1]["text"], "after restart");
        Ok(())
    })();
    std::fs::remove_dir_all(root)?;
    result
}

fn batch(
    revision: u64,
    prefix: &str,
    start: usize,
    count: usize,
    bytes: usize,
    reset: bool,
    complete: bool,
) -> Request {
    let mut request = commit(revision, "");
    if let Request::Commit {
        projection,
        events,
        retain,
        reset: clear,
    } = &mut request
    {
        *clear = reset;
        projection.data = json!({"complete":complete,"reconciliation":!complete});
        let template = events[0].clone();
        *events = (start..start + count)
            .map(|index| {
                let mut event = template.clone();
                event.id = format!("{prefix}-{index}");
                event.text = "x".repeat(bytes);
                event
            })
            .collect();
        *retain = complete.then(|| (0..800).map(|index| format!("{prefix}-{index}")).collect());
    }
    request
}

#[test]
fn reset_replay_discards_obsolete_events_before_enforcing_both_bounds() -> Result<()> {
    for bytes in [1, 4500] {
        let mut db = database()?;
        apply(&mut db, batch(0, "old", 0, 800, bytes, false, true), 1000)?;
        apply(&mut db, batch(1, "new", 0, 300, bytes, true, false), 1001)?;
        let saved = read(&db, "unit")?.ok_or(Error::Closed)?;
        assert_eq!(saved.data["complete"], false);
        let count: i64 = db.query_row(
            "SELECT count(*) FROM runtime_transcript_events",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 300);
        apply(&mut db, batch(2, "new", 300, 500, bytes, false, true), 1002)?;
        let count: i64 = db.query_row(
            "SELECT count(*) FROM runtime_transcript_events WHERE id LIKE 'new-%'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 800);
        assert_eq!(
            read(&db, "unit")?.ok_or(Error::Closed)?.data["complete"],
            true
        );
    }
    Ok(())
}

#[test]
fn full_bounded_snapshot_has_admission_space_for_projection_and_ids() -> Result<()> {
    let mut request = batch(0, "new", 0, 800, 1, false, true);
    if let Request::Commit { events, .. } = &mut request {
        let used = events.iter().try_fold(0usize, |total, event| {
            serde_json::to_vec(event).map(|bytes| total + bytes.len())
        })?;
        let extra = 4 * 1024 * 1024 - 128 - used;
        for (index, event) in events.iter_mut().enumerate() {
            event
                .text
                .push_str(&"x".repeat(extra / 800 + usize::from(index < extra % 800)));
        }
    }
    assert!(request.bytes()? > 4 * 1024 * 1024);
    let mut db = database()?;
    apply(&mut db, request, 1000)?;
    assert_eq!(
        read(&db, "unit")?.ok_or(Error::Closed)?.data["complete"],
        true
    );
    let bytes: i64 = db.query_row(
        "SELECT sum(length(CAST(payload AS BLOB))) FROM runtime_transcript_events",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(bytes, 4 * 1024 * 1024 - 128);
    Ok(())
}

#[test]
fn exhausted_store_commits_degraded_visibility_instead_of_stale_completeness() -> Result<()> {
    for bytes in [1, 4500] {
        let mut db = database()?;
        apply(&mut db, batch(0, "old", 0, 800, bytes, false, true), 1000)?;
        apply(&mut db, batch(1, "new", 0, 300, bytes, false, false), 1001)?;
        let saved = read(&db, "unit")?.ok_or(Error::Closed)?;
        assert_eq!(saved.data["complete"], false);
        assert_eq!(saved.data["reconciliation"], true);
        assert_eq!(saved.data["diagnostic"], "transcript store bound reached");
        let count: i64 = db.query_row(
            "SELECT count(*) FROM runtime_transcript_events",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 0);
    }
    Ok(())
}

#[test]
fn launch_session_and_both_revisions_fence_every_write() -> Result<()> {
    let mut db = database()?;
    apply(&mut db, commit(0, "original"), 1000)?;
    for field in ["launch", "session", "unit", "revision", "unit_revision"] {
        let mut request = commit(1, "must not commit");
        let Request::Commit { projection, .. } = &mut request else {
            return Err(Error::Closed);
        };
        match field {
            "launch" => projection.fence.launch = "other".into(),
            "session" => projection.fence.session = Some("other".into()),
            "unit" => projection.fence.unit = "other".into(),
            "revision" => projection.fence.revision = 0,
            _ => projection.fence.unit_revision = 1,
        }
        assert!(matches!(
            apply(&mut db, request, 1001),
            Err(Error::RevisionChanged)
        ));
    }
    let Reply::Events(events) = apply(
        &mut db,
        Request::Events {
            unit: "unit".into(),
            launch: "launch".into(),
        },
        1002,
    )?
    else {
        return Err(Error::Closed);
    };
    assert_eq!(events[0]["text"], "original");
    Ok(())
}

#[test]
fn observation_commit_skips_retained_history() -> Result<()> {
    let mut db = database()?;
    db.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<10001)
        INSERT INTO retained_sessions SELECT i,i,'fixture',i,i,'local','','{}','history',0,1,1,2 FROM n;")?;
    db.execute(
        "UPDATE units SET spec=?1 WHERE id='unit'",
        [json!({"runtime":"fixture","cwd":"/fixture"}).to_string()],
    )?;
    db.progress_handler(4000, Some(|| true))?;
    for revision in 0..2 {
        let mut request = commit(revision, "first");
        if let Request::Commit { projection, .. } = &mut request {
            projection.data["transcript"] = json!("current");
            projection.data["offset"] = json!(revision + 1);
        }
        assert!(matches!(
            apply(&mut db, request, 1000 + revision)?,
            Reply::Committed { changed: true, .. }
        ));
    }
    db.progress_handler(0, None::<fn() -> bool>)?;
    assert_eq!(
        db.query_row(
            "SELECT offset FROM retained_sessions WHERE unit='unit' AND path='current'",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        2
    );
    Ok(())
}
