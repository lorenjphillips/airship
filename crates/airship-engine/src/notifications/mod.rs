mod audience;
pub mod channels;
use crate::{
    operations::random_hex,
    storage::{self, Error, Result, db, unsigned},
};
pub use audience::Attention;
use audience::Subject;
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

const OVERDUE: u64 = 600;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Blocked,
    Decision,
    Exited,
    Framework,
    FrameworkError,
    Move,
    PermissionChanged,
    RefreshGiveup,
    Refreshed,
    RestartGiveup,
    Restarted,
    StopFailure,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    #[serde(rename = "type")]
    pub kind: Kind,
    pub unit: Option<String>,
    pub title: String,
    pub body: String,
    pub key: String,
    pub data: Value,
}

pub enum Request {
    Blocked { unit: String, blocked: Value },
    Escalate,
    Claim,
    Finish { seq: u64, delivered: bool },
    Read { after: u64 },
    Emit(Event),
    AppSeen,
    Maintain { decision_days: u64 },
}

pub enum Reply {
    Claimed(Option<(Value, u64)>),
    Escalated(bool),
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
    let name = event.unit.as_deref();
    let subject = match name {
        Some(name) => Subject::find(transaction, name)?,
        None => None,
    };
    let title = match (&subject, name) {
        (Some(subject), _) => subject.title(transaction)?,
        (None, Some(name)) if !crate::titles::placeholder(name) => name.into(),
        _ => "A unit".into(),
    };
    let attention = audience::classify(event, subject.as_ref());
    record(transaction, event, &title, attention, now)
}

pub(crate) fn exited(
    transaction: &Transaction<'_>,
    unit: &str,
    launch: &str,
    now: u64,
) -> Result<bool> {
    let event = Event {
        kind: Kind::Exited,
        unit: Some(unit.into()),
        title: "{unit} exited".into(),
        body: String::new(),
        key: format!("exited:{unit}:{launch}"),
        data: json!({"launch":launch}),
    };
    emit(transaction, &event, now)
}

pub(crate) fn ended(
    transaction: &Transaction<'_>,
    unit: &crate::units::Unit,
    phase: &str,
    now: u64,
) -> Result<()> {
    if phase != "stopped" || unit.phase == phase {
        return Ok(());
    }
    let settled = crate::units::move_hooks::lease(transaction, &unit.id)?.is_none()
        && crate::units::session_ops::state(transaction, &unit.id)?
            .refresh
            .is_none()
        && !audience::requested(transaction, &unit.name)?;
    if settled {
        exited(transaction, &unit.name, &unit.launch_id, now)?;
    }
    Ok(())
}

fn escalate(transaction: &Transaction<'_>, now: u64) -> Result<bool> {
    let cutoff = db(now.saturating_sub(OVERDUE))?;
    let mut raised = false;
    for (title, event) in audience::overdue(transaction, cutoff)? {
        raised |= record(transaction, &event, &title, Attention::NeedsYou, now)?;
    }
    Ok(raised)
}

fn record(
    transaction: &Transaction<'_>,
    event: &Event,
    unit: &str,
    attention: Attention,
    now: u64,
) -> Result<bool> {
    if event.key.is_empty() || serde_json::to_vec(event)?.len() > 64 * 1024 {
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
    value["title"] = json!(event.title.replace("{unit}", unit));
    value["attention"] = json!(attention);
    value["level"] = json!(attention.level());
    value["seq"] = json!(seq);
    value["ts"] = json!(now);
    value["host"] = json!(host);
    transaction.execute(
        "INSERT INTO notification_projection VALUES(?1,?2,?3)",
        params![db(seq)?, db(now)?, value.to_string()],
    )?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'notification.created',?2,?3,'public',?4,?5)", params![random_hex(16)?,event.unit.as_deref().unwrap_or(&host),db(seq)?,json!({"seq":seq,"type":event.kind,"attention":attention,"level":attention.level(),"unit":event.unit}).to_string(),db(now)?])?;
    if attention != Attention::Activity {
        transaction.execute(
            "INSERT INTO notification_dispatch VALUES(?1,'pending')",
            [db(seq)?],
        )?;
    }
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
    transaction.execute("DELETE FROM notification_dedupe WHERE (substr(key,1,length(?1))=?1 OR substr(key,1,length(?1)+8)='waiting:'||?1) AND (?2 IS NULL OR key NOT IN (?2,'waiting:'||?2))", params![prefix,key])?;
    if let Some(key) = key {
        emit(
            transaction,
            &Event {
                kind: Kind::Blocked,
                unit: Some(unit.into()),
                title: "{unit} needs you".into(),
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
    if matches!(request, Request::Escalate) {
        let raised = escalate(&transaction, now)?;
        transaction.commit()?;
        return Ok(Reply::Escalated(raised));
    }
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
        Request::Read { .. } | Request::Escalate => {
            return Err(Error::InvalidRequest("notification read"));
        }
    }
    transaction.commit()?;
    if is_claim {
        Ok(Reply::Claimed(claimed))
    } else {
        Ok(Reply::Updated)
    }
}

#[cfg(test)]
mod audience_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blocked_dedupe_clears_and_sequence_survives_retention() -> Result<()> {
        let mut connection = Connection::open_in_memory()?;
        storage::initialize_schema(&connection)?;
        connection.execute(
            "INSERT INTO meta VALUES(1,2,'fixture','generation',0,0,1,0,0)",
            [],
        )?;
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
        storage::initialize_schema(&connection)?;
        connection.execute(
            "INSERT INTO meta VALUES(1,2,'fixture','generation',0,0,1,0,0)",
            [],
        )?;
        let event = Event {
            kind: Kind::Framework,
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
