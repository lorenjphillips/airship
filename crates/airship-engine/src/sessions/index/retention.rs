use super::*;

pub(in crate::sessions) fn synchronize_retention(
    index: &Connection,
    authority: &Connection,
) -> Result<()> {
    let (token, pending): (Vec<u8>, bool) = authority.query_row(
        "SELECT token,EXISTS(SELECT 1 FROM retention_pending) FROM retained_session_state WHERE id=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let initialized = index.query_row(
        "SELECT EXISTS(SELECT 1 FROM retention_check WHERE id=1 AND token=?1)",
        [&token],
        |row| row.get::<_, bool>(0),
    )?;
    if initialized && !pending {
        return Ok(());
    }
    let tx = index.unchecked_transaction()?;
    tx.execute_batch("CREATE TEMP TABLE obsolete(id TEXT PRIMARY KEY)")?;
    if initialized {
        let mut mark = tx.prepare("INSERT INTO obsolete SELECT id FROM sources WHERE id=?1")?;
        let mut changes = authority.prepare(
            "SELECT runtime,session FROM retention_pending p WHERE NOT EXISTS
             (SELECT 1 FROM retained_sessions WHERE runtime=p.runtime AND session=p.session)",
        )?;
        for key in changes.query_map([], key)? {
            mark.execute([key?])?;
        }
    } else {
        initialize(&tx, authority)?;
        tx.execute(
            "INSERT OR REPLACE INTO retention_check VALUES(1,?1)",
            [token],
        )?;
    }
    if tx.execute(
        "DELETE FROM sources WHERE id IN (SELECT id FROM obsolete)",
        [],
    )? > 0
    {
        tx.execute_batch(
            "DELETE FROM versions WHERE source IN (SELECT id FROM obsolete);
             DELETE FROM usage_totals WHERE source IN (SELECT id FROM obsolete);
             DELETE FROM snapshots;
             DELETE FROM cursors;",
        )?;
    }
    tx.execute_batch("DROP TABLE temp.obsolete")?;
    tx.commit()?;
    if pending {
        authority.execute("DELETE FROM retention_pending", [])?;
    }
    Ok(())
}

fn key(row: &rusqlite::Row<'_>) -> rusqlite::Result<String> {
    Ok(session_key(
        &row.get::<_, String>(0)?,
        &row.get::<_, String>(1)?,
    ))
}

fn initialize(tx: &Connection, authority: &Connection) -> Result<()> {
    let mut left = tx.execute("INSERT INTO obsolete SELECT id FROM sources", [])?;
    if left > 0 {
        let mut keep = tx.prepare("DELETE FROM obsolete WHERE id=?1")?;
        let mut pairs =
            authority.prepare("SELECT DISTINCT runtime,session FROM retained_sessions")?;
        for key in pairs.query_map([], key)? {
            left -= keep.execute([key?])?;
            if left == 0 {
                break;
            }
        }
    }
    Ok(())
}
