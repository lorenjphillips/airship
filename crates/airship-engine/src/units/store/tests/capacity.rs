use super::*;

pub(super) fn past_launches(db: &Connection, unit: &Unit, count: u32) -> Result<()> {
    db.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
         INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at)
         SELECT 'past-'||i,operation_id,id,'released',999 FROM n CROSS JOIN units WHERE id=?2",
        params![count, unit.id],
    )?;
    Ok(())
}

#[test]
fn pending_restart_reserves_the_last_launch_and_replace_rechecks_capacity() -> Result<()> {
    let mut db = database()?;
    let unit = live(&mut db, "replacement")?;
    past_launches(&db, &unit, 9998)?;
    let mut restart = begin_request(&unit.name)?;
    restart.command = "restart".into();
    let launch = restart.launch_id.clone();
    let Reply::Accepted { unit: next, .. } = begin(&mut db, restart, 1002)? else {
        return Err(Error::Closed);
    };
    apply(
        &mut db,
        Request::Transition {
            unit: unit.id.clone(),
            operation: next.operation_id.clone(),
            phase: "stopped".into(),
            diagnostic: None,
        },
        1003,
    )?;
    for command in ["start", "adopt"] {
        let mut other = begin_request("other")?;
        other.command = command.into();
        for dry_run in [true, false] {
            other.dry_run = dry_run;
            assert!(matches!(
                begin(&mut db, other.clone(), 1004),
                Err(Error::StoreBusy)
            ));
        }
    }
    let replace = Request::Replace {
        unit: unit.id,
        operation: next.operation_id,
        launch: launch.clone(),
        permissions: unit.spec.permissions,
    };
    db.execute("INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at) SELECT 'raced',operation_id,id,'released',1004 FROM units", [])?;
    assert!(matches!(
        apply(&mut db, replace.clone(), 1005),
        Err(Error::StoreBusy)
    ));
    assert_eq!(snapshot(&db)?.units[0].launch_id, unit.launch_id);
    db.execute("DELETE FROM unit_launches WHERE id='raced'", [])?;
    apply(&mut db, replace, 1006)?;
    let current = snapshot(&db)?;
    assert_eq!(current.launches.len(), 10000);
    assert_eq!(current.units[0].launch_id, launch);
    Ok(())
}
