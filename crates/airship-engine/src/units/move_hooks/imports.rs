use crate::{
    decisions::Decision,
    moves::Binding,
    storage::{Result, db},
};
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
CREATE TABLE IF NOT EXISTS move_decision_changes(
    move_id TEXT NOT NULL REFERENCES move_reservations(move_id) ON DELETE CASCADE,
    decision TEXT NOT NULL, moving_from_status TEXT NOT NULL, moving_to TEXT NOT NULL,
    revision INTEGER NOT NULL, updated_at INTEGER NOT NULL, answer TEXT, answered_at INTEGER,
    answered_by TEXT, PRIMARY KEY(move_id,decision)
);
CREATE TABLE IF NOT EXISTS move_answer_jobs(
    move_id TEXT NOT NULL REFERENCES move_reservations(move_id) ON DELETE CASCADE,
    operation TEXT NOT NULL, PRIMARY KEY(move_id,operation)
);
CREATE TABLE IF NOT EXISTS move_decision_omissions(
    move_id TEXT NOT NULL REFERENCES move_reservations(move_id) ON DELETE CASCADE,
    decision TEXT NOT NULL, PRIMARY KEY(move_id,decision)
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

pub(super) fn reconcile(
    tx: &Transaction<'_>,
    binding: &Binding,
    decision: &Decision,
    now: u64,
) -> Result<bool> {
    let saved = tx.execute(
        "INSERT OR IGNORE INTO move_decision_changes
         SELECT ?1,id,moving_from_status,moving_to,revision,updated_at,answer,answered_at,answered_by
         FROM decisions WHERE id=?2 AND asker_key=?3 AND status='moving' AND moving_to<>?4
         AND delivered=0 AND revision<?5 AND (
             (moving_from_status='open' AND answer IS NULL AND answered_at IS NULL AND answered_by IS NULL)
             OR (moving_from_status='answered' AND ?6='answered')
         )",
        params![
            binding.id,
            decision.id,
            format!("unit:{}", binding.unit),
            binding.destination,
            db(decision.revision)?,
            decision.moving_from_status
        ],
    )?;
    if saved != 0 {
        tx.execute(
            "UPDATE decisions SET moving_to=?2,moving_from_status=?3,revision=?4,
                    updated_at=?5,answer=?6,answered_at=?7,answered_by=?8 WHERE id=?1",
            params![
                decision.id,
                binding.destination,
                decision.moving_from_status,
                db(decision.revision)?,
                db(now)?,
                decision.answer,
                decision.answered_at.map(db).transpose()?,
                decision.answered_by
            ],
        )?;
    }
    Ok(saved != 0)
}

pub(super) fn arm(
    tx: &Transaction<'_>,
    move_id: &str,
    id: String,
    answer: Option<String>,
    answered_at: u64,
) -> Result<()> {
    let key = crate::operations::hash(&serde_json::to_vec(&(move_id, &id))?);
    let operation = format!("move-answer-{key}");
    crate::delivery::store::arm_answer(tx, &operation, id, answer, answered_at)?;
    tx.execute(
        "INSERT INTO move_answer_jobs VALUES(?1,?2)",
        params![move_id, operation],
    )?;
    Ok(())
}

pub(super) fn record_omissions(
    tx: &Transaction<'_>,
    binding: &Binding,
    carried: &[String],
) -> Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO move_decision_omissions
         SELECT ?1,id FROM decisions WHERE asker_key=?2 AND status='moving' AND moving_to<>?3
         AND delivered=0 AND id NOT IN (SELECT value FROM json_each(?4))",
        params![
            binding.id,
            format!("unit:{}", binding.unit),
            binding.destination,
            serde_json::to_string(carried)?
        ],
    )?;
    Ok(())
}

pub(crate) fn commit(tx: &Transaction<'_>, binding: &Binding, now: u64) -> Result<()> {
    tx.execute(
        "UPDATE decisions SET status='resolved',moving_from_status=NULL,moving_to=NULL,
                revision=revision+1,updated_at=?1
         WHERE asker_key=?2 AND status='moving' AND moving_to<>?3 AND delivered=0
         AND id IN (SELECT decision FROM move_decision_omissions WHERE move_id=?4)
         AND EXISTS(SELECT 1 FROM move_unit_leases WHERE unit_id=?5 AND move_id=?4 AND role='destination')",
        params![
            db(now)?,
            format!("unit:{}", binding.unit),
            binding.destination,
            binding.id,
            binding.unit
        ],
    )?;
    Ok(())
}

pub(super) fn undo(tx: &Transaction<'_>, id: &str, unit: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM delivery_jobs WHERE operation IN (SELECT operation FROM move_answer_jobs WHERE move_id=?1)",
        [id],
    )?;
    tx.execute(
        "DELETE FROM operations WHERE id IN (SELECT operation FROM move_answer_jobs WHERE move_id=?1)",
        [id],
    )?;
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
        "UPDATE decisions AS d SET status='moving',moving_from_status=c.moving_from_status,
                moving_to=c.moving_to,revision=c.revision,updated_at=c.updated_at,
                answer=c.answer,answered_at=c.answered_at,answered_by=c.answered_by
         FROM move_decision_changes c WHERE c.move_id=?1 AND d.id=c.decision",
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
