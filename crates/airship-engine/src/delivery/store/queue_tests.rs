use super::*;

#[test]
fn uncertain_input_allows_next_send_and_recovers_from_late_transcript() -> Result<()> {
    recover_late_receipt("first garden request", "first garden request")?;
    recover_late_receipt("/compact", "<command-name>/compact</command-name>")
}

fn recover_late_receipt(sent: &str, recorded: &str) -> Result<()> {
    use std::{fs, os::unix::fs::MetadataExt};
    let mut db = database()?;
    let path = std::env::temp_dir().join(format!("airship-late-receipt-{}", random_hex(12)?));
    fs::write(&path, b"{}\n")?;
    let metadata = fs::metadata(&path)?;
    let mut first = native_attempt(&mut db, sent)?;
    first.source = Some(Source {
        path: path.display().to_string(),
        device: metadata.dev(),
        inode: metadata.ino(),
        offset: metadata.len(),
    });
    let stored = first.source.clone().ok_or(Error::NotFound)?;
    db.execute(
        "UPDATE delivery_attempts SET payload=json_set(payload,'$.source',json(?1)) WHERE id=?2",
        params![serde_json::to_string(&stored)?, first.id],
    )?;
    expire_receipt(&mut db, &first)?;
    assert!(!crate::units::move_hooks::unsettled_delivery(&db, "unit")?);
    let next = enqueue(&mut db, "second garden request")?;
    assert_eq!(
        queue(&db, "unit")?
            .next_message(0)
            .map(|message| &message.id),
        Some(&next)
    );
    let second = begin(&mut db, Some(next), "terminal")?.ok_or(Error::NotFound)?;
    submit(&mut db, &second)?;
    assert!(matches!(
        apply(&mut db, Request::InputAttempt(first.id.clone()), 1001)?,
        Reply::Attempt(None)
    ));
    let record = json!({"type":"user","sessionId":"session","uuid":"late-first","timestamp":"1970-01-01T00:16:41Z","message":{"role":"user","content":recorded}});
    fs::write(
        &path,
        format!("{{}}\n{{\"type\":\"future-runtime-event\"}}\n{record}\n"),
    )?;
    let read = crate::runtimes::ReadAdapter::Claude.receipt_events(&stored, "session")?;
    let entry = read.events.into_iter().next().ok_or(Error::NotFound)?;
    let mut late = evidence(&first);
    late.native_id = entry.event.id;
    late.ts = entry.event.ts;
    late.text = entry.event.text;
    late.native_body = entry.body_v1;
    late.source = Some(entry.source);
    assert!(confirmed(&mut db, late)?);
    assert!(confirmed(&mut db, evidence(&second))?);
    assert!(
        queue(&db, "unit")?
            .messages
            .iter()
            .all(|message| message.status == "delivered" && message.error.is_none())
    );
    assert!(attempts(&db, "unit")?.is_empty());
    fs::remove_file(path)?;
    Ok(())
}

#[test]
fn dismissing_uncertain_input_stops_receipts_without_claiming_delivery() -> Result<()> {
    let mut db = database()?;
    let send = Box::new(send_mutation("uncertain garden request")?);
    let Reply::Accepted {
        operation, result, ..
    } = apply(&mut db, Request::Mutate(send.clone()), 1000)?
    else {
        return Err(Error::NotFound);
    };
    apply(&mut db, Request::Arm(operation), 1000)?;
    let id = result["message_id"].as_str().ok_or(Error::NotFound)?;
    let attempt = begin(&mut db, Some(id.into()), "terminal")?.ok_or(Error::NotFound)?;
    submit(&mut db, &attempt)?;
    apply(&mut db, Request::Submitted(attempt.id.clone()), 1001)?;
    expire_receipt(&mut db, &attempt)?;
    let saved = queue(&db, "unit")?;
    mutate(
        &mut db,
        Action::Cancel {
            unit: "unit".into(),
            revision: saved.revision,
            id: saved.messages[0].id.clone(),
        },
        false,
    )?;
    assert!(queue(&db, "unit")?.messages.is_empty());
    assert!(attempts(&db, "unit")?.is_empty());
    assert!(!confirmed(&mut db, evidence(&attempt))?);
    let (phase, outcome): (String, String) = db.query_row(
        "SELECT phase,outcome FROM operations WHERE id=?1",
        [&saved.messages[0].operation],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!((phase.as_str(), outcome.as_str()), ("cancelled", "unknown"));
    let Reply::Accepted {
        result: receipt, ..
    } = apply(&mut db, Request::LookupSend(send), 1006)?
    else {
        return Err(Error::NotFound);
    };
    assert_eq!(receipt["status"], "dismissed");
    assert_eq!(receipt["delivery"], "unknown");
    assert_eq!(receipt["result"], "unconfirmed");
    assert_eq!(receipt["attempt_id"], attempt.id);
    assert_eq!(receipt["submitted_at"], 1001);
    assert_eq!(receipt["message_id"], saved.messages[0].id);
    assert!(matches!(
        apply(&mut db, Request::PasteIntent(attempt.id.clone()), 1002)?,
        Reply::Updated(false)
    ));
    assert!(matches!(
        apply(&mut db, Request::SubmitIntent(attempt.id), 1002)?,
        Reply::Updated(false)
    ));
    Ok(())
}

#[test]
fn uncertain_retention_does_not_exhaust_send_capacity() -> Result<()> {
    let mut db = database()?;
    for _ in 0..25 {
        let attempt = native_attempt(&mut db, "synthetic garden input")?;
        expire_receipt(&mut db, &attempt)?;
    }
    assert_eq!(queue(&db, "unit")?.messages.len(), 20);
    assert_eq!(attempts(&db, "unit")?.len(), 20);
    assert!(!crate::units::move_hooks::unsettled_delivery(&db, "unit")?);
    let next = enqueue(&mut db, "next garden input")?;
    assert!(begin(&mut db, Some(next), "terminal")?.is_some());
    Ok(())
}

#[test]
fn recovery_explains_existing_uncertain_entries_once() -> Result<()> {
    let mut db = database()?;
    let attempt = native_attempt(&mut db, "garden receipt")?;
    expire_receipt(&mut db, &attempt)?;
    let mut saved = queue(&db, "unit")?;
    saved.messages[0].error = Some(
        json!({"code":"not_submitted","message":"Native receipt contains an unsupported whole-message representation","details":{"receipt_closed":true}}),
    );
    let tx = db.transaction()?;
    save_queue(&tx, &mut saved, 1002)?;
    tx.commit()?;
    reservation::recover(&mut db, 1003)?;
    let recovered = queue(&db, "unit")?;
    assert_eq!(recovered.messages[0].status, "delivery_unknown");
    assert_eq!(
        recovered.messages[0]
            .error
            .as_ref()
            .and_then(|error| error["code"].as_str()),
        Some("operation_outcome_unknown")
    );
    assert!(recovered.revision > saved.revision);
    let message = &recovered.messages[0];
    db.execute(
        "UPDATE operations SET result=?1 WHERE id=?2",
        params![json!({"unit":"unit","result":"queued","status":"pending","operation_id":message.operation,"message_id":message.id}).to_string(),message.operation],
    )?;
    reservation::recover(&mut db, 1004)?;
    assert_eq!(queue(&db, "unit")?.revision, recovered.revision);
    let Reply::Result(job) = apply(&mut db, Request::Job(message.operation.clone()), 1004)? else {
        return Err(Error::NotFound);
    };
    assert_eq!(job["result"]["delivery"], "unknown");
    assert_eq!(job["result"]["attempt_id"], attempt.id);
    assert!(job["result"]["submitted_at"].is_null());
    assert!(confirmed(&mut db, evidence(&attempt))?);
    Ok(())
}

#[test]
fn uncertain_operations_do_not_consume_active_capacity() -> Result<()> {
    let mut db = database()?;
    let attempt = native_attempt(&mut db, "garden status")?;
    expire_receipt(&mut db, &attempt)?;
    let operation = queue(&db, "unit")?.messages[0].operation.clone();
    db.execute("WITH RECURSIVE numbers(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM numbers WHERE n<1024) INSERT INTO operations SELECT generation,id||n,request_key||n,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,deadline,policy_revision FROM operations,numbers WHERE id=?1", [&operation])?;
    assert_eq!(storage::active_operation_count(&db)?, 0);
    let next = enqueue(&mut db, "next garden status")?;
    assert!(begin(&mut db, Some(next), "terminal")?.is_some());
    assert_eq!(storage::active_operation_count(&db)?, 1);
    Ok(())
}

#[test]
fn interrupt_refuses_a_changed_conversation_before_admission() -> Result<()> {
    let mut db = database()?;
    let interrupt = |revision| Action::Control {
        conversation_revision: Some(revision),
        unit: "unit".into(),
        launch: "launch".into(),
        session: Some("session".into()),
        kind: "interrupt".into(),
        choice: None,
        fingerprint: Some("turn".into()),
    };
    assert!(matches!(
        mutate(&mut db, interrupt(1), false),
        Err(Error::DeliveryCode("busy"))
    ));
    assert!(matches!(
        mutate(&mut db, interrupt(0), false)?,
        Reply::Accepted { .. }
    ));
    Ok(())
}

#[test]
fn claude_reminder_requires_matching_confirmed_input() -> Result<()> {
    use crate::runtimes::ReadAdapter;
    let mut db = database()?;
    let literal = "<system-reminder>example</system-reminder>";
    let attempt = native_attempt(&mut db, literal)?;
    db.execute_batch(crate::sessions::SCHEMA)?;
    db.execute("INSERT INTO retained_sessions(unit,launch,runtime,session,name,host,cwd,env,started,observed) VALUES('unit','launch','claude','session','fixture','local','/fixture','{}',1,1)", [])?;
    let source = attempt.source.clone().ok_or(Error::NotFound)?;
    let record = json!({"type":"user","sessionId":"session","uuid":"submitted","message":{"content":literal}});
    let read = |db: &Connection, record: &Value, source: Source| {
        let mut parser = ReadAdapter::Claude.index_parser("session", vec![]);
        let mut submitted = SubmittedInput::retained(db, "claude", "session", source);
        parser
            .feed_chat(record, 100, Some(&mut submitted))
            .map(|(events, _)| events)
    };
    assert!(read(&db, &record, source.clone())?.is_empty());
    let mut receipt = evidence(&attempt);
    receipt.native_id = hash(b"session\0submitted:0")[..32].into();
    assert!(confirmed(&mut db, receipt)?);
    let events = read(&db, &record, source.clone())?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].text, literal);
    let mut other = record.clone();
    other["uuid"] = json!("runtime");
    assert!(read(&db, &other, source.clone())?.is_empty());
    let mut changed = record.clone();
    changed["message"]["content"] = json!("<system-reminder>context</system-reminder> visible");
    assert_eq!(read(&db, &changed, source.clone())?[0].text, "visible");
    let mut meta = record.clone();
    meta["isMeta"] = json!(true);
    assert!(read(&db, &meta, source.clone())?.is_empty());
    assert!(read(&db, &record, Source { inode: 3, ..source })?.is_empty());
    Ok(())
}

const EXAMPLE: &str = "<system-reminder>submitted example</system-reminder>";

struct Reminder {
    paths: crate::paths::Paths,
    db: Connection,
    receipt: Evidence,
}

impl Reminder {
    fn new() -> Result<Self> {
        Self::submitted("claude", EXAMPLE)
    }

    fn submitted(runtime: &str, prompt: &str) -> Result<Self> {
        use std::{
            fs,
            os::unix::fs::{DirBuilderExt, MetadataExt},
        };
        let root = std::env::temp_dir().join(format!("airship-reminder-{}", random_hex(12)?));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let paths = crate::paths::Paths::resolve(&root, fs::metadata(&root)?.uid())?;
        let mut db = initialize_database(Connection::open(paths.database())?)?;
        let attempt = native_attempt(&mut db, prompt)?;
        let path = paths.home().join("session.jsonl");
        fs::write(&path, b"{}\n")?;
        let metadata = fs::metadata(&path)?;
        let source = Source {
            path: path.display().to_string(),
            device: metadata.dev(),
            inode: metadata.ino(),
            offset: 3,
        };
        db.execute(
            "UPDATE delivery_attempts SET payload=json_set(payload,'$.source',json(?1)) WHERE id=?2",
            params![serde_json::to_string(&source)?, attempt.id],
        )?;
        let mut receipt = evidence(&attempt);
        receipt.source = Some(source);
        receipt.native_id = hash(b"session\0submitted:0")[..32].into();
        db.execute(
            "UPDATE units SET spec=?1",
            [json!({"runtime":runtime,"cwd":paths.home()}).to_string()],
        )?;
        db.execute_batch(crate::sessions::SCHEMA)?;
        db.execute("INSERT INTO retained_sessions(unit,launch,runtime,session,name,host,cwd,env,path,started,observed) VALUES('unit','launch',?2,'session','fixture','local','/fixture','{}',?1,1,1)", params![path.to_string_lossy(), runtime])?;
        Ok(Self { paths, db, receipt })
    }

    fn append(&self) -> Result<()> {
        use std::io::Write;
        let record = json!({"type":"user","sessionId":"session","uuid":"submitted","message":{"content":EXAMPLE}});
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(self.paths.home().join("session.jsonl"))?;
        writeln!(file, "{record}")?;
        Ok(())
    }

    fn confirm(&mut self) -> Result<()> {
        assert!(confirmed(&mut self.db, self.receipt.clone())?);
        Ok(())
    }

    fn retained(&mut self, unit: &str) -> Result<Value> {
        crate::sessions::apply(
            &mut self.db,
            &self.paths,
            crate::sessions::Request::Transcript(crate::sessions::Transcript {
                host: "local".into(),
                unit: unit.into(),
                session: "session".into(),
                tail: 10,
                before: String::new(),
                full: String::new(),
                around: String::new(),
            }),
            1002,
        )
    }
}

impl Drop for Reminder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.paths.home());
    }
}

#[test]
fn claude_reminder_confirmation_resets_follow_without_an_append() -> Result<()> {
    use crate::{delivery::transcript::Window, runtimes::ReadAdapter};
    let mut fixture = Reminder::new()?;
    fn read(fixture: &Reminder, window: Window) -> Result<crate::delivery::transcript::Snapshot> {
        ReadAdapter::Claude.read_chat(
            &fixture.paths.home().join("session.jsonl"),
            "session",
            window,
            Some((&fixture.paths, "unit")),
        )
    }
    let first = read(&fixture, Window::Tail(10))?;
    assert!(first.events.is_empty());
    fixture.append()?;
    let idle = read(
        &fixture,
        Window::Follow(first.cursor.as_deref().ok_or(Error::NotFound)?, 10),
    )?;
    assert!(!idle.reset && idle.events.is_empty());
    fixture.confirm()?;
    let token = idle.cursor.as_deref().ok_or(Error::NotFound)?;
    for window in [Window::Follow(token, 10), Window::After(token, 10)] {
        let fresh = read(&fixture, window)?;
        assert!(fresh.reset);
        assert_eq!(fresh.events[0]["text"], EXAMPLE);
        let idle = read(
            &fixture,
            Window::Follow(fresh.cursor.as_deref().ok_or(Error::NotFound)?, 10),
        )?;
        assert!(!idle.reset && idle.events.is_empty());
    }
    Ok(())
}

#[test]
fn claude_reminder_confirmation_refreshes_unchanged_retained_file() -> Result<()> {
    let mut fixture = Reminder::new()?;
    fixture.append()?;
    assert_eq!(fixture.retained("unit")?["events"], json!([]));
    fixture.confirm()?;
    assert_eq!(fixture.retained("unit")?["events"][0]["text"], EXAMPLE);
    Ok(())
}

#[test]
fn claude_reminder_shared_session_checks_all_retained_owners() -> Result<()> {
    let mut fixture = Reminder::new()?;
    fixture.append()?;
    fixture.confirm()?;
    fixture.db.execute("INSERT INTO retained_sessions SELECT 'other','another',runtime,session,'other',host,cwd,env,path,offset,started,observed,ended FROM retained_sessions WHERE unit='unit'", [])?;
    for unit in ["other", "unit"] {
        assert_eq!(fixture.retained(unit)?["events"][0]["text"], EXAMPLE);
    }
    Ok(())
}

#[test]
fn codex_chat_confirmed_literal_survives_context_filtering() -> Result<()> {
    check_codex_literal(None)?;
    check_codex_literal(Some(json!({"id":"native","turn_id":"one"})))?;
    check_codex_literal(Some(json!({})))
}

fn check_codex_literal(event: Option<serde_json::Value>) -> Result<()> {
    use crate::{delivery::transcript::Window, runtimes::ReadAdapter::Codex};
    let prompt = "# AGENTS.md instructions for the example";
    let mut fixture = Reminder::submitted("codex", prompt)?;
    let path = fixture.paths.home().join("session.jsonl");
    let meta = json!({"type":"session_meta","payload":{"id":"session"}});
    let user = |text| json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
    let mut literal = user(prompt);
    literal["payload"]["turn_id"] = json!("one");
    let event_first = event.is_some();
    let turnless = event.as_ref().is_some_and(|p| p.get("turn_id").is_none());
    let first_record = if let Some(mut payload) = event {
        payload["type"] = json!("user_message");
        payload["message"] = json!(prompt);
        json!({"type":"event_msg","payload":payload})
    } else {
        literal.clone()
    };
    let legacy = user("<environment_context>private</environment_context>");
    let mut injected = user(prompt);
    injected["payload"]["internal_chat_message_metadata_passthrough"] =
        json!({"content_item_kinds":["agents_md.instructions"]});
    std::fs::write(
        &path,
        format!("{meta}\n{first_record}\n{legacy}\n{injected}\n"),
    )?;
    let mut source = fixture.receipt.source.clone().ok_or(Error::NotFound)?;
    source.offset = 0;
    let entry = Codex
        .receipt_events(&source, "session")?
        .events
        .into_iter()
        .next()
        .ok_or(Error::NotFound)?;
    assert_eq!(entry.event.text, prompt);
    fixture.receipt.source = Some(entry.source);
    fixture.receipt.native_id = entry.event.id;
    let paths = fixture.paths.clone();
    let read = |window| Codex.read_chat(&path, "session", window, Some((&paths, "unit")));
    let first = read(Window::Tail(20))?;
    assert_eq!(first.events.len(), 1);
    assert_eq!(
        fixture.retained("unit")?["events"].as_array().map(Vec::len),
        Some(1)
    );
    fixture.confirm()?;
    let after = read(Window::After(
        first.cursor.as_deref().ok_or(Error::NotFound)?,
        20,
    ))?;
    assert!(after.reset);
    if event_first {
        use std::io::Write;
        let completed = json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"one","item":{"id":"completed","type":"UserMessage","content":prompt}}});
        let mut file = std::fs::OpenOptions::new().append(true).open(&path)?;
        writeln!(file, "{literal}")?;
        if turnless {
            let mut other = completed.clone();
            other["payload"]["turn_id"] = json!("two");
            other["payload"]["item"]["id"] = json!("other");
            writeln!(file, "{other}")?;
        }
        writeln!(file, "{completed}")?;
        let delta = read(Window::After(
            after.cursor.as_deref().ok_or(Error::NotFound)?,
            20,
        ))?;
        assert_eq!(delta.events.len(), usize::from(turnless));
        if turnless {
            assert_eq!(delta.events[0]["id"], hash(b"session\0other")[..32]);
        }
    }
    let count = 2 + usize::from(turnless);
    for (rows, expected) in [
        (json!(after.events), 2),
        (json!(read(Window::Tail(20))?.events), count),
        (fixture.retained("unit")?["events"].clone(), count),
    ] {
        assert_eq!(rows.as_array().map(Vec::len), Some(expected));
        assert_eq!(rows[1]["text"], prompt);
        assert_eq!(rows[1]["id"], fixture.receipt.native_id);
    }
    Ok(())
}

#[test]
fn a_stale_nudge_is_withdrawn_but_an_ordinary_message_is_not() -> Result<()> {
    let mut db = database()?;
    let ordinary = enqueue(&mut db, "operator request")?;
    let nudge = enqueue(&mut db, "CI failed on PR #7")?;
    db.execute(
        "UPDATE delivery_queues SET payload=json_set(payload,'$.messages[1].nudge',json(?1))",
        [json!({"url":"pr/7","head":"abc","kind":"ci"}).to_string()],
    )?;
    for (id, withdrawn) in [(&ordinary, false), (&nudge, true), (&nudge, false)] {
        let request = Request::Withdraw {
            unit: "unit".into(),
            id: id.clone(),
        };
        let reply = apply(&mut db, request, 1001)?;
        assert!(matches!(reply, Reply::Updated(done) if done == withdrawn));
    }
    let left = queue(&db, "unit")?.messages;
    assert_eq!(left.iter().map(|m| &m.id).collect::<Vec<_>>(), [&ordinary]);
    Ok(())
}

#[test]
fn a_checks_state_is_remembered_only_when_its_own_message_is_queued() -> Result<()> {
    for check in ["pr-feedback", "idle"] {
        let mut db = database()?;
        db.execute_batch(crate::framework::jobs::SCHEMA)?;
        db.execute(
            "INSERT INTO framework_state VALUES('default','tick.check',?1,'{}','{}',1,1000,NULL)",
            [check],
        )?;
        db.execute("INSERT INTO framework_state VALUES('default','tick.check','stall','{}','{}',1,1000,NULL)", [])?;
        let remembered = |db: &Connection| -> Result<serde_json::Value> {
            let state: String = db.query_row(
                "SELECT state FROM framework_state WHERE hook_id=?1",
                [check],
                |row| row.get(0),
            )?;
            Ok(serde_json::from_str(&state)?)
        };
        let seen = if check == "idle" {
            json!({"sent":1000,"repeats":1,"lanes":"none"})
        } else {
            json!({"ci":"abc"})
        };
        let send = |db: &mut Connection| {
            let finding = crate::framework::jobs::Finding {
                framework: "default".into(),
                check: check.into(),
                key: "owner".into(),
                seen: seen.clone(),
            };
            tick(db, check, "check message", Some(finding))
        };
        db.execute("UPDATE units SET phase='stop_intent'", [])?;
        assert!(send(&mut db).is_err());
        assert_eq!(remembered(&db)?, json!({}));
        db.execute("UPDATE units SET phase='live'", [])?;
        tick(
            &mut db,
            "stall",
            "stall message",
            Some(crate::framework::jobs::Finding {
                framework: "default".into(),
                check: "stall".into(),
                key: "owner".into(),
                seen: json!({"sent":1000,"repeats":1,"lanes":"none"}),
            }),
        )?;
        assert_eq!(remembered(&db)?, json!({}));
        send(&mut db)?;
        assert_eq!(remembered(&db)?, json!({"owner":seen}));
    }
    Ok(())
}

#[test]
fn accepted_check_records_remain_bounded() -> Result<()> {
    let mut db = database()?;
    db.execute_batch(crate::framework::jobs::SCHEMA)?;
    let state = (0..256)
        .map(|i| (format!("owner-{i}"), json!({"sent":900,"repeats":1})))
        .collect::<serde_json::Map<_, _>>();
    db.execute(
        "INSERT INTO framework_state VALUES('default','tick.check','idle',?1,'{}',1,1000,NULL)",
        [serde_json::to_string(&state)?],
    )?;
    tick(
        &mut db,
        "idle",
        "idle message",
        Some(crate::framework::jobs::Finding {
            framework: "default".into(),
            check: "idle".into(),
            key: "fresh-owner".into(),
            seen: json!({"sent":1000,"repeats":1}),
        }),
    )?;
    let state: String = db.query_row("SELECT state FROM framework_state", [], |row| row.get(0))?;
    let state: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&state)?;
    assert_eq!(state.len(), 256);
    assert_eq!(state["fresh-owner"], json!({"sent":1000,"repeats":1}));
    Ok(())
}

fn tick(
    db: &mut Connection,
    check: &str,
    text: &str,
    finding: Option<crate::framework::jobs::Finding>,
) -> Result<()> {
    let send = Mutation {
        authorization: authorization(),
        generation: "generation".into(),
        key: RequestKey {
            random: random_hex(16)?,
            issued_at: 1000,
        },
        action: Action::Send {
            unit: "unit".into(),
            launch: Some("launch".into()),
            conversation_revision: Some(0),
            text: text.into(),
            draft: false,
            attachments: vec![],
        },
        dry_run: false,
        answered_by: None,
    };
    let message = FrameworkMessage {
        check: check.into(),
        min_gap: 0,
        completions: vec![],
        nudge: None,
        finding,
    };
    apply(db, Request::FrameworkSend(Box::new(send), message), 1000).map(drop)
}

#[test]
fn ticks_wait_for_idle_and_only_the_newest_of_each_check_is_kept() -> Result<()> {
    let mut db = database()?;
    db.execute_batch(crate::framework::jobs::SCHEMA)?;
    tick(&mut db, "idle", "first idle", None)?;
    tick(&mut db, "gate-due", "gate due", None)?;
    tick(&mut db, "idle", "second idle", None)?;
    let saved = queue(&db, "unit")?;
    let texts: Vec<_> = saved.messages.iter().map(|row| row.text.as_str()).collect();
    assert_eq!(texts, ["gate due", "second idle"]);
    assert!(saved.next_during_turn(0).is_none());
    let message = enqueue(&mut db, "from a person")?;
    let saved = queue(&db, "unit")?;
    assert_eq!(saved.next_during_turn(0).map(|row| &row.id), Some(&message));
    let idle = saved.next_message(0).map(|row| row.text.as_str());
    assert_eq!(idle, Some("gate due"));
    Ok(())
}

fn held(db: &mut Connection, text: &str) -> Result<Attempt> {
    own_input(db)?;
    let message = enqueue(db, text)?;
    let mut intent = intent_request(Some(message), "terminal");
    intent.turn = Some(Turn::Open);
    let Reply::Attempt(Some(attempt)) = apply(db, Request::Intent(Box::new(intent)), 1000)? else {
        return Err(Error::NotFound);
    };
    paste(db, &attempt)?;
    let submit = Request::HoldIntent(attempt.id.clone());
    assert!(matches!(apply(db, submit, 1000)?, Reply::Updated(true)));
    Ok(*attempt)
}

#[test]
fn a_message_the_runtime_holds_stays_delivering_until_evidence_or_its_turn_ends() -> Result<()> {
    for ended in [false, true] {
        let mut db = database()?;
        let attempt = held(&mut db, "water the garden")?;
        let next = enqueue(&mut db, "then the roses")?;
        expire_receipt(&mut db, &attempt)?;
        reservation::recover(&mut db, 5000)?;
        let saved = queue(&db, "unit")?;
        assert_eq!(saved.messages[0].status, "delivering");
        assert!(saved.next_during_turn(0).is_none());
        assert!(begin(&mut db, Some(next.clone()), "terminal")?.is_none());
        let again = apply(&mut db, Request::HoldIntent(attempt.id.clone()), 5000)?;
        assert!(matches!(again, Reply::Updated(false)));
        if ended {
            let end = Request::HoldEnded {
                attempt: attempt.id.clone(),
                reason: "turn ended".into(),
            };
            apply(&mut db, end, 5001)?;
            let saved = queue(&db, "unit")?;
            assert_eq!(saved.messages[0].status, "delivery_unknown");
            assert_eq!(saved.next_message(0).map(|row| &row.id), Some(&next));
        }
        assert!(confirmed(&mut db, evidence(&attempt))?);
        assert_eq!(queue(&db, "unit")?.messages[0].status, "delivered");
    }
    Ok(())
}

fn left_in_composer(db: &mut Connection, text: &str) -> Result<Attempt> {
    let attempt = unsubmitted_native_attempt(db, text)?;
    let issue = Request::ReceiptIssue {
        attempt: attempt.id.clone(),
        reason: "Composer text mismatch persisted across captures".into(),
        terminal: true,
    };
    apply(db, issue, 1001)?;
    Ok(attempt)
}

fn pasted(attempt: &Attempt) -> Evidence {
    let mut native = evidence(attempt);
    let body = &attempt.text;
    native.text = format!("<pasted_content id=\"a1\">\n{body}\n</pasted_content id=\"a1\">");
    native.native_body = Some(body.clone());
    native
}

#[test]
fn a_paste_left_in_the_box_settles_only_when_the_session_recorded_that_paste() -> Result<()> {
    let mut db = database()?;
    own_input(&db)?;
    let attempt = left_in_composer(&mut db, "water the garden\nthen the roses")?;
    assert!(attempts(&db, "unit")?[0].can_reconcile());
    assert!(!confirmed(&mut db, evidence(&attempt))?);
    let mut other = pasted(&attempt);
    other.native_body = Some("water the garden\nthen the roses and more".into());
    assert!(!confirmed(&mut db, other)?);
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
    assert!(confirmed(&mut db, pasted(&attempt))?);
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivered");
    Ok(())
}

#[test]
fn a_paste_left_in_the_box_never_takes_the_receipt_of_the_same_text_sent_again() -> Result<()> {
    let mut db = database()?;
    own_input(&db)?;
    let left = left_in_composer(&mut db, "water the garden\nthen the roses")?;
    let again = native_attempt(&mut db, "water the garden\nthen the roses")?;
    let native = pasted(&again);
    let mut claimed = native.clone();
    claimed.attempt = left.id;
    assert!(!confirmed(&mut db, claimed.clone())?);
    assert!(confirmed(&mut db, native)?);
    assert!(!confirmed(&mut db, claimed.clone())?);
    claimed.native_id = "recorded-twice".into();
    assert!(!confirmed(&mut db, claimed)?);
    let saved = queue(&db, "unit")?;
    let statuses: Vec<_> = saved.messages.iter().map(|row| &*row.status).collect();
    assert_eq!(statuses, ["delivery_unknown", "delivered"]);
    Ok(())
}

#[test]
fn a_dismissed_resend_still_keeps_its_receipt_from_the_paste_left_in_the_box() -> Result<()> {
    let mut db = database()?;
    own_input(&db)?;
    let left = left_in_composer(&mut db, "water the garden\nthen the roses")?;
    let again = native_attempt(&mut db, "water the garden\nthen the roses")?;
    let mut native = pasted(&again);
    expire_receipt(&mut db, &again)?;
    let revision = queue(&db, "unit")?.revision;
    mutate(
        &mut db,
        Action::Cancel {
            unit: "unit".into(),
            revision,
            id: again.message.ok_or(Error::NotFound)?,
        },
        false,
    )?;
    assert_eq!(attempts(&db, "unit")?.len(), 1);
    native.attempt = left.id;
    assert!(!confirmed(&mut db, native)?);
    assert_eq!(queue(&db, "unit")?.messages[0].status, "delivery_unknown");
    Ok(())
}

#[test]
fn an_unconfirmed_message_is_read_again_after_the_receipt_reader_improves() -> Result<()> {
    let mut db = database()?;
    let attempt = native_attempt(&mut db, "water the garden")?;
    db.execute(
        "UPDATE delivery_attempts SET payload=json_set(payload,'$.receipt_cursor',json('{\"offset\":900,\"skipping\":false}'))",
        [],
    )?;
    let source = attempt.source.clone().ok_or(Error::NotFound)?;
    let position = |db: &Connection| -> Result<u64> {
        Ok(attempts(db, "unit")?[0].receipt_position(&source).offset)
    };
    assert_eq!(position(&db)?, source.offset);
    for (offset, moved) in [(500, true), (400, false), (600, true)] {
        let progress = Request::ReceiptProgress {
            attempt: attempt.id.clone(),
            cursor: ReceiptCursor::at(offset, false),
        };
        assert!(matches!(apply(&mut db, progress, 1001)?, Reply::Updated(done) if done == moved));
    }
    assert_eq!(position(&db)?, 600);
    Ok(())
}

#[test]
fn a_record_belongs_to_the_newest_identical_message_sent_before_it() -> Result<()> {
    for (sent_at, first_status, second_status) in [
        (100, "delivery_unknown", "delivered"),
        (101, "delivered", "delivery_unknown"),
    ] {
        let mut db = database()?;
        let first = native_attempt(&mut db, "continue")?;
        expire_receipt(&mut db, &first)?;
        let second = native_attempt(&mut db, "continue")?;
        expire_receipt(&mut db, &second)?;
        db.execute(
            "UPDATE delivery_attempts SET payload=json_set(payload,'$.source.offset',?1) WHERE id=?2",
            params![sent_at, second.id],
        )?;
        let record = |attempt: &Attempt, id: &str| {
            let mut native = evidence(attempt);
            native.native_id = id.into();
            native
        };
        let taken = confirmed(&mut db, record(&first, "native"))?;
        assert_eq!(taken, first_status == "delivered");
        assert_eq!(confirmed(&mut db, record(&second, "native"))?, !taken);
        assert!(!confirmed(&mut db, record(&first, "same-message-again"))?);
        let saved = queue(&db, "unit")?;
        let statuses: Vec<_> = saved.messages.iter().map(|row| &*row.status).collect();
        assert_eq!(statuses, [first_status, second_status]);
    }
    Ok(())
}

use super::super::controls::{self, STARTUP_HOLD};

fn answer_startup(
    db: &mut Connection,
    fingerprint: &str,
    choice: usize,
    now: u64,
) -> Result<controls::Step> {
    answer_dialog(db, None, fingerprint, choice, now)
}

fn answer_dialog(
    db: &mut Connection,
    session: Option<&str>,
    fingerprint: &str,
    choice: usize,
    now: u64,
) -> Result<controls::Step> {
    let Reply::Accepted { operation, .. } = mutate(
        db,
        Action::Control {
            conversation_revision: None,
            unit: "unit".into(),
            launch: "launch".into(),
            session: session.map(String::from),
            kind: "dialog".into(),
            choice: Some(choice),
            fingerprint: Some(fingerprint.into()),
        },
        false,
    )?
    else {
        return Err(Error::NotFound);
    };
    apply(db, Request::Arm(operation.clone()), now)?;
    let proof = intent_request(None, "terminal");
    let mut fence = proof.fence;
    fence.session = session.map(String::from);
    let step = controls::Step {
        move_trust: None,
        id: String::new(),
        operation,
        fence,
        kind: "dialog".into(),
        fingerprint: fingerprint.into(),
        choice: Some(choice),
        key: "Enter".into(),
        position: Some(choice),
        process: proof.process,
        pane: proof.pane,
        confirmed: false,
        created_at: 0,
        source: None,
        turn_token: None,
        startup_trust: session.is_none(),
        conversation_revision: None,
        bound_session: None,
    };
    let Reply::Result(saved) = apply(
        db,
        Request::Control(controls::Request::Intent(Box::new(step))),
        now,
    )?
    else {
        return Err(Error::NotFound);
    };
    Ok(serde_json::from_value(saved)?)
}

fn starting() -> Result<(Connection, String)> {
    let mut db = database()?;
    db.execute("UPDATE units SET session_id=NULL", [])?;
    let question = json!({"observation":{"blocked":{"kind":"question"}}}).to_string();
    db.execute(
        "UPDATE runtime_observations SET session=NULL,data=?1",
        [question],
    )?;
    let message = enqueue(&mut db, "after the question")?;
    Ok((db, message))
}

fn started(db: &Connection) -> Result<()> {
    db.execute("UPDATE units SET session_id='session'", [])?;
    db.execute(
        "UPDATE runtime_observations SET session='session',data='{\"complete\":true}'",
        [],
    )?;
    Ok(())
}

fn released(db: &mut Connection, message: &str, now: u64) -> Result<bool> {
    let intent = intent_request(Some(message.into()), "terminal");
    let reply = apply(db, Request::Intent(Box::new(intent)), now)?;
    Ok(matches!(reply, Reply::Attempt(Some(_))))
}

#[test]
fn an_unconfirmed_startup_answer_holds_the_queue_for_a_bounded_time() -> Result<()> {
    let (mut db, message) = starting()?;
    answer_startup(&mut db, "first", 1, 1000)?;
    started(&db)?;
    assert!(!released(&mut db, &message, 1000)?);
    assert!(!released(&mut db, &message, 999 + STARTUP_HOLD)?);
    assert!(released(&mut db, &message, 1000 + STARTUP_HOLD)?);
    Ok(())
}

#[test]
fn an_unsent_startup_answer_releases_the_queue_at_once() -> Result<()> {
    let (mut db, message) = starting()?;
    let step = answer_startup(&mut db, "first", 1, 1000)?;
    let unsent = || Request::Control(controls::Request::Unsent(step.id.clone()));
    assert!(matches!(
        apply(&mut db, unsent(), 1000)?,
        Reply::Updated(true)
    ));
    assert!(matches!(
        apply(&mut db, unsent(), 1000)?,
        Reply::Updated(false)
    ));
    let outcome: String = db.query_row(
        "SELECT outcome FROM operations WHERE id=?1",
        [&step.operation],
        |row| row.get(0),
    )?;
    assert_eq!(outcome, "not_attempted");
    started(&db)?;
    assert!(released(&mut db, &message, 1000)?);
    Ok(())
}

#[test]
fn a_repeated_startup_answer_replaces_the_uncertain_one() -> Result<()> {
    let (mut db, message) = starting()?;
    let first = answer_startup(&mut db, "first", 1, 1000)?;
    let again = answer_startup(&mut db, "first", 2, 1000 + STARTUP_HOLD)?;
    let mut confirm = |step: &controls::Step| {
        let request = controls::Request::Confirm {
            id: step.id.clone(),
            fence: step.fence.clone(),
        };
        apply(&mut db, Request::Control(request), 1001 + STARTUP_HOLD)
    };
    assert!(matches!(confirm(&first)?, Reply::Updated(false)));
    assert!(matches!(confirm(&again)?, Reply::Updated(true)));
    let retry = controls::Request::Find {
        unit: "unit".into(),
        launch: "launch".into(),
        session: None,
        kind: "dialog".into(),
        fingerprint: "first".into(),
        choice: Some(2),
    };
    let Reply::Result(found) = apply(&mut db, Request::Control(retry), 1001 + STARTUP_HOLD)? else {
        return Err(Error::NotFound);
    };
    assert_eq!(found["id"], json!(again.id));
    assert_eq!(found["confirmed"], true);
    started(&db)?;
    assert!(released(&mut db, &message, 1001 + STARTUP_HOLD)?);
    assert!(!released(&mut db, &message, 1001 + STARTUP_HOLD)?);
    Ok(())
}

#[test]
fn a_codex_launch_that_took_input_has_no_startup_dialogs() -> Result<()> {
    for (prompt, typed_at, holds) in [
        (None, None, true),
        (None, Some(999.5), true),
        (None, Some(1000.5), false),
        (Some("inspect the project"), None, false),
    ] {
        let mut db = database()?;
        db.execute_batch("UPDATE runtime_observations SET runtime='codex',data='{\"observation\":{\"blocked\":{\"kind\":\"question\"}}}'")?;
        let evidence = crate::units::SessionEvidence::StartingTranscript {
            path: "/fixture/rollout".into(),
            device: 1,
            inode: 2,
        };
        db.execute(
            "INSERT INTO unit_session_bindings VALUES('launch','session',?1)",
            [serde_json::to_string(&evidence)?],
        )?;
        db.execute(
            "INSERT INTO unit_launch_specs VALUES('launch',?1)",
            [json!({"runtime":"codex","launch":{"prompt":prompt}}).to_string()],
        )?;
        if let Some(ts) = typed_at {
            db.execute(
                "INSERT INTO runtime_transcript_events VALUES('unit','launch','typed',?1,0)",
                [json!({"kind":"user","ts":ts}).to_string()],
            )?;
        }
        let step = answer_dialog(&mut db, Some("session"), "approval", 1, 1001)?;
        assert_eq!(step.holds_queue(1001), holds, "{prompt:?} {typed_at:?}");
    }
    Ok(())
}
