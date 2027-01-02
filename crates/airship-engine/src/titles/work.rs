use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Request {
    NextBackfill,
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

pub(super) fn apply(db: &mut Connection, request: Request, now: u64) -> Result<Value> {
    if let Request::NextBackfill = request {
        if mode(db)? == "off" {
            return Ok(Value::Null);
        }
        let due = db.query_row(
            "SELECT next_at FROM title_backfill WHERE pending=1 ORDER BY next_at,unit,session LIMIT 1",
            [],
            |row| storage::unsigned(row, 0),
        ).optional()?;
        return Ok(json!(due.map(|at| at.saturating_sub(now))));
    }
    if let Request::Read(unit) = request {
        return read(db, &unit, &key(db, &unit)?);
    }
    if let Request::Valid { unit, key, epoch } = request {
        let _ = (unit, key, epoch);
        return Ok(json!(false));
    }
    let tx = db.transaction()?;
    let mut changed = None;
    let value = match request {
        Request::Read(_) | Request::NextBackfill => {
            return Err(storage::Error::InvalidRequest("title read"));
        }
        Request::Backfill => {
            changed = super::backfill::run(&tx, now)?;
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
                tx.execute("UPDATE conversation_titles SET first_user=NULL,first_reply=NULL,attempts=2 WHERE first_user IS NOT NULL OR first_reply IS NOT NULL OR attempts<2", [])?;
                changed = Some(String::new());
            }
            Value::Null
        }
        Request::Claim(_) | Request::Finish { .. } => Value::Null,
        Request::Valid { .. } => return Err(storage::Error::InvalidRequest("title validity")),
    };
    if let Some(unit) = changed {
        super::changed(&tx, &unit, now)?;
    }
    tx.commit()?;
    Ok(value)
}
