mod fold;
mod index;
mod search;
mod title_search;
mod usage;

use crate::{paths::Paths, storage};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS retained_account_usage(unit TEXT NOT NULL,runtime TEXT NOT NULL,account TEXT NOT NULL,data TEXT NOT NULL,observed REAL NOT NULL,PRIMARY KEY(unit,runtime,account));
CREATE TABLE IF NOT EXISTS retained_session_purges(unit TEXT NOT NULL,launch TEXT NOT NULL,PRIMARY KEY(unit,launch));
CREATE TABLE IF NOT EXISTS retained_sessions(unit TEXT NOT NULL,launch TEXT NOT NULL,runtime TEXT NOT NULL,session TEXT NOT NULL,name TEXT NOT NULL,host TEXT NOT NULL,cwd TEXT NOT NULL,env TEXT NOT NULL,path TEXT,offset INTEGER NOT NULL DEFAULT 0,started INTEGER NOT NULL,observed INTEGER NOT NULL,ended INTEGER,PRIMARY KEY(unit,launch,runtime,session));
CREATE TABLE IF NOT EXISTS retained_session_state(id INTEGER PRIMARY KEY,token BLOB NOT NULL,seeded INTEGER NOT NULL);
INSERT OR IGNORE INTO retained_session_state VALUES(1,randomblob(16),0);
CREATE TRIGGER IF NOT EXISTS retained_session_removed AFTER DELETE ON retained_sessions BEGIN
 UPDATE retained_session_state SET token=randomblob(16) WHERE id=1;
END;
CREATE TRIGGER IF NOT EXISTS retained_session_reassigned AFTER UPDATE OF runtime,session ON retained_sessions
WHEN OLD.runtime<>NEW.runtime OR OLD.session<>NEW.session BEGIN
 UPDATE retained_session_state SET token=randomblob(16) WHERE id=1;
END;
CREATE TABLE IF NOT EXISTS title_backfill(unit TEXT NOT NULL,session TEXT NOT NULL,runtime TEXT NOT NULL,path TEXT NOT NULL,offset INTEGER NOT NULL DEFAULT 0,pending INTEGER NOT NULL DEFAULT 1,next_at INTEGER NOT NULL DEFAULT 0,custom_seen INTEGER NOT NULL DEFAULT 0,skipping INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(unit,session));
CREATE INDEX IF NOT EXISTS title_backfill_pending ON title_backfill(next_at,unit,session) WHERE pending=1;
CREATE TRIGGER IF NOT EXISTS title_backfill_insert AFTER INSERT ON retained_sessions WHEN NEW.path IS NOT NULL BEGIN
 INSERT OR IGNORE INTO title_backfill(unit,session,runtime,path) VALUES(NEW.unit,NEW.session,NEW.runtime,NEW.path);
END;
CREATE TRIGGER IF NOT EXISTS title_backfill_update AFTER UPDATE OF path,offset ON retained_sessions WHEN NEW.path IS NOT NULL AND (NEW.path IS NOT OLD.path OR NEW.offset<>OLD.offset) BEGIN
 INSERT INTO title_backfill(unit,session,runtime,path) VALUES(NEW.unit,NEW.session,NEW.runtime,NEW.path) ON CONFLICT(unit,session) DO UPDATE SET pending=1,next_at=0,custom_seen=CASE WHEN path<>excluded.path THEN 0 ELSE custom_seen END,offset=CASE WHEN path<>excluded.path THEN 0 ELSE offset END,path=excluded.path;
END;
CREATE TRIGGER IF NOT EXISTS title_backfill_delete AFTER DELETE ON retained_sessions WHEN NOT EXISTS(SELECT 1 FROM retained_sessions WHERE unit=OLD.unit AND session=OLD.session) BEGIN
 DELETE FROM title_backfill WHERE unit=OLD.unit AND session=OLD.session;
END;
CREATE TRIGGER IF NOT EXISTS forget_conversation_title AFTER DELETE ON retained_sessions WHEN NOT EXISTS(SELECT 1 FROM retained_sessions WHERE unit=OLD.unit AND session=OLD.session) AND NOT EXISTS(SELECT 1 FROM units WHERE id=OLD.unit AND session_id=OLD.session AND closed IS NULL) BEGIN
 DELETE FROM conversation_titles WHERE unit=OLD.unit AND key='session:'||OLD.session;
END;
CREATE TRIGGER IF NOT EXISTS retained_account_usage_forget AFTER DELETE ON retained_sessions WHEN NOT EXISTS(SELECT 1 FROM retained_sessions WHERE unit=OLD.unit AND runtime=OLD.runtime) BEGIN
 DELETE FROM retained_account_usage WHERE unit=OLD.unit AND runtime=OLD.runtime;
END;
CREATE INDEX IF NOT EXISTS retained_session_owners ON retained_sessions(runtime,session,unit);
DROP INDEX IF EXISTS retained_session_lookup;
CREATE INDEX IF NOT EXISTS retained_name_session ON retained_sessions(name,session);
CREATE INDEX IF NOT EXISTS retained_session_unit ON retained_sessions(session,unit);
CREATE TRIGGER IF NOT EXISTS retain_session_insert AFTER INSERT ON units WHEN NEW.session_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM retained_session_purges WHERE unit=NEW.id AND launch=NEW.launch_id) BEGIN
 INSERT OR IGNORE INTO retained_sessions(unit,launch,runtime,session,name,host,cwd,env,started,observed,ended) VALUES(NEW.id,NEW.launch_id,json_extract(NEW.spec,'$.runtime'),NEW.session_id,NEW.name,NEW.host,json_extract(NEW.spec,'$.cwd'),coalesce(json_extract(NEW.spec,'$.launch.env'),'{}'),NEW.started,NEW.started,NEW.closed);
END;
CREATE TRIGGER IF NOT EXISTS retain_session_update BEFORE UPDATE ON units BEGIN
 INSERT OR IGNORE INTO retained_sessions(unit,launch,runtime,session,name,host,cwd,env,started,observed,ended) SELECT OLD.id,OLD.launch_id,json_extract(OLD.spec,'$.runtime'),OLD.session_id,OLD.name,OLD.host,json_extract(OLD.spec,'$.cwd'),coalesce(json_extract(OLD.spec,'$.launch.env'),'{}'),OLD.started,OLD.started,OLD.closed WHERE OLD.session_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM retained_session_purges WHERE unit=OLD.id AND launch=OLD.launch_id);
 INSERT OR IGNORE INTO retained_sessions(unit,launch,runtime,session,name,host,cwd,env,started,observed,ended) SELECT NEW.id,NEW.launch_id,json_extract(NEW.spec,'$.runtime'),NEW.session_id,NEW.name,NEW.host,json_extract(NEW.spec,'$.cwd'),coalesce(json_extract(NEW.spec,'$.launch.env'),'{}'),NEW.started,NEW.started,NEW.closed WHERE NEW.session_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM retained_session_purges WHERE unit=NEW.id AND launch=NEW.launch_id);
 UPDATE retained_sessions SET ended=observed WHERE unit=OLD.id AND launch=OLD.launch_id AND session=OLD.session_id AND (NEW.session_id IS NOT OLD.session_id OR NEW.launch_id<>OLD.launch_id);
 UPDATE retained_sessions SET name=NEW.name,ended=coalesce(NEW.closed,ended) WHERE unit=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS retain_session_forget BEFORE DELETE ON unit_history BEGIN
 INSERT OR IGNORE INTO retained_session_purges SELECT OLD.unit_id,OLD.launch_id WHERE NOT EXISTS(SELECT 1 FROM units WHERE id=OLD.unit_id AND launch_id=OLD.launch_id AND closed IS NULL);
 DELETE FROM retained_sessions WHERE unit=OLD.unit_id AND launch=OLD.launch_id AND EXISTS(SELECT 1 FROM retained_session_purges WHERE unit=OLD.unit_id AND launch=OLD.launch_id);
END;
";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Search {
    pub host: String,
    pub query: String,
    pub unit: String,
    pub limit: usize,
    pub before: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Transcript {
    pub host: String,
    pub unit: String,
    pub session: String,
    pub tail: usize,
    pub before: String,
    pub full: String,
    pub around: String,
}

#[derive(Serialize)]
pub enum Request {
    Search(Search),
    Transcript(Transcript),
    Usage { host: String },
    AccountUsage,
    HistoryUsage { key: Option<String> },
}

impl Request {
    pub(crate) fn bytes(&self) -> storage::Result<usize> {
        let bytes = serde_json::to_vec(self)?.len();
        if bytes > 16 * 1024 {
            return Err(storage::Error::StoreBusy);
        }
        Ok(bytes)
    }
}

pub async fn request(writer: &storage::Writer, request: Request) -> storage::Result<Value> {
    match writer.submit(storage::DbRequest::Sessions(request)).await? {
        storage::DbReply::Sessions(value) => Ok(value),
        _ => Err(storage::Error::Closed),
    }
}

pub(crate) fn observe(
    connection: &Connection,
    projection: &crate::observations::Projection,
    now: u64,
) -> storage::Result<()> {
    let Some(session) = projection.fence.session.as_deref() else {
        return Ok(());
    };
    connection.execute("INSERT OR IGNORE INTO retained_sessions(unit,launch,runtime,session,name,host,cwd,env,started,observed,ended) SELECT id,launch_id,json_extract(spec,'$.runtime'),session_id,name,host,json_extract(spec,'$.cwd'),coalesce(json_extract(spec,'$.launch.env'),'{}'),started,started,closed FROM units WHERE id=?1 AND session_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM retained_session_purges p WHERE p.unit=units.id AND p.launch=units.launch_id)",[&projection.fence.unit])?;
    let env: Option<String> = connection
        .query_row(
            "SELECT env FROM retained_sessions WHERE unit=?1 AND launch=?2 AND runtime=?3 LIMIT 1",
            params![
                projection.fence.unit,
                projection.fence.launch,
                projection.runtime
            ],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(env) = env
        && let Some(observed) = projection.data["usage"]["observed_at"]
            .as_f64()
            .filter(|observed| observed.is_finite())
        && projection.data["usage"]["windows"]
            .as_array()
            .is_some_and(|windows| !windows.is_empty())
    {
        let account = crate::runtimes::accounts::of(
            &projection.runtime,
            &serde_json::from_str(&env).unwrap_or_default(),
        );
        let previous: Option<String> = connection
            .query_row(
                "SELECT data FROM retained_account_usage WHERE unit=?1 AND runtime=?2 AND account=?3",
                params![projection.fence.unit, projection.runtime, account],
                |row| row.get(0),
            )
            .optional()?;
        let previous: Value = previous
            .map(|value| serde_json::from_str(&value))
            .transpose()?
            .unwrap_or(Value::Null);
        let mut usage = projection.data["usage"].clone();
        let mut windows = previous["windows"].as_array().cloned().unwrap_or_default();
        if let Some(updates) = usage["windows"].as_array() {
            for update in updates {
                if let Some(old) = windows.iter_mut().find(|old| old["id"] == update["id"]) {
                    if old["observed_at"].as_f64().unwrap_or(0.0)
                        <= update["observed_at"].as_f64().unwrap_or(0.0)
                    {
                        *old = update.clone();
                    }
                } else if windows.len() < 64 {
                    windows.push(update.clone());
                }
            }
        }
        let observed = observed.max(previous["observed_at"].as_f64().unwrap_or(0.0));
        usage["observed_at"] = serde_json::json!(observed);
        usage["windows"] = serde_json::json!(windows);
        if usage["plan"].is_null() {
            usage["plan"] = previous["plan"].clone();
        }
        connection.execute("INSERT INTO retained_account_usage VALUES(?1,?2,?3,?4,?5) ON CONFLICT(unit,runtime,account) DO UPDATE SET data=excluded.data,observed=excluded.observed WHERE data<>excluded.data",params![projection.fence.unit,projection.runtime,account,serde_json::to_string(&usage)?,observed])?;
    }
    let path = projection.data["observation"]["transcript"]
        .as_str()
        .or_else(|| projection.data["transcript"].as_str());
    connection.execute("UPDATE retained_sessions SET path=coalesce(?1,path),offset=?2,observed=?3 WHERE unit=?4 AND launch=?5 AND runtime=?6 AND session=?7", params![path,storage::db(projection.data["offset"].as_u64().unwrap_or(0))?,storage::db(now)?,projection.fence.unit,projection.fence.launch,projection.runtime,session])?;
    Ok(())
}

pub(crate) fn seed(connection: &Connection) -> storage::Result<()> {
    if !connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('title_backfill') WHERE name='skipping')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        connection.execute(
            "ALTER TABLE title_backfill ADD COLUMN skipping INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    let seeded: i64 = connection.query_row(
        "SELECT seeded FROM retained_session_state WHERE id=1",
        [],
        |row| row.get(0),
    )?;
    if seeded >= 2 {
        return Ok(());
    }
    connection.execute("INSERT OR IGNORE INTO title_backfill(unit,session,runtime,path) SELECT unit,session,runtime,path FROM retained_sessions WHERE path IS NOT NULL;", [])?;
    if seeded == 0 {
        connection.execute("INSERT OR IGNORE INTO retained_sessions(unit,launch,runtime,session,name,host,cwd,env,started,observed,ended) SELECT id,launch_id,json_extract(spec,'$.runtime'),session_id,name,host,json_extract(spec,'$.cwd'),coalesce(json_extract(spec,'$.launch.env'),'{}'),started,started,closed FROM units WHERE session_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM retained_session_purges p WHERE p.unit=units.id AND p.launch=units.launch_id)", [])?;
        connection.execute("INSERT OR IGNORE INTO retained_sessions(unit,launch,runtime,session,name,host,cwd,env,started,observed,ended) SELECT h.unit_id,h.launch_id,h.runtime,h.session_id,h.name,h.host,h.cwd,coalesce(json_extract(s.spec,'$.launch.env'),'{}'),h.started,h.closed,h.closed FROM unit_history h LEFT JOIN unit_launch_specs s ON s.launch=h.launch_id WHERE h.session_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM retained_session_purges p WHERE p.unit=h.unit_id AND p.launch=h.launch_id)", [])?;
    }
    connection.execute("UPDATE retained_session_state SET seeded=2 WHERE id=1", [])?;
    Ok(())
}

pub(crate) fn apply(
    connection: &mut Connection,
    paths: &Paths,
    request: Request,
    now: u64,
) -> storage::Result<Value> {
    let result = match request {
        Request::Search(request) => search::run(connection, paths, request, now),
        Request::Transcript(request) => search::transcript(connection, paths, request, now),
        Request::Usage { host } => usage::run(connection, paths, &host, now),
        Request::AccountUsage => usage::accounts(connection),
        Request::HistoryUsage { key } => usage::history(connection, paths, key.as_deref(), now),
    };
    match result {
        Err(storage::Error::Sqlite(failure))
            if failure.sqlite_error_code().is_some_and(|code| {
                matches!(
                    code,
                    rusqlite::ErrorCode::DatabaseBusy
                        | rusqlite::ErrorCode::DatabaseLocked
                        | rusqlite::ErrorCode::OperationInterrupted
                )
            }) =>
        {
            Err(storage::Error::DeliveryCode("timeout"))
        }
        result => result,
    }
}

#[cfg(test)]
mod tests;
