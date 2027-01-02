use crate::storage::Result;
use rusqlite::{Transaction, params};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS move_imports(
    move_id TEXT PRIMARY KEY REFERENCES move_reservations(move_id) ON DELETE CASCADE,
    unit TEXT NOT NULL UNIQUE, prior_launch TEXT, source_launch TEXT NOT NULL, destination_launch TEXT
);
CREATE TABLE IF NOT EXISTS move_decision_inserts(
    move_id TEXT NOT NULL REFERENCES move_reservations(move_id) ON DELETE CASCADE,
    decision TEXT NOT NULL, action INTEGER NOT NULL, PRIMARY KEY(move_id,decision,action)
);
CREATE TABLE IF NOT EXISTS move_session_changes(
    move_id TEXT NOT NULL REFERENCES move_imports(move_id) ON DELETE CASCADE,
    launch TEXT NOT NULL, runtime TEXT NOT NULL, session TEXT NOT NULL,
    previous_name TEXT, previous_end INTEGER, PRIMARY KEY(move_id,launch,runtime,session)
);
CREATE TRIGGER IF NOT EXISTS move_session_insert AFTER INSERT ON retained_sessions BEGIN
    INSERT INTO move_session_changes(move_id,launch,runtime,session)
    SELECT move_id,NEW.launch,NEW.runtime,NEW.session FROM move_imports
    WHERE unit=NEW.unit AND NEW.launch IN (prior_launch,source_launch,destination_launch)
    ON CONFLICT DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS move_session_update BEFORE UPDATE OF name,ended ON retained_sessions
WHEN OLD.name<>NEW.name OR OLD.ended IS NOT NEW.ended BEGIN
    INSERT INTO move_session_changes
    SELECT move_id,OLD.launch,OLD.runtime,OLD.session,OLD.name,OLD.ended FROM move_imports WHERE unit=OLD.unit
    ON CONFLICT DO NOTHING;
END;
";

pub(super) fn undo(tx: &Transaction<'_>, id: &str, unit: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM decision_actions WHERE decision IN
         (SELECT decision FROM move_decision_inserts WHERE move_id=?1 AND action=1)",
        [id],
    )?;
    tx.execute(
        "DELETE FROM decisions WHERE id IN
         (SELECT decision FROM move_decision_inserts WHERE move_id=?1 AND action=0)",
        [id],
    )?;
    tx.execute(
        "DELETE FROM retained_sessions WHERE unit=?2 AND (launch,runtime,session) IN
         (SELECT launch,runtime,session FROM move_session_changes WHERE move_id=?1 AND previous_name IS NULL)",
        params![id, unit],
    )?;
    tx.execute(
        "DELETE FROM title_backfill WHERE unit=?2 AND session IN
         (SELECT session FROM move_session_changes WHERE move_id=?1 AND previous_name IS NULL)",
        params![id, unit],
    )?;
    tx.execute(
        "INSERT INTO title_backfill(unit,session,runtime,path)
         SELECT unit,session,runtime,path FROM retained_sessions WHERE rowid IN (
            SELECT (SELECT rowid FROM retained_sessions WHERE unit=?2 AND session=c.session
                    AND path IS NOT NULL ORDER BY observed DESC,started DESC,rowid DESC LIMIT 1)
            FROM move_session_changes c WHERE move_id=?1 AND previous_name IS NULL
         )",
        params![id, unit],
    )?;
    tx.execute(
        "UPDATE retained_sessions AS s SET name=c.previous_name,ended=c.previous_end
         FROM move_session_changes c WHERE c.move_id=?1 AND c.previous_name IS NOT NULL
         AND s.unit=?2 AND s.launch=c.launch AND s.runtime=c.runtime AND s.session=c.session",
        params![id, unit],
    )?;
    Ok(())
}
