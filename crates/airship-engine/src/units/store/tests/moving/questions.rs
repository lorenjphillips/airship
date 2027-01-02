use super::*;
use crate::delivery::{self, Reply, Request, store::apply};
use moves::{State, store::transition::finish};

fn origin() -> Result<Connection> {
    let (db, unit) = established()?;
    db.execute(
        "INSERT INTO decisions(id,host,asker_key,asker_kind,asker,question,recommendation,options,context,status,revision,created_at,updated_at,delivery)
         VALUES('q','local',?1,'unit',?2,'Which port?','8080','[]','','open',1,1000,1000,'pane')",
        params![format!("unit:{}",unit.id), question(&unit.id,"q")["input"]["asker"].to_string()],
    )?;
    Ok(db)
}

fn host(name: &str) -> Result<Connection> {
    let db = move_database()?;
    db.execute("UPDATE meta SET host_identity=?1", [name])?;
    Ok(db)
}

fn questions(db: &Connection) -> Result<Vec<crate::decisions::Decision>> {
    storage::read_decisions(db, std::time::Instant::now(), 4096)
}

fn transfer(from: &mut Connection, to: &mut Connection, outcome: State) -> Result<Vec<Value>> {
    let unit = open_units(from)?.remove(0);
    let mut create = move_request(&unit);
    create.binding.id = crate::units::new_launch_id()?;
    create.binding.source = unit.host.clone();
    create.driver.host = unit.host.clone();
    create.binding.destination =
        to.query_row("SELECT host_identity FROM meta", [], |row| row.get(0))?;
    create.binding.destination_generation = "generation".into();
    create.spec["strategy"] = json!("fresh");
    let moves::Reply::Record(mut src) =
        moves::store::apply(from, moves::Request::Create(Box::new(create)), 1003)?
    else {
        return Err(Error::NotFound);
    };
    let binding = &src.binding;
    from.execute("UPDATE units SET phase='stopped' WHERE id=?1", [&unit.id])?;
    let mark = moves::Request::Decisions {
        id: binding.id.clone(),
        driver: src.driver.clone(),
        restore: false,
    };
    moves::store::apply(from, mark, 1004)?;
    let moves::Reply::Carry(carry) = moves::store::apply(
        from,
        moves::Request::Carry {
            id: binding.id.clone(),
        },
        1005,
    )?
    else {
        return Err(Error::NotFound);
    };
    let mut dst = import_again(to, &src)?;
    dst.state = outcome;
    let tx = to.transaction()?;
    for now in [1010, 1011] {
        move_hooks::import_carry(&tx, &src, &carry, now)?;
    }
    if outcome == State::Committed {
        let launch = crate::units::new_launch_id()?;
        let mut spec = unit.spec;
        spec.launch.session_id = Some(launch.clone());
        spec.launch.resume_id = None;
        let (intent, _) =
            move_hooks::move_launch(&tx, &src, &dst.name, &launch, &spec, false, 1012)?;
        tx.commit()?;
        receive(to, from, &intent)?;
        let tx = to.transaction()?;
        move_hooks::decisions(&tx, binding, true, 1013)?;
        move_hooks::decisions(&tx, binding, true, 1014)?;
        finish(&tx, &dst, 1014)?;
        tx.commit()?;
        src.state = State::Released;
    } else {
        if carry
            .decisions
            .iter()
            .any(|q| q["moving_from_status"] == "answered")
        {
            move_hooks::decisions(&tx, binding, true, 1013)?;
            assert_eq!(questions(&tx)?[0].status, "answered");
        }
        tx.commit()?;
        let tx = to.transaction()?;
        finish(&tx, &dst, 1014)?;
        tx.commit()?;
        let tx = from.transaction()?;
        move_hooks::decisions(&tx, binding, true, 1015)?;
        tx.execute("UPDATE units SET phase='live' WHERE id=?1", [&unit.id])?;
        tx.commit()?;
        src.state = State::RolledBack;
    }
    let tx = from.transaction()?;
    finish(&tx, &src, 1016)?;
    tx.commit()?;
    Ok(carry.decisions)
}

fn answer(db: &mut Connection, id: &str) -> Result<()> {
    let request = Request::Mutate(Box::new(delivery::Mutation {
        authorization: Authorization {
            principal_key: "operator".into(),
            asker_key: "operator".into(),
            policy_revision: 0,
            inspect: InspectionScope::Operator,
        },
        generation: "generation".into(),
        key: RequestKey::generate(1020)?,
        action: delivery::Action::Answer {
            id: id.into(),
            text: None,
            accept: true,
            choose: None,
        },
        dry_run: false,
        answered_by: None,
    }));
    let Reply::Accepted { operation, .. } = apply(db, request, 1020)? else {
        return Err(Error::NotFound);
    };
    apply(db, Request::Arm(operation), 1020)?;
    Ok(())
}

fn answer_once(db: &mut Connection) -> Result<()> {
    answer(db, "q")?;
    assert!(matches!(
        answer(db, "q"),
        Err(Error::DeliveryCode("already_answered"))
    ));
    deliver_once(db)
}

fn deliver_once(db: &mut Connection) -> Result<()> {
    let unit = open_units(db)?.remove(0);
    let process = snapshot(db)?
        .launches
        .into_iter()
        .find(|l| l.id == unit.launch_id)
        .and_then(|l| l.root)
        .ok_or(Error::NotFound)?;
    db.execute("INSERT OR REPLACE INTO runtime_observations VALUES(?1,?2,?3,?4,?5,0,'{\"complete\":true}')",
        params![unit.id, unit.launch_id, unit.session_id, unit.spec.runtime, storage::db(unit.revision)?])?;
    let intent = delivery::Intent {
        fence: crate::observations::Fence {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            session: unit.session_id.clone(),
            unit_revision: unit.revision,
            revision: 0,
        },
        channel: "Stop".into(),
        source: Some(delivery::Source {
            path: "/fixture/session.jsonl".into(),
            device: 1,
            inode: 2,
            offset: 0,
        }),
        process,
        pane: unit.pane.ok_or(Error::NotFound)?,
        socket: "fixture".into(),
        runtime: unit.spec.runtime,
        receipt_rule: delivery::ReceiptRule::Exact,
        attachments: vec![],
        native_text: None,
        message: None,
        control: None,
        turn: None,
    };
    let Reply::Attempt(Some(attempt)) = apply(db, Request::Intent(Box::new(intent.clone())), 1021)?
    else {
        return Err(Error::NotFound);
    };
    assert_eq!(attempt.decisions, ["q"]);
    assert!(!questions(db)?[0].delivered);
    assert!(matches!(
        move_hooks::require_settled_delivery(db, &unit.id),
        Err(Error::DeliveryCode("busy"))
    ));
    let receipt = delivery::Evidence {
        attempt: attempt.id,
        unit: unit.id,
        launch: unit.launch_id,
        session: unit.session_id.ok_or(Error::NotFound)?,
        source: attempt.source,
        native_id: "fixture-ack".into(),
        ts: attempt.created_at as f64,
        text: attempt.text,
        native_body: None,
        user: true,
        token: None,
    };
    assert!(matches!(
        apply(db, Request::Confirm(Box::new(receipt)), 1022)?,
        Reply::Updated(true)
    ));
    assert!(matches!(
        apply(db, Request::Intent(Box::new(intent)), 1023)?,
        Reply::Attempt(None)
    ));
    assert!(questions(db)?[0].delivered);
    Ok(())
}

#[test]
fn open_question_returns_to_its_asker() -> Result<()> {
    let (mut a, mut b) = (origin()?, host("remote")?);
    transfer(&mut a, &mut b, State::Committed)?;
    assert!(matches!(
        answer(&mut a, "q"),
        Err(Error::DeliveryCode("decision_moving"))
    ));
    transfer(&mut b, &mut a, State::Committed)?;
    assert!(matches!(
        answer(&mut b, "q"),
        Err(Error::DeliveryCode("decision_moving"))
    ));
    answer_once(&mut a)
}

#[test]
fn aborted_return_restores_the_old_copy_before_retry() -> Result<()> {
    let (mut a, mut b) = (origin()?, host("remote")?);
    transfer(&mut a, &mut b, State::Committed)?;
    let before = questions(&a)?;
    for outcome in [State::Aborted, State::Expired] {
        transfer(&mut b, &mut a, outcome)?;
        assert_eq!(questions(&a)?, before);
        assert_eq!(questions(&b)?[0].status, "open");
    }
    transfer(&mut b, &mut a, State::Committed)?;
    answer_once(&mut a)
}

#[test]
fn third_host_answer_stays_final_through_former_hosts() -> Result<()> {
    let (mut a, mut b, mut c) = (origin()?, host("remote")?, host("third")?);
    transfer(&mut a, &mut b, State::Committed)?;
    transfer(&mut b, &mut c, State::Committed)?;
    answer_once(&mut c)?;
    let final_answer = questions(&c)?;
    assert!(transfer(&mut c, &mut b, State::Committed)?.is_empty());
    assert!(transfer(&mut b, &mut c, State::Aborted)?.is_empty());
    assert_eq!(questions(&b)?[0].status, "resolved");
    assert!(matches!(
        answer(&mut b, "q"),
        Err(Error::DeliveryCode("already_answered"))
    ));
    assert!(transfer(&mut b, &mut a, State::Committed)?.is_empty());
    assert_eq!(questions(&a)?[0].status, "resolved");
    assert!(matches!(
        answer(&mut a, "q"),
        Err(Error::DeliveryCode("already_answered"))
    ));
    assert!(transfer(&mut a, &mut c, State::Committed)?.is_empty());
    assert_eq!(questions(&c)?, final_answer);
    Ok(())
}

#[test]
fn stale_import_preserves_terminal_questions_and_answers() -> Result<()> {
    for status in ["answered", "delivered", "resolved"] {
        let (mut a, mut b) = (origin()?, host("remote")?);
        transfer(&mut a, &mut b, State::Committed)?;
        match status {
            "answered" => answer(&mut b, "q")?,
            "delivered" => answer_once(&mut b)?,
            _ => {
                b.execute("UPDATE decisions SET status='resolved' WHERE id='q'", [])?;
            }
        }
        let before = questions(&b)?;
        let carried = transfer(&mut b, &mut a, State::Committed)?;
        if status == "answered" {
            assert_eq!(carried[0]["answer"], json!(before[0].answer));
            b.execute(
                "UPDATE decisions SET status='answered',moving_from_status=NULL,moving_to=NULL,
                 revision=?1,updated_at=?2 WHERE id='q'",
                params![
                    storage::db(before[0].revision)?,
                    storage::db(before[0].updated_at)?
                ],
            )?;
        } else {
            assert!(carried.is_empty());
        }
        let unit = open_units(&a)?.remove(0);
        stale_import(&mut a, &mut b, question(&unit.id, "q"))?;
        assert_eq!(questions(&b)?, before);
    }
    Ok(())
}

#[test]
fn carry_ignores_history_and_an_old_copy_bound_for_the_same_host() -> Result<()> {
    let mut a = origin()?;
    let mut b = host("remote")?;
    a.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10001)
         INSERT INTO decisions SELECT 'past-'||i,host,asker_key,asker_kind,asker,question,
                recommendation,options,context,'resolved',1,1,1,NULL,NULL,NULL,delivery,
                0,NULL,NULL,NULL,NULL FROM n CROSS JOIN decisions WHERE id='q';
         UPDATE decisions SET status='moving',moving_from_status='open',moving_to='remote'
         WHERE id='past-1';",
    )?;
    a.progress_handler(20000, Some(|| true))?;
    let carry = transfer(&mut a, &mut b, State::Aborted)?;
    assert_eq!(carry.len(), 1);
    assert_eq!(carry[0]["id"], "q");
    a.progress_handler(0, None::<fn() -> bool>)?;
    assert!(matches!(
        answer(&mut a, "past-1"),
        Err(Error::DeliveryCode("decision_moving"))
    ));
    assert!(questions(&b)?.is_empty());
    Ok(())
}

fn stale_import(a: &mut Connection, b: &mut Connection, copy: Value) -> Result<()> {
    let unit = open_units(a)?.remove(0);
    let source = create_source(a, &unit)?;
    let dst = import_again(b, &source)?;
    let carry = moves::Carry {
        steps: vec![],
        decisions: vec![copy],
        remote_reported: vec![],
    };
    let tx = b.transaction()?;
    move_hooks::import_carry(&tx, &source, &carry, 1030)?;
    move_hooks::decisions(&tx, &source.binding, true, 1031)?;
    finish(&tx, &dst, 1032)?;
    tx.commit()?;
    Ok(())
}

#[test]
fn older_source_cannot_reopen_a_third_hosts_delivered_question() -> Result<()> {
    for equal in [false, true] {
        let (mut a, mut b, mut c) = (origin()?, host("remote")?, host("third")?);
        let mut stale = transfer(&mut a, &mut b, State::Committed)?.remove(0);
        transfer(&mut b, &mut c, State::Committed)?;
        let held = questions(&b)?;
        assert!(held[0].revision > stale["revision"].as_u64().ok_or(Error::NotFound)?);
        answer_once(&mut c)?;
        assert!(transfer(&mut c, &mut a, State::Committed)?.is_empty());
        stale["input"]["action"] = json!({"kind":"fixture"});
        if equal {
            stale["revision"] = json!(held[0].revision);
        }
        stale_import(&mut a, &mut b, stale)?;
        assert_eq!(questions(&b)?, held);
        assert!(matches!(
            answer(&mut b, "q"),
            Err(Error::DeliveryCode("decision_moving"))
        ));
        assert!(questions(&c)?[0].delivered);
    }
    Ok(())
}

fn only_delivery(from: &mut Connection, to: &mut Connection) -> Result<()> {
    let original = questions(from)?.remove(0);
    transfer(from, to, State::Committed)?;
    let queued = questions(to)?.remove(0);
    assert_eq!(queued.status, "answered");
    assert_eq!(queued.answer, original.answer);
    assert_eq!(queued.answered_at, original.answered_at);
    assert_eq!(queued.answered_by, original.answered_by);
    assert!(!queued.delivered);
    deliver_once(to)?;
    let former = questions(from)?.remove(0);
    assert_eq!(former.status, "moving");
    assert!(!former.delivered);
    assert!(
        matches!(apply(from, Request::WorkUnits, 1024)?, Reply::PendingUnits(ids) if ids.is_empty())
    );
    Ok(())
}

#[test]
fn queued_answer_follows_the_unit_once() -> Result<()> {
    let (mut a, mut b) = (origin()?, host("remote")?);
    answer(&mut a, "q")?;
    only_delivery(&mut a, &mut b)?;
    let (mut a, mut b) = (origin()?, host("remote")?);
    answer(&mut a, "q")?;
    transfer(&mut a, &mut b, State::Committed)?;
    only_delivery(&mut b, &mut a)?;
    for abort in [false, true] {
        let (mut a, mut b) = (origin()?, host("remote")?);
        transfer(&mut a, &mut b, State::Committed)?;
        answer(&mut b, "q")?;
        if abort {
            let before = questions(&a)?;
            transfer(&mut b, &mut a, State::Aborted)?;
            assert_eq!(questions(&a)?, before);
            assert_eq!(questions(&b)?[0].status, "answered");
        }
        only_delivery(&mut b, &mut a)?;
    }
    Ok(())
}

#[test]
fn rollback_restores_queued_delivery_on_the_source() -> Result<()> {
    for outcome in [State::Aborted, State::Expired] {
        let (mut a, mut b) = (origin()?, host("remote")?);
        answer(&mut a, "q")?;
        transfer(&mut a, &mut b, outcome)?;
        assert!(questions(&b)?.is_empty());
        if outcome == State::Expired {
            deliver_once(&mut a)?;
        } else {
            transfer(&mut a, &mut b, State::Committed)?;
            let before = questions(&a)?;
            transfer(&mut b, &mut a, outcome)?;
            assert_eq!(questions(&a)?, before);
            deliver_once(&mut b)?;
        }
    }
    Ok(())
}

#[test]
fn reopen_adopts_only_a_previous_builds_freeze() -> Result<()> {
    let mut db = origin()?;
    let unit = open_units(&db)?.remove(0);
    let mut source = create_source(&mut db, &unit)?;
    db.execute_batch(
        "DROP TABLE move_decision_exports;
         UPDATE decisions SET moving_from_status=status,status='moving',moving_to='remote',
         revision=revision+1 WHERE id='q';",
    )?;
    let path = std::env::temp_dir().join(format!("airship-move-{}.sqlite", random_hex(16)?));
    db.execute("VACUUM INTO ?1", [path.to_str().ok_or(Error::NotFound)?])?;
    let reopen = || -> Result<Connection> {
        let mut db = storage::open_connection(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.execute_batch("PRAGMA foreign_keys=ON")?;
        let tx = db.transaction()?;
        storage::initialize_schema(&tx)?;
        tx.commit()?;
        Ok(db)
    };
    let mut db = reopen()?;
    let carry = storage::moving_decisions(&db, &source.binding)?;
    assert_eq!(carry.len(), 1);
    assert_eq!(carry[0].id, "q");
    let tx = db.transaction()?;
    move_hooks::decisions(&tx, &source.binding, true, 1010)?;
    source.state = State::RolledBack;
    finish(&tx, &source, 1011)?;
    tx.commit()?;
    assert_eq!(questions(&db)?[0].status, "open");

    db.execute("UPDATE decisions SET moving_from_status=status,status='moving',moving_to='remote' WHERE id='q'",[])?;
    let mut create = move_request(&open_units(&db)?.remove(0));
    create.binding.id = "empty-freeze".into();
    let binding = create.binding.clone();
    moves::store::apply(&mut db, moves::Request::Create(Box::new(create)), 1012)?;
    let tx = db.transaction()?;
    move_hooks::decisions(&tx, &binding, false, 1013)?;
    tx.commit()?;
    drop(db);
    let mut db = reopen()?;
    assert!(storage::moving_decisions(&db, &binding)?.is_empty());
    let tx = db.transaction()?;
    move_hooks::decisions(&tx, &binding, true, 1014)?;
    tx.commit()?;
    assert_eq!(questions(&db)?[0].status, "moving");
    drop(db);
    std::fs::remove_file(path)?;
    Ok(())
}
