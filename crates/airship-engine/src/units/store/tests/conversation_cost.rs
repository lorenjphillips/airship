use super::*;
use crate::units::conversation;

fn plan(connection: &Connection, unit: &str, launch: &str) -> Result<Vec<String>> {
    let mut statement = connection.prepare(&format!(
        "EXPLAIN QUERY PLAN {}",
        conversation::FRESH_LAUNCH
    ))?;
    Ok(statement
        .query_map(params![unit, launch], |row| row.get::<_, String>(3))?
        .collect::<std::result::Result<Vec<_>, _>>()?)
}

#[test]
fn conversation_state_does_not_scan_the_job_history() -> Result<()> {
    let mut connection = database()?;
    let Reply::Accepted { unit, .. } = apply(
        &mut connection,
        Request::Begin(Box::new(begin_request("fixture")?)),
        1000,
    )?
    else {
        return Err(Error::Closed);
    };
    connection.execute_batch("PRAGMA foreign_keys=OFF")?;
    connection.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<300) INSERT INTO unit_jobs SELECT 'history-'||i,'unit-'||i,'start','launch-'||i,json_object('launch',json_object('mode','tui','prompt',printf('%.*c',4096,'x'))),'finished' FROM n",
        [],
    )?;
    let indexed = plan(&connection, &unit.id, &unit.launch_id)?;
    assert!(
        indexed.iter().any(|step| step.contains("unit_jobs_launch")),
        "{indexed:?}"
    );
    assert!(
        indexed.iter().all(|step| !step.starts_with("SCAN j")),
        "{indexed:?}"
    );
    let fast = conversation::read(&connection, &unit.id, &unit.launch_id)?;
    connection.execute("DROP INDEX unit_jobs_launch", [])?;
    assert!(
        plan(&connection, &unit.id, &unit.launch_id)?
            .iter()
            .any(|step| step.starts_with("SCAN j"))
    );
    let slow = conversation::read(&connection, &unit.id, &unit.launch_id)?;
    assert_eq!(
        (
            fast.fresh_launch,
            fast.input_seen,
            fast.history_seen,
            fast.transcript_bound
        ),
        (
            slow.fresh_launch,
            slow.input_seen,
            slow.history_seen,
            slow.transcript_bound
        )
    );
    Ok(())
}
