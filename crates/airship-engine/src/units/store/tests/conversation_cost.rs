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

#[test]
fn runner_start_records_its_request_without_a_recent_project() -> Result<()> {
    let mut connection = database()?;
    let mut request = begin_request("runner")?;
    let specification = request.spec.as_mut().ok_or(Error::Closed)?;
    specification.runner = Some(Runner {
        argv: vec!["/fixture/runner".into()],
        directory: "/fixture".into(),
        specification: serde_json::json!({}),
        login_shell: None,
        failure: None,
    });
    request.payload = serde_json::json!({"command":"start","arguments":{"name":"runner","request_id":"0f8fad5b-d9cb-469f-a165-70867728950e"}});
    apply(&mut connection, Request::Begin(Box::new(request)), 1000)?;
    let recorded: (i64, i64) = connection.query_row(
        "SELECT (SELECT count(*) FROM launch_requests),(SELECT count(*) FROM launch_recents)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(recorded, (1, 0));
    Ok(())
}

#[test]
fn saved_specs_beyond_the_earlier_size_limits_still_read() -> Result<()> {
    let mut connection = database()?;
    let padding = "x".repeat(5700 * 1024);
    for index in 0..3 {
        let mut request = begin_request(&format!("fixture-{index}"))?;
        request.slots = 4;
        if let Some(spec) = request.spec.as_mut() {
            spec.tags.insert("padding".into(), padding.clone());
        }
        apply(&mut connection, Request::Begin(Box::new(request)), 1000)?;
    }
    let snapshot = snapshot(&connection)?;
    assert_eq!(snapshot.units.len(), 3);
    assert_eq!(snapshot.launches.len(), 3);
    assert_eq!(snapshot.jobs.len(), 3);
    Ok(())
}
