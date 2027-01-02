use super::*;

pub(in crate::sessions) fn synchronize_retention(
    index: &Connection,
    authority: &Connection,
) -> Result<()> {
    let token: Vec<u8> = authority.query_row(
        "SELECT token FROM retained_session_state WHERE id=1",
        [],
        |row| row.get(0),
    )?;
    if index.query_row(
        "SELECT EXISTS(SELECT 1 FROM retention_check WHERE id=1 AND token=?1)",
        [&token],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    let tx = index.unchecked_transaction()?;
    tx.execute_batch("CREATE TEMP TABLE obsolete(id TEXT PRIMARY KEY)")?;
    let mut left = tx.execute(
        "INSERT OR IGNORE INTO obsolete SELECT id FROM sources
         UNION ALL SELECT DISTINCT source FROM versions
         UNION ALL SELECT DISTINCT source FROM usage_totals",
        [],
    )?;
    if left > 0 {
        let mut keep = tx.prepare("DELETE FROM obsolete WHERE id=?1")?;
        let mut pairs =
            authority.prepare("SELECT DISTINCT runtime,session FROM retained_sessions")?;
        let mut rows = pairs.query([])?;
        while let Some(row) = rows.next()? {
            let runtime: String = row.get(0)?;
            let session: String = row.get(1)?;
            left -= keep.execute([session_key(&runtime, &session)])?;
            if left == 0 {
                break;
            }
        }
    }
    if left > 0 {
        tx.execute_batch(
            "DELETE FROM sources WHERE id IN (SELECT id FROM obsolete);
             DELETE FROM versions WHERE source IN (SELECT id FROM obsolete);
             DELETE FROM usage_totals WHERE source IN (SELECT id FROM obsolete);",
        )?;
    }
    tx.execute_batch("DROP TABLE temp.obsolete; DELETE FROM snapshots; DELETE FROM cursors;")?;
    tx.execute(
        "INSERT OR REPLACE INTO retention_check VALUES(1,?1)",
        [token],
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) fn expire(connection: &Connection, now: u64) -> Result<()> {
    connection.execute(
        "DELETE FROM snapshots WHERE created<?1",
        [db(now.saturating_sub(900))?],
    )?;
    connection.execute("DELETE FROM snapshots WHERE id IN (SELECT id FROM snapshots ORDER BY created DESC,id DESC LIMIT -1 OFFSET 32)", [])?;
    connection.execute(
        "DELETE FROM cursors WHERE root NOT IN (SELECT id FROM snapshots)",
        [],
    )?;
    connection.execute("DELETE FROM cursors WHERE id IN (SELECT id FROM cursors ORDER BY created DESC,id DESC LIMIT -1 OFFSET 128)", [])?;
    let floor: Option<u64> =
        connection.query_row("SELECT min(version) FROM snapshots", [], |row| {
            storage::optional_unsigned(row, 0)
        })?;
    connection.execute("DELETE FROM versions WHERE rowid IN (SELECT rowid FROM versions WHERE dead IS NOT NULL AND dead<=?1 LIMIT 1000)", [db(floor.unwrap_or(i64::MAX as u64))?])?;
    Ok(())
}
