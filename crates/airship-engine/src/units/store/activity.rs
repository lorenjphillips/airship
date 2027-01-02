use super::*;
use sha2::{Digest, Sha256};

pub(super) fn read(db: &Connection, owner: &str) -> Result<String> {
    Ok(db
        .query_row(
            "SELECT token FROM lane_activity WHERE owner=?1",
            [owner],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or_else(|| hash(b"[]")))
}

fn owner(row: &str) -> String {
    let parent = format!("json_extract({row}.spec,'$.parent')");
    format!(
        "CASE WHEN json_valid({row}.spec) AND json_extract({row}.spec,'$.role')='lane'
        THEN substr({parent},instr({parent},':')+1) END"
    )
}

fn finished(row: &str) -> String {
    format!(
        "({row}.closed IS NOT NULL OR {row}.phase IN ('stopped','closed')
        OR json_extract({row}.spec,'$.runner.failure') IS NOT NULL)"
    )
}

pub(super) fn install(db: &Connection) -> Result<()> {
    if db.table_exists(None, "lane_activity")? {
        return Ok(());
    }
    db.execute_batch("CREATE TABLE lane_activity(owner TEXT PRIMARY KEY, lanes INTEGER NOT NULL, token TEXT NOT NULL)")?;
    seed(db)?;
    let old = owner("OLD");
    let new = owner("NEW");
    let remove = format!(
        "UPDATE lane_activity SET lanes=lanes-1,token=lower(hex(randomblob(32))) WHERE owner={old};
        DELETE FROM lane_activity WHERE owner={old} AND lanes=0;"
    );
    let add = format!("INSERT INTO lane_activity SELECT {new},1,lower(hex(randomblob(32))) WHERE {new} IS NOT NULL
        ON CONFLICT(owner) DO UPDATE SET lanes=lanes+1,token=excluded.token;");
    db.execute_batch(&format!(
        "CREATE TRIGGER lane_added AFTER INSERT ON units BEGIN {add} END;
         CREATE TRIGGER lane_removed AFTER DELETE ON units BEGIN {remove} END;
         CREATE TRIGGER lane_changed AFTER UPDATE OF spec,launch_id,phase,closed ON units
         WHEN {old} IS NOT {new} OR ({new} IS NOT NULL AND
             (OLD.launch_id<>NEW.launch_id OR {}<>{}))
         BEGIN {remove} {add} END;",
        finished("OLD"),
        finished("NEW")
    ))?;
    Ok(())
}

fn seed(db: &Connection) -> Result<()> {
    let mut query = db.prepare(&format!(
        "SELECT {} AS owner,launch_id,{} AS finished FROM units
         WHERE owner IS NOT NULL ORDER BY owner,launch_id,finished",
        owner("units"),
        finished("units")
    ))?;
    let mut insert = db.prepare("INSERT INTO lane_activity VALUES(?1,?2,?3)")?;
    let mut rows = query.query([])?;
    let mut row = rows.next()?;
    while let Some(first) = row {
        let owner: String = first.get(0)?;
        let mut digest = Sha256::new();
        digest.update(b"[");
        let mut count = 0i64;
        while let Some(current) = row {
            if current.get::<_, String>(0)? != owner {
                break;
            }
            if count > 0 {
                digest.update(b",");
            }
            digest.update(serde_json::to_vec(&(
                current.get::<_, String>(1)?,
                current.get::<_, bool>(2)?,
            ))?);
            count += 1;
            row = rows.next()?;
        }
        digest.update(b"]");
        insert.execute(params![
            owner,
            count,
            digest
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ])?;
    }
    Ok(())
}
