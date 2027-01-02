use super::*;

pub(super) fn runner_home() -> Result<(Connection, Unit)> {
    let (db, mut unit) = established()?;
    unit.spec.runner = Some(serde_json::from_value(json!({
        "argv":["fixture"],"directory":"/fixture","specification":{"kind":"command"}
    }))?);
    db.execute(
        "UPDATE units SET spec=?1 WHERE id=?2",
        params![serde_json::to_string(&unit.spec)?, unit.id],
    )?;
    Ok((db, unit))
}

pub(super) fn active_holds(db: &Connection) -> Result<Vec<String>> {
    Ok(db
        .prepare("SELECT move_id FROM runner_step_holds WHERE released=0")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

#[test]
fn runner_round_trip() -> Result<()> {
    use moves::{Evidence, Phase, State};
    let (mut home, unit) = runner_home()?;
    let mut away = move_database()?;
    away.execute_batch("UPDATE meta SET host_identity='remote', generation='remote-generation'")?;
    let mut carry = moves::Carry {
        steps: vec![serde_json::from_value(json!({
            "unit_id":unit.id, "launch_id":unit.launch_id, "key":"agent", "runtime":"fixture",
            "session_id":"current-session", "revision":1, "phase":"unfinished"
        }))?],
        decisions: vec![],
        remote_reported: vec![],
    };
    for id in ["move-fixture", "move-back", "move-again"] {
        let mut request = move_request(&snapshot(&home)?.units.remove(0));
        request.binding.id = id.into();
        if id == "move-back" {
            let b = &mut request.binding;
            std::mem::swap(&mut b.source, &mut b.destination);
            std::mem::swap(&mut b.source_generation, &mut b.destination_generation);
            request.driver.host = b.source.clone();
        }
        let moves::Reply::Record(source) =
            moves::store::apply(&mut home, moves::Request::Create(Box::new(request)), 1003)?
        else {
            return Err(Error::NotFound);
        };
        if id == "move-fixture" {
            let tx = home.transaction()?;
            move_hooks::import_carry(&tx, &source, &carry, 1004)?;
            tx.commit()?;
        }
        hold_runner(&mut home, &source, 1005)?;
        home.execute("UPDATE units SET phase='stopped' WHERE id=?1", [&unit.id])?;
        let freeze = moves::FreezeProof {
            launch: source.binding.source_launch.clone(),
            process_identity: "fixture".into(),
            source_stopped_at: 1005,
            session_quiescent_at: 1006,
            stopped_processes: vec![],
        };
        let sha256 = "a".repeat(64);
        let manifest = Evidence::Manifest {
            sha256: sha256.clone(),
            freeze: freeze.clone(),
        };
        let mut source = *source;
        for (phase, state, evidence) in [
            (Phase::Quiesce, State::Quiescing, Evidence::None),
            (Phase::Freeze, State::Frozen, Evidence::Frozen(freeze)),
            (Phase::Snapshot, State::Snapshotted, manifest),
            (Phase::Fence, State::Committing, Evidence::None),
        ] {
            source = advance(&mut home, &source, phase, state, evidence)?;
            assert_eq!(active_holds(&home)?, [id]);
        }
        let dst = import_again(&mut away, &source)?;
        let tx = away.transaction()?;
        move_hooks::import_carry(&tx, &source, &carry, 9010)?;
        tx.commit()?;
        hold_runner(&mut away, &dst, 9011)?;
        let launch = crate::units::new_launch_id()?;
        let mut spec = unit.spec.clone();
        spec.launch.session_id = unit.session_id.clone();
        spec.launch.resume_id = unit.session_id.clone();
        let tx = away.transaction()?;
        move_hooks::move_launch(&tx, &source, &dst.name, &launch, &spec, false, 9012)?;
        tx.commit()?;
        assert_eq!(active_holds(&away)?, [id]);
        let receipt = steps::Request::MoveReceipt {
            unit: unit.id.clone(),
            move_id: id.into(),
            launch: launch.clone(),
        };
        steps::apply(&mut away, receipt.clone(), 9012)?;
        let release = steps::Request::MoveRelease {
            unit: unit.id.clone(),
            move_id: id.into(),
        };
        steps::apply(&mut away, release.clone(), 9012)?;
        let proof = Evidence::Destination(moves::DestinationProof {
            binding: dst.binding.clone(),
            manifest_sha256: sha256,
            destination_revision: dst.revision,
            state: dst.state,
            process_stopped: false,
        });
        moves::store::apply(&mut home, moves::Request::Peer(Box::new(dst.clone())), 9012)?;
        intent(
            &mut home,
            &source,
            Phase::Release,
            State::Released,
            proof.clone(),
        )?;
        assert_eq!(active_holds(&home)?, [id]);
        let released = advance(&mut home, &source, Phase::Release, State::Released, proof)?;
        assert_eq!(released.state, State::Released);
        let tx = away.transaction()?;
        moves::store::transition::finish(&tx, &dst, 9013)?;
        tx.commit()?;
        let held = &carry.steps[0];
        for (db, expected, revision) in [
            (&mut home, &held.launch_id, held.revision),
            (&mut away, &launch, held.revision + 1),
        ] {
            assert!(active_holds(db)?.is_empty());
            let step = steps::apply(db, release.clone(), 9014)?.ok_or(Error::NotFound)?;
            assert_eq!(step.session_id, held.session_id);
            assert_eq!(&step.launch_id, expected);
            assert_eq!(step.revision, revision);
            let events: i64 = db.query_row("SELECT count(*) FROM events WHERE kind='runner.release' AND json_extract(payload,'$.move')=?1",[id],|row|row.get(0))?;
            assert_eq!(events, 1);
        }
        carry.steps[0] = steps::apply(&mut away, receipt, 9015)?.ok_or(Error::NotFound)?;
        away.execute("UPDATE units SET phase='live' WHERE id=?1", [&unit.id])?;
        std::mem::swap(&mut home, &mut away);
    }
    Ok(())
}

#[test]
fn cancelled_quiesce_allows_another_move() -> Result<()> {
    use moves::{Evidence, Phase, State};
    let (mut db, unit) = runner_home()?;
    let source = create_source(&mut db, &unit)?;
    hold_runner(&mut db, &source, 1005)?;
    let source = advance(
        &mut db,
        &source,
        Phase::Quiesce,
        State::Quiescing,
        Evidence::None,
    )?;
    let mut source = advance(
        &mut db,
        &source,
        Phase::Finalize,
        State::Cancelled,
        Evidence::None,
    )?;
    source.binding.id = "retry".into();
    hold_runner(&mut db, &source, 1010)
}

#[test]
fn command_runner_can_move_after_rollback() -> Result<()> {
    let (mut db, unit) = runner_home()?;
    let mut source = create_source(&mut db, &unit)?;
    hold_runner(&mut db, &source, 1005)?;
    source.state = moves::State::RolledBack;
    let tx = db.transaction()?;
    moves::store::transition::finish(&tx, &source, 1006)?;
    tx.commit()?;
    source.binding.id = "retry".into();
    hold_runner(&mut db, &source, 1010)
}

fn reopen(db: Connection) -> Result<Connection> {
    let mut reopened = storage::open_connection(":memory:", rusqlite::OpenFlags::default())?;
    rusqlite::backup::Backup::new(&db, &mut reopened)?.step(-1)?;
    let tx = reopened.transaction()?;
    storage::initialize_schema(&tx)?;
    tx.commit()?;
    Ok(reopened)
}

#[test]
fn reopen_repairs_only_released_sources_and_allows_return() -> Result<()> {
    let (mut db, unit) = runner_home()?;
    let mut source = create_source(&mut db, &unit)?;
    hold_runner(&mut db, &source, 1005)?;
    conversation_cost::seed_released_holds(&db)?;
    db = reopen(db)?;
    assert_eq!(active_holds(&db)?, [source.binding.id.as_str()]);
    source.state = moves::State::Released;
    db.execute(
        "UPDATE move_records SET state=?1,terminal=1,payload=?2 WHERE id=?3 AND role='source'",
        params![
            serde_json::to_string(&source.state)?,
            serde_json::to_string(&source)?,
            source.binding.id
        ],
    )?;
    db.execute_batch("UPDATE units SET phase='closed', closed=1006; DELETE FROM move_unit_leases; DELETE FROM unit_reservations;")?;
    db = reopen(db)?;
    assert!(active_holds(&db)?.is_empty());
    db.progress_handler(2000, Some(|| true))?;
    steps::repair_holds(&db)?;
    db.progress_handler(0, None::<fn() -> bool>)?;
    next_session(&mut source)?;
    std::mem::swap(&mut source.binding.source, &mut source.binding.destination);
    let dst = import_again(&mut db, &source)?;
    hold_runner(&mut db, &dst, 9011)?;
    Ok(())
}
