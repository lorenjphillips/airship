use super::{document::Document, permissions};
use crate::{
    operations::random_hex,
    paths::{OwnerLock, Paths},
    storage::{self, db},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};

pub enum Request {
    Show(String),
    PublicationState(String),
    PendingTags,
    TagApplied {
        unit: String,
        launch: String,
    },
    Notification,
    NotificationFinished {
        operation: String,
        host: String,
        delivered: bool,
    },
    PendingPush,
    RetryPush,
    PushAttempt {
        host: String,
        digest: String,
    },
    PushAcknowledged {
        host: String,
        digest: String,
    },
}
impl Request {
    pub(crate) fn bytes(&self) -> usize {
        match self {
            Self::Show(host) | Self::PublicationState(host) => host.len(),
            Self::TagApplied { unit, launch } => unit.len() + launch.len(),
            Self::NotificationFinished {
                operation, host, ..
            } => operation.len() + host.len(),
            Self::PushAcknowledged { host, digest } | Self::PushAttempt { host, digest } => {
                host.len() + digest.len()
            }
            _ => 0,
        }
    }
}

pub(crate) fn apply(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    request: Request,
    now: u64,
) -> storage::Result<Value> {
    owner.validate()?;
    match request {
        Request::PendingTags => {
            let rows = connection.prepare("SELECT unit,pane,name,launch,host FROM controller_tag_intents WHERE phase='intent' ORDER BY unit LIMIT 64")?.query_map([], |r| Ok(json!({"unit":r.get::<_,String>(0)?,"pane":r.get::<_,String>(1)?,"name":r.get::<_,String>(2)?,"launch":r.get::<_,String>(3)?,"host":r.get::<_,String>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!(rows))
        }
        Request::TagApplied { unit, launch } => {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            transaction.execute(
                "UPDATE controller_tag_intents SET phase='applied' WHERE unit=?1 AND launch=?2",
                params![unit, launch],
            )?;
            event(
                &transaction,
                "config.controller_tag_applied",
                &unit,
                json!({"launch":launch}),
                now,
            )?;
            transaction.commit()?;
            Ok(Value::Null)
        }
        Request::PublicationState(host) => {
            let state: Option<(String, bool)> = connection
                .query_row(
                    "SELECT digest,stale FROM config_host_push WHERE host=?1",
                    [&host],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            Ok(match state {
                Some((digest, stale)) => json!({"host":host,"digest":digest,"stale":stale}),
                None => json!({"host":host,"digest":null,"stale":true}),
            })
        }
        Request::Show(id) => {
            let document = Document::load(paths.home())
                .map_err(|_| storage::Error::InvalidRequest("host configuration"))?;
            let resolved = document
                .resolved(None, "", paths.home())
                .map_err(|_| storage::Error::InvalidRequest("host configuration"))?;
            let host = resolved["hosts"].get(&id).ok_or(storage::Error::NotFound)?;
            let mode =
                permissions::Mode::parse(host["permissions"]["mode"].as_str().unwrap_or("ask"))
                    .map_err(|_| storage::Error::InvalidRequest("host permissions"))?;
            let mut audit = connection.prepare("SELECT content FROM permission_audit WHERE host=?1 ORDER BY created_at DESC,rowid DESC LIMIT 20")?.query_map([&id], |r| r.get::<_, String>(0))?.map(|s| s.map_err(storage::Error::from).and_then(|s| serde_json::from_str::<Value>(&s).map_err(Into::into))).collect::<storage::Result<Vec<_>>>()?;
            audit.reverse();
            let changed: Option<(String, u64)> = connection
                .query_row(
                    "SELECT changed_by,changed_at FROM permission_state WHERE host=?1",
                    [&id],
                    |r| Ok((r.get(0)?, crate::storage::unsigned(r, 1)?)),
                )
                .optional()?;
            let pending = connection.prepare("SELECT p.unit,p.payload FROM runtime_pending_policy p JOIN units u ON u.id=p.unit WHERE u.host=?1 AND json_extract(p.payload,'$.applied')=0")?.query_map([&id], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let stale: bool = connection.query_row(
                "SELECT COALESCE((SELECT stale FROM config_host_push WHERE host=?1),0)",
                [&id],
                |r| r.get(0),
            )?;
            let units = permissions::units(connection, &id)?
                .into_iter()
                .filter(|u| u.mode != mode)
                .map(|u| u.id)
                .collect::<Vec<_>>();
            Ok(
                json!({"host":host,"permissions":{"mode":mode,"label":mode.label(),"source":"host","changed_by":changed.as_ref().map(|x| &x.0),"changed_at":changed.map(|x| x.1),"policy_stale":stale || !pending.is_empty(),"pending_apply":pending.into_iter().map(|(unit,_)| unit).collect::<Vec<_>>()},"affected_units":units,"audit_tail":audit,"version":if resolved["self"]==id {json!(airship_protocol::VERSION)}else{Value::Null},"reachable":if resolved["self"]==id {json!(true)}else{Value::Null}}),
            )
        }
        Request::Notification => {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row: Option<(String,String,String)> = transaction.query_row("SELECT operation,host,message FROM permission_notifications WHERE phase='pending' ORDER BY rowid LIMIT 1", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
            let Some((operation, host, message)) = row else {
                return Ok(Value::Null);
            };
            transaction.execute("UPDATE permission_notifications SET phase='unknown' WHERE operation=?1 AND host=?2", params![operation,host])?;
            transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'permissions.notification_attempt',?2,1,'public','{}',?3)", params![random_hex(16)?,host,db(now)?])?;
            transaction.commit()?;
            Ok(json!({"operation":operation,"host":host,"message":message}))
        }
        Request::NotificationFinished {
            operation,
            host,
            delivered,
        } => {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            transaction.execute("UPDATE permission_notifications SET phase=?3 WHERE operation=?1 AND host=?2 AND phase='unknown'", params![operation,host,if delivered {"delivered"} else {"unknown"}])?;
            event(
                &transaction,
                "permissions.notification_result",
                &host,
                json!({"operation":operation,"delivered":delivered}),
                now,
            )?;
            transaction.commit()?;
            Ok(Value::Null)
        }
        Request::PushAttempt { host, digest } => {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            transaction.execute("INSERT INTO config_push_retry VALUES(?1,?2,?3+30,1) ON CONFLICT(host) DO UPDATE SET digest=excluded.digest,next_attempt=?3+min(300,30*(attempts+1)),attempts=min(10,attempts+1)",params![host,digest,db(now)?])?;
            event(
                &transaction,
                "config.push_attempt",
                &host,
                json!({"digest":digest}),
                now,
            )?;
            transaction.commit()?;
            Ok(Value::Null)
        }
        request @ (Request::PendingPush | Request::RetryPush) => {
            let retry = matches!(request, Request::RetryPush);
            let rows = connection.prepare("SELECT p.host,p.digest,h.content FROM config_host_push p JOIN config_host_publications h ON h.host=p.host AND h.digest=p.digest JOIN config_publications c ON c.operation=h.operation WHERE p.stale=1 AND h.local=0 AND h.content!='' AND c.phase='applied' AND (?1=0 OR NOT EXISTS(SELECT 1 FROM config_push_retry r WHERE r.host=p.host AND r.digest=p.digest AND r.next_attempt>?2)) AND h.rowid=(SELECT max(rowid) FROM config_host_publications WHERE host=p.host AND digest=p.digest) ORDER BY COALESCE((SELECT next_attempt FROM config_push_retry WHERE host=p.host),0),p.host LIMIT 64")?.query_map(params![retry,db(now)?], |r| Ok(json!({"host":r.get::<_,String>(0)?,"digest":r.get::<_,String>(1)?,"body":r.get::<_,String>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let rows = json!(rows);
            if serde_json::to_vec(&rows)?.len() > 4 * 1024 * 1024 {
                return Err(storage::Error::StoreBusy);
            }
            Ok(rows)
        }
        Request::PushAcknowledged { host, digest } => {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            transaction.execute(
                "UPDATE config_host_push SET stale=0,pushed_at=?3 WHERE host=?1 AND digest=?2",
                params![host, digest, db(now)?],
            )?;
            transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'config.host_pushed',?2,1,'public',?3,?4)", params![random_hex(16)?,host,json!({"digest":digest}).to_string(),db(now)?])?;
            transaction.execute(
                "DELETE FROM config_push_retry WHERE host=?1 AND digest=?2",
                params![host, digest],
            )?;
            transaction.execute("UPDATE config_host_publications SET content='' WHERE host=?1 AND digest=?2 AND EXISTS(SELECT 1 FROM config_host_push WHERE host=?1 AND digest=?2 AND stale=0)", params![host,digest])?;
            transaction.commit()?;
            Ok(Value::Null)
        }
    }
}

fn event(
    transaction: &rusqlite::Transaction<'_>,
    kind: &str,
    entity: &str,
    payload: Value,
    now: u64,
) -> storage::Result<()> {
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,?2,?3,1,'public',?4,?5)",params![random_hex(16)?,kind,entity,payload.to_string(),db(now)?])?;
    Ok(())
}
