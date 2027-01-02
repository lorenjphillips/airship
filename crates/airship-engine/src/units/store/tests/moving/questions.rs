use super::*;
use crate::delivery::store::{answer, evidence, intent_request};
use crate::delivery::{self, Reply, Request, store::apply};
use moves::{
    Evidence, Phase, State,
    store::{apply as run, transition::finish},
};

fn origin() -> Result<Connection> {
    let (db, unit) = established()?;
    db.execute(
        "INSERT INTO decisions(id,host,asker_key,asker_kind,asker,question,recommendation,options,context,status,revision,created_at,updated_at,delivery)
         VALUES('q','local',?1,'unit',?2,'Which port?','8080','[]','','open',1,1000,1000,'pane')",
        params![format!("unit:{}",unit.id), question(&unit.id,"q")["input"]["asker"].to_string()],
    )?;
    Ok(db)
}

pub(crate) fn host(name: &str) -> Result<Connection> {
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

fn decisions(source: &moves::Record, restore: bool) -> moves::Request {
    moves::Request::Decisions {
        id: source.binding.id.clone(),
        driver: source.driver.clone(),
        restore,
    }
}

fn carry(db: &mut Connection, source: &moves::Record) -> Result<moves::Carry> {
    let request = moves::Request::Carry {
        id: source.binding.id.clone(),
    };
    let moves::Reply::Carry(carry) = run(db, request, 1005)? else {
        return Err(Error::NotFound);
    };
    Ok(carry)
}

fn stage(from: &mut Connection, to: &mut Connection) -> Result<(moves::Record, moves::Record)> {
    let unit = open_units(from)?.remove(0);
    let mut create = move_request(&unit);
    create.binding.id = crate::units::new_launch_id()?;
    create.binding.source = unit.host.clone();
    create.driver.host = unit.host.clone();
    create.binding.destination =
        to.query_row("SELECT host_identity FROM meta", [], |row| row.get(0))?;
    create.binding.source_generation =
        from.query_row("SELECT generation FROM meta", [], |row| row.get(0))?;
    create.binding.destination_generation =
        to.query_row("SELECT generation FROM meta", [], |row| row.get(0))?;
    create.spec["strategy"] = json!("fresh");
    let moves::Reply::Record(src) =
        run(from, moves::Request::Create(Box::new(create.clone())), 1003)?
    else {
        return Err(Error::NotFound);
    };
    from.execute("UPDATE units SET phase='stopped' WHERE id=?1", [&unit.id])?;
    run(from, decisions(&src, false), 1004)?;
    create.role = moves::Role::Destination;
    create.spec = src.spec.clone();
    let moves::Reply::Record(reserved) = run(to, moves::Request::Create(Box::new(create)), 1005)?
    else {
        return Err(Error::NotFound);
    };
    let manifest = Evidence::Manifest {
        sha256: "a".repeat(64),
        freeze: moves::FreezeProof {
            launch: unit.launch_id,
            process_identity: "fixture".into(),
            source_stopped_at: 1003,
            session_quiescent_at: 1004,
            stopped_processes: vec![],
        },
    };
    let staged = advance(to, &reserved, Phase::Transfer, State::Staged, manifest)?;
    run(to, moves::Request::Peer(src.clone()), 1009)?;
    Ok((*src, staged))
}

fn import(source: &moves::Record, carry: moves::Carry) -> moves::Request {
    moves::Request::ImportCarry {
        id: source.binding.id.clone(),
        driver: source.driver.clone(),
        carry,
    }
}

pub(crate) fn transfer(
    from: &mut Connection,
    to: &mut Connection,
    outcome: State,
) -> Result<Vec<Value>> {
    let (mut src, mut dst) = stage(from, to)?;
    let carry = carry(from, &src)?;
    let request = import(&src, carry.clone());
    run(to, request.clone(), 1010)?;
    run(to, request, 1011)?;
    if outcome == State::Committed {
        let tx = to.transaction()?;
        let launch = crate::units::new_launch_id()?;
        let mut spec = open_units(&tx)?.remove(0).spec;
        spec.launch.session_id = Some(launch.clone());
        spec.launch.resume_id = None;
        let (intent, _) =
            move_hooks::move_launch(&tx, &src, &dst.name, &launch, &spec, false, 1012)?;
        tx.commit()?;
        receive(to, from, &intent)?;
        run(to, decisions(&src, true), 1013)?;
        run(to, decisions(&src, true), 1014)?;
        dst.state = outcome;
        let tx = to.transaction()?;
        finish(&tx, &dst, 1014)?;
        tx.commit()?;
        src.state = State::Released;
    } else {
        advance(to, &dst, Phase::Finalize, outcome, Evidence::None)?;
        run(from, decisions(&src, true), 1015)?;
        from.execute(
            "UPDATE units SET phase='live' WHERE id=?1",
            [&src.binding.unit],
        )?;
        src.state = State::RolledBack;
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
    deliver_once(db, &["q".into()])
}

fn delivery_intent(db: &Connection) -> Result<delivery::Intent> {
    let unit = open_units(db)?.remove(0);
    let process = snapshot(db)?
        .launches
        .into_iter()
        .find(|l| l.id == unit.launch_id)
        .and_then(|l| l.root)
        .ok_or(Error::NotFound)?;
    db.execute("INSERT OR REPLACE INTO runtime_observations VALUES(?1,?2,?3,?4,?5,0,'{\"complete\":true}')",
        params![unit.id, unit.launch_id, unit.session_id, unit.spec.runtime, storage::db(unit.revision)?])?;
    Ok(delivery::Intent {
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
    })
}

pub(crate) fn deliver_once(db: &mut Connection, ids: &[String]) -> Result<()> {
    let intent = delivery_intent(db)?;
    let fence = &intent.fence;
    let Reply::Attempt(Some(attempt)) = apply(db, Request::Intent(Box::new(intent.clone())), 1021)?
    else {
        return Err(Error::NotFound);
    };
    assert_eq!(attempt.decisions, ids);
    assert!(questions(db)?.iter().all(|d| !d.delivered));
    assert!(matches!(
        move_hooks::require_settled_delivery(db, &fence.unit),
        Err(Error::DeliveryCode("busy"))
    ));
    let receipt = delivery::Evidence {
        unit: fence.unit.clone(),
        launch: fence.launch.clone(),
        session: fence.session.clone().ok_or(Error::NotFound)?,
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
    assert!(questions(db)?.iter().all(|d| d.delivered));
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
fn stale_import_preserves_final_questions() -> Result<()> {
    for delivered in [true, false] {
        let (mut a, mut b) = (origin()?, host("remote")?);
        transfer(&mut a, &mut b, State::Committed)?;
        if delivered {
            answer_once(&mut b)?;
        } else {
            b.execute("UPDATE decisions SET status='resolved' WHERE id='q'", [])?;
        }
        let before = questions(&b)?;
        assert!(transfer(&mut b, &mut a, State::Committed)?.is_empty());
        let (source, _) = stage(&mut a, &mut b)?;
        let mut stale = carry(&mut a, &source)?;
        stale.decisions.push(question(&source.binding.unit, "q"));
        run(&mut b, import(&source, stale), 1030)?;
        run(&mut b, decisions(&source, true), 1031)?;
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
        let mut instructions = 0;
        a.progress_handler(
            1,
            Some(move || {
                instructions += 1;
                instructions >= 20_000
            }),
        )?;
        let carry = transfer(&mut a, &mut b, State::Aborted)?;
        assert_eq!(carry.len(), 1);
        assert_eq!(carry[0]["id"], "q");
        a.progress_handler(0, None::<fn() -> bool>)?;
        assert_moving(answer(&mut a, "past-1"));
        assert!(questions(&b)?.is_empty());
    }
    Ok(())
}

#[test]
fn older_or_equal_return_refuses_the_entire_import() -> Result<()> {
    for equal in [false, true] {
        let (mut a, mut b, mut c) = (origin()?, host("remote")?, host("third")?);
        let mut stale = transfer(&mut a, &mut b, State::Committed)?.remove(0);
        transfer(&mut b, &mut c, State::Committed)?;
        answer_once(&mut c)?;
        assert!(transfer(&mut c, &mut a, State::Committed)?.is_empty());
        let (source, _) = stage(&mut a, &mut b)?;
        let held = questions(&b)?;
        let before = snapshot(&b)?;
        if equal {
            stale["revision"] = json!(held[0].revision);
        }
        let mut request = carry(&mut a, &source)?;
        request.decisions = vec![question(&source.binding.unit, "new"), stale];
        assert!(matches!(
            run(&mut b, import(&source, request.clone()), 1030),
            Err(Error::Refused)
        ));
        assert_eq!(questions(&b)?, held);
        assert_eq!(json!(snapshot(&b)?.units), json!(before.units));
        request.decisions[1]["revision"] = json!(held[0].revision + 1);
        run(&mut b, import(&source, request), 1031)?;
        assert_eq!(questions(&b)?.len(), 2);
    }
    Ok(())
}

#[test]
fn live_unit_with_a_queued_answer_can_start_a_move() -> Result<()> {
    let mut a = origin()?;
    answer(&mut a, "q")?;
    let unit = open_units(&a)?.remove(0);
    assert_eq!(create_source(&mut a, &unit)?.state, State::Leased);
    Ok(())
}

#[test]
fn carried_answer_has_no_destination_job_and_returns_to_its_original_job() -> Result<()> {
    let (mut a, mut b) = (origin()?, host("remote")?);
    let job = answer(&mut a, "q")?;
    let original = questions(&a)?.remove(0);
    transfer(&mut a, &mut b, State::Committed)?;
    let away = questions(&b)?.remove(0);
    assert_eq!(away.status, "answered");
    assert_eq!(away.answer, original.answer);
    assert!(!away.delivered);
    let intent = delivery_intent(&b)?;
    assert!(matches!(
        apply(&mut b, Request::Intent(Box::new(intent)), 1021)?,
        Reply::Attempt(None)
    ));
    transfer(&mut b, &mut a, State::Committed)?;
    let back = questions(&a)?.remove(0);
    assert_eq!(back.status, "answered");
    assert_eq!(back.answer, original.answer);
    assert_eq!(back.answered_at, original.answered_at);
    assert_eq!(back.answered_by, original.answered_by);
    let Reply::Result(value) = apply(&mut a, Request::Job(job), 1021)? else {
        return Err(Error::NotFound);
    };
    assert_eq!(value["action"]["id"], "q");
    deliver_once(&mut a, &["q".into()])
}

#[test]
fn migrated_open_question_with_an_author_survives_a_return() -> Result<()> {
    let (mut a, unit) = established()?;
    let mut b = host("remote")?;
    let mut q: crate::decisions::Decision = serde_json::from_value(question(&unit.id, "q"))?;
    q.status = "open".into();
    q.moving_from_status = None;
    q.moving_to = None;
    q.input.action = None;
    q.answered_by = Some("operator".into());
    let tx = a.transaction()?;
    delivery::store::import(&tx, &[], &[q])?;
    tx.commit()?;
    transfer(&mut a, &mut b, State::Committed)?;
    transfer(&mut b, &mut a, State::Committed)?;
    assert_eq!(questions(&a)?[0].answered_by.as_deref(), Some("operator"));
    answer_once(&mut a)
}

#[test]
fn reopen_adopts_only_a_previous_builds_freeze() -> Result<()> {
    use moves::{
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
            if status == "answered" {
                answer(&mut db, "q")?;
            }
            intent(&mut db, &source, Freeze, Frozen, Evidence::None)?;
            run(&mut db, decisions(&source, false), 1009)?;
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
        let adopted = carry(&mut db, &source)?.decisions;
        if status == "resolved" {
            assert!(adopted.is_empty());
            run(&mut db, decisions(&source, false), 1009)?;
            assert!(carry(&mut db, &source)?.decisions.is_empty());
        } else {
            assert_eq!(adopted.len(), 1);
            assert_eq!(adopted[0]["id"], "q");
            assert_eq!(adopted[0]["moving_from_status"], status);
        }
        run(&mut db, decisions(&source, true), 1010)?;
        let tx = db.transaction()?;
        source.state = State::RolledBack;
        finish(&tx, &source, 1011)?;
        tx.commit()?;
        assert_eq!(questions(&db)?[1].status, "moving");
        assert_eq!(questions(&db)?[0].status, status);

        db.execute("UPDATE decisions SET moving_from_status=status,status='moving',moving_to='remote' WHERE id='q'", [])?;
        let mut create = move_request(&open_units(&db)?.remove(0));
        create.binding.id = "empty-freeze".into();
        let request = moves::Request::Create(Box::new(create));
        let moves::Reply::Record(next) = run(&mut db, request, 1012)? else {
            return Err(Error::NotFound);
        };
        run(&mut db, decisions(&next, false), 1013)?;
        drop(db);
        let mut db = reopen()?;
        assert!(carry(&mut db, &next)?.decisions.is_empty());
        run(&mut db, decisions(&next, true), 1014)?;
        assert_eq!(questions(&db)?[0].status, "moving");
        drop(db);
        std::fs::remove_file(path)?;
    }
    Ok(())
}
