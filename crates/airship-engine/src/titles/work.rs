use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Request {
    Backfill,
    Read(String),
    Mode(String),
    Claim(Vec<String>),
    Valid {
        unit: String,
        key: String,
        epoch: u64,
    },
    Finish {
        unit: String,
        key: String,
        epoch: u64,
        title: String,
    },
}

pub async fn request(writer: &storage::Writer, request: Request) -> Result<Value> {
    use crate::units::session_ops::{self, Reply};
    match session_ops::request(writer, session_ops::Request::Titles(request)).await? {
        Reply::Titles(value) => Ok(value),
        _ => Err(storage::Error::Closed),
    }
}

fn valid(db: &Connection, unit: &str, conversation: &str, epoch: u64) -> Result<bool> {
    Ok(mode(db)? == "generated" && key(db, unit)? == conversation && db.query_row("SELECT EXISTS(SELECT 1 FROM conversation_titles t JOIN units u ON u.id=t.unit WHERE t.unit=?1 AND t.key=?2 AND t.epoch=?3 AND t.manual IS NULL AND t.runtime IS NULL AND t.generated IS NULL AND t.attempts>0 AND t.first_reply IS NOT NULL AND u.closed IS NULL)", params![unit,conversation,storage::db(epoch)?], |row| row.get::<_,bool>(0))?)
}

pub(super) fn apply(db: &mut Connection, request: Request, now: u64) -> Result<Value> {
    if let Request::Read(unit) = request {
        return read(db, &unit, &key(db, &unit)?);
    }
    if let Request::Valid { unit, key, epoch } = request {
        return Ok(json!(valid(db, &unit, &key, epoch)?));
    }
    let tx = db.transaction()?;
    let mut changed = None;
    let value = match request {
        Request::Read(_) => return Err(storage::Error::InvalidRequest("title read")),
        Request::Backfill => {
            changed = super::backfill::run(&tx)?;
            Value::Null
        }
        Request::Mode(mode) => {
            if !["off", "local", "generated"].contains(&mode.as_str()) {
                return Err(storage::Error::InvalidRequest("title mode"));
            }
            if tx.execute(
                "UPDATE title_settings SET mode=?1 WHERE id=1 AND mode<>?1",
                [&mode],
            )? > 0
            {
                changed = Some(String::new());
            }
            Value::Null
        }
        Request::Claim(runtimes) => {
            let ready: bool = tx.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM conversation_titles WHERE next_at>?1)",
                [storage::db(now)?],
                |row| row.get(0),
            )?;
            let found: Option<(String, String, u64, String, String, String)> = if mode(&tx)?
                == "generated"
                && ready
            {
                tx.query_row("SELECT t.unit,t.key,t.epoch,t.first_user,t.first_reply,u.spec FROM conversation_titles t JOIN units u ON u.id=t.unit WHERE t.manual IS NULL AND t.runtime IS NULL AND t.generated IS NULL AND t.first_user IS NOT NULL AND t.first_reply IS NOT NULL AND t.attempts<2 AND u.closed IS NULL AND u.phase='live' AND t.key='session:'||u.session_id AND EXISTS(SELECT 1 FROM runtime_observations o WHERE o.unit=u.id AND o.session=u.session_id AND (json_extract(o.data,'$.observation.turn_active')=0 OR json_extract(o.data,'$.observation.activity') IN ('idle','asked'))) AND json_extract(u.spec,'$.runtime') IN (SELECT value FROM json_each(?1)) ORDER BY t.next_at,t.unit LIMIT 1", [serde_json::to_string(&runtimes)?], |row| Ok((row.get(0)?,row.get(1)?,storage::unsigned(row,2)?,row.get(3)?,row.get(4)?,row.get(5)?))).optional()?
            } else {
                None
            };
            if let Some((unit, key, epoch, user, reply, spec)) = found {
                tx.execute("UPDATE conversation_titles SET attempts=attempts+1,next_at=?3 WHERE unit=?1 AND key=?2", params![unit,key,storage::db(now.saturating_add(60))?])?;
                json!({"unit":unit,"key":key,"epoch":epoch,"user":user,"reply":reply,"spec":serde_json::from_str::<Value>(&spec)?})
            } else {
                Value::Null
            }
        }
        Request::Valid { .. } => return Err(storage::Error::InvalidRequest("title validity")),
        Request::Finish {
            unit,
            key,
            epoch,
            title,
        } => {
            if valid(&tx, &unit, &key, epoch)?
                && let Some(title) = candidate(&title)
            {
                tx.execute("UPDATE conversation_titles SET generated=?3,first_user=NULL,first_reply=NULL WHERE unit=?1 AND key=?2", params![unit,key,title])?;
                changed = Some(unit);
            }
            Value::Null
        }
    };
    if let Some(unit) = changed {
        tx.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'unit.title_changed',?2,1,'public','{}',?3)", params![crate::operations::random_hex(16)?,unit,storage::db(now)?])?;
    }
    tx.commit()?;
    Ok(value)
}
