pub mod channels;
use crate::{
    operations::random_hex,
    storage::{self, Error, Result, db, unsigned},
};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS notification_sequence(singleton INTEGER PRIMARY KEY CHECK(singleton=1),seq INTEGER NOT NULL);
INSERT OR IGNORE INTO notification_sequence VALUES(1,0);
CREATE TABLE IF NOT EXISTS notification_projection(seq INTEGER PRIMARY KEY,created_at INTEGER NOT NULL,payload TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS notification_dedupe(key TEXT PRIMARY KEY,created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS notification_dispatch(seq INTEGER PRIMARY KEY,phase TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS notification_app_seen(singleton INTEGER PRIMARY KEY CHECK(singleton=1),seen INTEGER NOT NULL);
";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    #[serde(rename = "type")]
    pub kind: String,
    pub level: String,
    pub unit: Option<String>,
    pub title: String,
    pub body: String,
    pub key: String,
    pub data: Value,
}

pub enum Request {
    Blocked { unit: String, blocked: Value },
    Claim,
    Finish { seq: u64, delivered: bool },
    Read { after: u64 },
    Emit(Event),
    AppSeen,
    Maintain { decision_days: u64 },
}

pub enum Reply {
    Claimed(Option<(Value, u64)>),
    Events(Vec<Value>),
    Updated,
}

impl Request {
    pub(crate) fn bytes(&self) -> Result<usize> {
        let size = match self {
            Self::Emit(event) => serde_json::to_vec(event)?.len(),
            Self::Blocked { unit, blocked } => unit.len() + serde_json::to_vec(blocked)?.len(),
            _ => 128,
        };
        if size > 64 * 1024 {
            return Err(Error::StoreBusy);
        }
        Ok(size)
    }
}

pub async fn request(writer: &storage::Writer, request: Request) -> Result<Reply> {
    match writer
        .submit(storage::DbRequest::Notifications(request))
        .await?
    {
        storage::DbReply::Notifications(reply) => Ok(reply),
        _ => Err(Error::Closed),
    }
}

pub(crate) fn emit(transaction: &Transaction<'_>, event: &Event, now: u64) -> Result<bool> {
    if !matches!(event.level.as_str(), "quiet" | "normal" | "urgent")
        || event.key.is_empty()
        || serde_json::to_vec(event)?.len() > 64 * 1024
    {
        return Err(Error::InvalidRequest("notification"));
    }
    transaction.execute(
        "DELETE FROM notification_dedupe WHERE created_at<=?1",
        [db(now.saturating_sub(604800))?],
    )?;
    if transaction.execute(
        "INSERT OR IGNORE INTO notification_dedupe VALUES(?1,?2)",
        params![event.key, db(now)?],
    )? == 0
    {
        return Ok(false);
    }
    transaction.execute(
        "UPDATE notification_sequence SET seq=seq+1 WHERE singleton=1",
        [],
    )?;
    let seq: u64 = transaction.query_row(
        "SELECT seq FROM notification_sequence WHERE singleton=1",
        [],
        |row| unsigned(row, 0),
    )?;
    let host: String = transaction.query_row(
        "SELECT host_identity FROM meta WHERE singleton=1",
        [],
        |row| row.get(0),
    )?;
    let mut value = serde_json::to_value(event)?;
    value["seq"] = json!(seq);
    value["ts"] = json!(now);
    value["host"] = json!(host);
    transaction.execute(
        "INSERT INTO notification_projection VALUES(?1,?2,?3)",
        params![db(seq)?, db(now)?, value.to_string()],
    )?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'notification.created',?2,?3,'public',?4,?5)", params![random_hex(16)?,event.unit.as_deref().unwrap_or(&host),db(seq)?,value.to_string(),db(now)?])?;
    transaction.execute(
        "INSERT INTO notification_dispatch VALUES(?1,'pending')",
        [db(seq)?],
    )?;
    prune(transaction, now)?;
    Ok(true)
}

fn prune(transaction: &Transaction<'_>, now: u64) -> Result<()> {
    transaction.execute("DELETE FROM notification_projection WHERE created_at<=?1 OR seq NOT IN (SELECT seq FROM notification_projection ORDER BY seq DESC LIMIT 2000)", [db(now.saturating_sub(604800))?])?;
    transaction.execute(
        "DELETE FROM notification_dedupe WHERE created_at<=?1",
        [db(now.saturating_sub(604800))?],
    )?;
    transaction.execute("DELETE FROM notification_dispatch WHERE seq NOT IN (SELECT seq FROM notification_projection)",[])?;
    Ok(())
}

pub(crate) fn blocked(
    transaction: &Transaction<'_>,
    unit: &str,
    blocked: &Value,
    now: u64,
) -> Result<()> {
    let prefix = format!("blocked:{unit}:");
    let fingerprint = blocked["fingerprint"]
        .as_str()
        .filter(|value| !value.is_empty());
    let key = fingerprint.map(|fingerprint| format!("{prefix}{fingerprint}"));
    transaction.execute("DELETE FROM notification_dedupe WHERE substr(key,1,length(?1))=?1 AND (?2 IS NULL OR key<>?2)", params![prefix,key])?;
    if let Some(key) = key {
        emit(
            transaction,
            &Event {
                kind: "blocked".into(),
                level: "urgent".into(),
                unit: Some(unit.into()),
                title: format!("{unit} needs you"),
                body: blocked["text"].as_str().unwrap_or_default().into(),
                key,
                data: blocked.clone(),
            },
            now,
        )?;
    }
    Ok(())
}

pub(crate) fn apply(connection: &mut Connection, request: Request, now: u64) -> Result<Reply> {
    if let Request::Read { after } = request {
        let mut statement = connection.prepare("SELECT payload FROM notification_projection WHERE seq>?1 AND created_at>?2 ORDER BY seq LIMIT 2000")?;
        let rows = statement.query_map(
            params![db(after)?, db(now.saturating_sub(604800))?],
            |row| row.get::<_, String>(0),
        )?;
        let mut events = Vec::new();
        let mut bytes = 0;
        for row in rows {
            let payload = row?;
            bytes += payload.len();
            if bytes > 4 * 1024 * 1024 {
                return Err(Error::StoreBusy);
            }
            events.push(serde_json::from_str(&payload)?);
        }
        return Ok(Reply::Events(events));
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut claimed = None;
    let is_claim = matches!(request, Request::Claim);
    match request {
        Request::Blocked {
            unit,
            blocked: dialog,
        } => {
            blocked(&transaction, &unit, &dialog, now)?;
        }
        Request::Claim => {
            use rusqlite::OptionalExtension;
            let pending:Option<(u64,String)> = transaction.query_row("SELECT p.seq,p.payload FROM notification_projection p JOIN notification_dispatch d ON d.seq=p.seq WHERE d.phase='pending' ORDER BY p.seq LIMIT 1",[],|row|Ok((unsigned(row,0)?,row.get(1)?))).optional()?;
            if let Some((seq, payload)) = pending {
                transaction.execute(
                    "UPDATE notification_dispatch SET phase='intended' WHERE seq=?1",
                    [db(seq)?],
                )?;
                let seen: u64 = transaction.query_row(
                    "SELECT coalesce((SELECT seen FROM notification_app_seen WHERE singleton=1),0)",
                    [],
                    |row| unsigned(row, 0),
                )?;
                claimed = Some((serde_json::from_str(&payload)?, seen));
            }
        }
        Request::Finish { seq, delivered } => {
            transaction.execute(
                "UPDATE notification_dispatch SET phase=?1 WHERE seq=?2 AND phase='intended'",
                params![if delivered { "delivered" } else { "unknown" }, db(seq)?],
            )?;
        }
        Request::Emit(event) => {
            emit(&transaction, &event, now)?;
        }
        Request::AppSeen => {
            transaction.execute("INSERT INTO notification_app_seen VALUES(1,?1) ON CONFLICT(singleton) DO UPDATE SET seen=excluded.seen",[db(now)?])?;
        }
        Request::Maintain { decision_days } => {
            prune(&transaction, now)?;
            let cutoff = db(now.saturating_sub(decision_days.saturating_mul(86400)))?;
            transaction.execute("DELETE FROM delivery_links WHERE decision IN (SELECT id FROM decisions WHERE (status='resolved' OR delivered=1) AND updated_at<?1) AND attempt IN (SELECT id FROM delivery_attempts WHERE confirmed=1)", [cutoff])?;
            transaction.execute("DELETE FROM decisions WHERE (status='resolved' OR delivered=1) AND updated_at<?1 AND NOT EXISTS(SELECT 1 FROM delivery_links WHERE decision=decisions.id)", [cutoff])?;
        }
        Request::Read { .. } => return Err(Error::InvalidRequest("notification read")),
    }
    transaction.commit()?;
    if is_claim {
        Ok(Reply::Claimed(claimed))
    } else {
        Ok(Reply::Updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blocked_dedupe_clears_and_sequence_survives_retention() -> Result<()> {
        let mut connection = Connection::open_in_memory()?;
        connection.execute_batch("CREATE TABLE meta(host_identity TEXT);INSERT INTO meta VALUES('fixture');CREATE TABLE events(transaction_id TEXT,kind TEXT,entity_id TEXT,revision INTEGER,visibility TEXT,payload TEXT,created_at INTEGER);")?;
        connection.execute_batch(SCHEMA)?;
        let transaction = connection.transaction()?;
        let dialog = json!({"fingerprint":"fixture-menu","text":"Continue?","kind":"permission","options":["Yes","No"]});
        blocked(&transaction, "fixture", &dialog, 1000000)?;
        blocked(&transaction, "fixture", &dialog, 1000001)?;
        let count: u64 =
            transaction.query_row("SELECT count(*) FROM notification_projection", [], |row| {
                unsigned(row, 0)
            })?;
        assert_eq!(count, 1);
        blocked(&transaction, "fixture", &Value::Null, 1000002)?;
        blocked(&transaction, "fixture", &dialog, 1000003)?;
        prune(&transaction, 2000000)?;
        blocked(&transaction, "fixture", &dialog, 2000001)?;
        let seq: u64 =
            transaction.query_row("SELECT seq FROM notification_projection", [], |row| {
                unsigned(row, 0)
            })?;
        assert_eq!(seq, 3);
        let count: u64 =
            transaction.query_row("SELECT count(*) FROM events", [], |row| unsigned(row, 0))?;
        assert_eq!(count, 3);
        transaction.commit()?;
        Ok(())
    }
    #[test]
    fn claimed_channel_delivery_is_never_automatically_retried() -> Result<()> {
        let mut connection = Connection::open_in_memory()?;
        connection.execute_batch("CREATE TABLE meta(host_identity TEXT);INSERT INTO meta VALUES('fixture');CREATE TABLE events(transaction_id TEXT,kind TEXT,entity_id TEXT,revision INTEGER,visibility TEXT,payload TEXT,created_at INTEGER);")?;
        connection.execute_batch(SCHEMA)?;
        let event = Event {
            kind: "framework".into(),
            level: "normal".into(),
            unit: None,
            title: "Fixture".into(),
            body: String::new(),
            key: "fixture:channel".into(),
            data: json!({}),
        };
        apply(&mut connection, Request::Emit(event), 1000000)?;
        assert!(matches!(
            apply(&mut connection, Request::Claim, 1000001)?,
            Reply::Claimed(Some(_))
        ));
        assert!(matches!(
            apply(&mut connection, Request::Claim, 1000002)?,
            Reply::Claimed(None)
        ));
        apply(
            &mut connection,
            Request::Finish {
                seq: 1,
                delivered: false,
            },
            1000003,
        )?;
        assert!(matches!(
            apply(&mut connection, Request::Claim, 1000004)?,
            Reply::Claimed(None)
        ));
        Ok(())
    }
}
