use super::*;
use crate::delivery::store::tests::{answer, evidence, intent_request, mutate};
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

fn assert_moving<T>(result: Result<T>) {
    assert!(matches!(
        result,
        Err(Error::DeliveryCode("decision_moving"))
    ));
}

fn freeze(source: &moves::Record) -> moves::Request {
    moves::Request::Decisions {
        id: source.binding.id.clone(),
        driver: source.driver.clone(),
        restore: false,
    }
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
    moves::store::apply(from, freeze(&src), 1004)?;
    let request = moves::Request::Carry {
        id: binding.id.clone(),
    };
    let moves::Reply::Carry(carry) = moves::store::apply(from, request, 1005)? else {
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
        tx.commit()?;
        if !carry.decisions.is_empty() {
            assert_moving(answer(to, "q"));
        }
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
        src.state = State::RolledBack;
    }
    let tx = to.transaction()?;
    finish(&tx, &dst, 1014)?;
    tx.commit()?;
    if src.state == State::RolledBack {
        let tx = from.transaction()?;
        move_hooks::decisions(&tx, binding, true, 1015)?;
        tx.execute("UPDATE units SET phase='live' WHERE id=?1", [&unit.id])?;
        tx.commit()?;
    }
    let tx = from.transaction()?;
    finish(&tx, &src, 1016)?;
    tx.commit()?;
    Ok(carry.decisions)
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
        process,
        pane: unit.pane.ok_or(Error::NotFound)?,
        runtime: unit.spec.runtime,
        ..intent_request(None, "Stop")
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
        unit: unit.id,
        launch: unit.launch_id,
        session: unit.session_id.ok_or(Error::NotFound)?,
        ..evidence(&attempt)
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
    assert_moving(answer(&mut a, "q"));
    transfer(&mut b, &mut a, State::Committed)?;
    assert_moving(answer(&mut b, "q"));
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
        if status == "answered" {
            a.execute("UPDATE decisions SET delivery='poll' WHERE id='q'", [])?;
        }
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
    for delivered in [false, true] {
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
        if delivered {
            a.execute(
                "UPDATE decisions SET status='answered',answer='ok',answered_at=2,delivered=1,
                delivered_at=3,delivered_via='pane' WHERE status='resolved'",
                [],
            )?;
        }
        a.progress_handler(20000, Some(|| true))?;
        let carry = transfer(&mut a, &mut b, State::Aborted)?;
        assert_eq!(carry.len(), 1);
        assert_eq!(carry[0]["id"], "q");
        a.progress_handler(0, None::<fn() -> bool>)?;
        assert_moving(answer(&mut a, "past-1"));
        assert!(questions(&b)?.is_empty());
    }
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
        assert_moving(answer(&mut b, "q"));
        assert!(questions(&c)?[0].delivered);
    }
    Ok(())
}

#[test]
fn queued_answer_blocks_creation_until_the_receipt() -> Result<()> {
    let (mut a, mut b) = (origin()?, host("remote")?);
    answer(&mut a, "q")?;
    let unit = open_units(&a)?.remove(0);
    assert!(matches!(
        create_source(&mut a, &unit),
        Err(Error::DeliveryCode("busy"))
    ));
    deliver_once(&mut a)?;
    assert!(transfer(&mut a, &mut b, State::Committed)?.is_empty());
    assert!(questions(&b)?.is_empty());
    Ok(())
}

#[test]
fn lease_refuses_answers_before_freeze_and_freeze_checks_delivery_again() -> Result<()> {
    use delivery::Action;
    let mut db = origin()?;
    let unit = open_units(&db)?.remove(0);
    let src = create_source(&mut db, &unit)?;
    assert_moving(answer(&mut db, "q"));
    for action in [
        Action::AnswerBatch {
            ids: vec!["q".into()],
            asker: None,
        },
        Action::HostApproved {
            id: "q".into(),
            revision: 1,
            inventory_key: "fixture".into(),
            check: json!({}),
        },
        Action::SettingsApproved {
            id: "q".into(),
            revision: 1,
            key: "fixture".into(),
            pushed: vec![],
            pending: vec![],
        },
    ] {
        assert_moving(mutate(&mut db, action, false));
    }
    db.execute(
        "UPDATE decisions SET status='answered',answer='ok',answered_at=1004 WHERE id='q'",
        [],
    )?;
    assert!(matches!(
        moves::store::apply(&mut db, freeze(&src), 1005),
        Err(Error::DeliveryCode("busy"))
    ));
    assert_eq!(questions(&db)?[0].status, "answered");
    Ok(())
}

#[test]
fn poll_answer_survives_a_return_and_an_aborted_return() -> Result<()> {
    for return_home in [false, true] {
        let (mut a, mut b) = (origin()?, host("remote")?);
        a.execute("UPDATE decisions SET delivery='poll' WHERE id='q'", [])?;
        answer(&mut a, "q")?;
        let original = questions(&a)?.remove(0);
        transfer(&mut a, &mut b, State::Committed)?;
        let current = if return_home {
            let before = questions(&a)?;
            for outcome in [State::Aborted, State::Expired] {
                transfer(&mut b, &mut a, outcome)?;
                assert_eq!(questions(&a)?, before);
                let restored = questions(&b)?.remove(0);
                assert_eq!(restored.status, "answered");
                assert_eq!(restored.answer, original.answer);
            }
            transfer(&mut b, &mut a, State::Committed)?;
            &mut a
        } else {
            &mut b
        };
        let saved = questions(current)?.remove(0);
        assert_eq!(saved.status, "answered");
        assert_eq!(saved.answered_at, original.answered_at);
        assert_eq!(saved.answered_by, original.answered_by);
        assert!(!saved.delivered);
        let Reply::Result(value) = apply(current, Request::Poll("q".into()), 1030)? else {
            return Err(Error::NotFound);
        };
        assert_eq!(value["answer"], original.input.recommendation);
        assert_eq!(value["delivered"], true);
    }
    Ok(())
}

#[test]
fn reopen_adopts_only_a_previous_builds_freeze() -> Result<()> {
    use moves::{
        Evidence,
        Phase::{Freeze, Quiesce},
        State::{Frozen, Quiescing},
    };
    for status in ["resolved", "open", "answered"] {
        let mut db = origin()?;
        let unit = open_units(&db)?.remove(0);
        let lease = create_source(&mut db, &unit)?;
        let mut source = advance(&mut db, &lease, Quiesce, Quiescing, Evidence::None)?;
        db.execute_batch(
            "INSERT INTO decisions SELECT 'stale',host,asker_key,asker_kind,asker,question,
                recommendation,options,context,'moving',1,1000,1003,NULL,NULL,NULL,delivery,
                0,NULL,NULL,'open','remote' FROM decisions WHERE id='q';",
        )?;
        if status != "resolved" {
            intent(&mut db, &source, Freeze, Frozen, Evidence::None)?;
            moves::store::apply(&mut db, freeze(&source), 1009)?;
            if status == "answered" {
                db.execute("UPDATE decisions SET moving_from_status='answered',answer='ok',answered_at=1005 WHERE id='q'", [])?;
            }
        } else {
            db.execute("UPDATE decisions SET status='resolved' WHERE id='q'", [])?;
        }
        db.execute_batch("DROP TABLE move_decision_exports;")?;
        let path = std::env::temp_dir().join(format!("airship-move-{}.sqlite", random_hex(16)?));
        db.execute("VACUUM INTO ?1", [path.to_str().ok_or(Error::NotFound)?])?;
        let reopen = || -> Result<Connection> {
            let mut db =
                storage::open_connection(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            db.execute_batch("PRAGMA foreign_keys=ON")?;
            let tx = db.transaction()?;
            storage::initialize_schema(&tx)?;
            tx.commit()?;
            Ok(db)
        };
        let mut db = reopen()?;
        let adopted = storage::moving_decisions(&db, &source.binding);
        if status == "answered" {
            assert!(matches!(adopted, Err(Error::DeliveryCode("busy"))));
        } else if status == "open" {
            let carry = adopted?;
            assert_eq!(carry.len(), 1);
            assert_eq!(carry[0].id, "q");
        } else {
            assert!(adopted?.is_empty());
            moves::store::apply(&mut db, freeze(&source), 1009)?;
            assert!(storage::moving_decisions(&db, &source.binding)?.is_empty());
        }
        let tx = db.transaction()?;
        move_hooks::decisions(&tx, &source.binding, true, 1010)?;
        source.state = State::RolledBack;
        finish(&tx, &source, 1011)?;
        tx.commit()?;
        assert_eq!(questions(&db)?[1].status, "moving");
        assert_eq!(questions(&db)?[0].status, status);

        db.execute("UPDATE decisions SET moving_from_status=status,status='moving',moving_to='remote' WHERE id='q'", [])?;
        let mut create = move_request(&open_units(&db)?.remove(0));
        create.binding.id = "empty-freeze".into();
        let request = moves::Request::Create(Box::new(create));
        let moves::Reply::Record(next) = moves::store::apply(&mut db, request, 1012)? else {
            return Err(Error::NotFound);
        };
        moves::store::apply(&mut db, freeze(&next), 1013)?;
        let binding = next.binding;
        drop(db);
        let mut db = reopen()?;
        assert!(storage::moving_decisions(&db, &binding)?.is_empty());
        let tx = db.transaction()?;
        move_hooks::decisions(&tx, &binding, true, 1014)?;
        tx.commit()?;
        assert_eq!(questions(&db)?[0].status, "moving");
        drop(db);
        std::fs::remove_file(path)?;
    }
    Ok(())
}
