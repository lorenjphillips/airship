mod backfill;
mod derive;
mod work;
pub use derive::{candidate, phrase, placeholder};
pub use work::{Request, request};

use crate::storage::{self, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fence {
    pub launch: Option<String>,
    pub conversation: Option<u64>,
    pub session: Option<String>,
}

impl Fence {
    pub fn admits(&self, launch: &str, conversation: u64, session: Option<&str>) -> bool {
        self.launch.as_deref().is_none_or(|seen| seen == launch)
            && self.conversation.is_none_or(|seen| seen == conversation)
            && match self.session.as_deref() {
                None => true,
                Some("") => session.is_none() || self.launch.is_some(),
                Some(seen) => session == Some(seen),
            }
    }
}

pub(crate) fn key(db: &Connection, unit: &str) -> Result<String> {
    let (launch, session): (String, Option<String>) = db.query_row(
        "SELECT launch_id,session_id FROM units WHERE id=?1",
        [unit],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(session
        .map(|session| format!("session:{session}"))
        .unwrap_or(format!(
            "launch:{launch}:{}",
            crate::units::conversation::revision(db, unit)?
        )))
}

pub(crate) fn bind(db: &Connection, unit: &str) -> Result<String> {
    let key = key(db, unit)?;
    let launch: String =
        db.query_row("SELECT launch_id FROM units WHERE id=?1", [unit], |row| {
            row.get(0)
        })?;
    let provisional = format!(
        "launch:{launch}:{}",
        crate::units::conversation::revision(db, unit)?
    );
    db.execute(
        "INSERT OR IGNORE INTO conversation_titles(unit,key) VALUES(?1,?2)",
        params![unit, key],
    )?;
    if key != provisional {
        db.execute("UPDATE conversation_titles SET manual=coalesce(manual,(SELECT manual FROM conversation_titles WHERE unit=?1 AND key=?3)),runtime=coalesce(runtime,(SELECT runtime FROM conversation_titles WHERE unit=?1 AND key=?3)),generated=coalesce(generated,(SELECT generated FROM conversation_titles WHERE unit=?1 AND key=?3)),local=coalesce(local,(SELECT local FROM conversation_titles WHERE unit=?1 AND key=?3)),attempts=max(attempts,coalesce((SELECT attempts FROM conversation_titles WHERE unit=?1 AND key=?3),0)),epoch=max(epoch,coalesce((SELECT epoch FROM conversation_titles WHERE unit=?1 AND key=?3),0)),first_user=NULL,first_reply=NULL WHERE unit=?1 AND key=?2 AND EXISTS(SELECT 1 FROM conversation_titles WHERE unit=?1 AND key=?3)", params![unit,key,provisional])?;
        db.execute(
            "DELETE FROM conversation_titles WHERE unit=?1 AND key=?2",
            params![unit, provisional],
        )?;
    }
    Ok(key)
}

pub(crate) fn read(db: &Connection, unit: &str, key: &str) -> Result<Value> {
    let record = db.query_row("SELECT manual,runtime,generated,local FROM conversation_titles WHERE unit=?1 AND key=?2", params![unit,key], |row| Ok([row.get::<_,Option<String>>(0)?,row.get(1)?,row.get(2)?,row.get(3)?])).optional()?;
    let enabled = mode(db)? != "off";
    let selected = record
        .into_iter()
        .flatten()
        .zip(["manual", "runtime", "generated", "local"])
        .find_map(|(title, source)| {
            title
                .filter(|title| source == "manual" || enabled && !placeholder(title))
                .map(|title| (title, source))
        });
    Ok(match selected {
        Some((title, source)) => json!({"title":title,"title_source":source}),
        None => json!({"title":null,"title_source":null}),
    })
}

pub(crate) fn decorate(db: &Connection, unit: &str, key: &str, value: &mut Value) -> Result<()> {
    let title = read(db, unit, key)?;
    value["title"] = title["title"].clone();
    value["title_source"] = title["title_source"].clone();
    value["title_edit_supported"] = json!(true);
    Ok(())
}

pub(crate) fn manual(db: &Connection, unit: &str, title: Option<String>) -> Result<()> {
    if title.as_deref().is_some_and(|title| {
        title.trim().is_empty()
            || title.chars().count() > 120
            || title.chars().any(char::is_control)
    }) {
        return Err(storage::Error::InvalidRequest("title"));
    }
    let key = bind(db, unit)?;
    db.execute("UPDATE conversation_titles SET manual=?3,epoch=epoch+1,attempts=2,first_user=NULL,first_reply=NULL WHERE unit=?1 AND key=?2", params![unit,key,title])?;
    Ok(())
}

pub(crate) fn rename(db: &Connection, unit: &str, title: Option<String>, now: u64) -> Result<()> {
    manual(db, unit, title)?;
    changed(db, unit, now)
}

pub(crate) fn changed(db: &Connection, unit: &str, now: u64) -> Result<()> {
    db.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'unit.title_changed',?2,1,'public','{}',?3)", params![crate::operations::random_hex(16)?,unit,storage::db(now)?])?;
    Ok(())
}

pub(crate) fn export(db: &Connection, unit: &str) -> Result<Value> {
    let key = key(db, unit)?;
    Ok(db.query_row("SELECT manual,runtime,generated,local,epoch,attempts FROM conversation_titles WHERE unit=?1 AND key=?2", params![unit,key], |row| Ok(json!({"manual":row.get::<_,Option<String>>(0)?,"runtime":row.get::<_,Option<String>>(1)?,"generated":row.get::<_,Option<String>>(2)?,"local":row.get::<_,Option<String>>(3)?,"epoch":storage::unsigned(row,4)?,"attempts":storage::unsigned(row,5)?}))).optional()?.unwrap_or(Value::Null))
}

pub(crate) fn import(db: &Connection, unit: &str, saved: &Value) -> Result<()> {
    if saved.get("attempts").is_some() {
        let key = bind(db, unit)?;
        for source in ["manual", "runtime", "generated", "local"] {
            if let Some(title) = saved[source].as_str().filter(|title| {
                !title.is_empty()
                    && title.chars().count() <= 120
                    && !title.chars().any(char::is_control)
            }) {
                db.execute(&format!("UPDATE conversation_titles SET {source}=?3,attempts=2,epoch=?4 WHERE unit=?1 AND key=?2"), params![unit,key,title,storage::db(saved["epoch"].as_u64().unwrap_or(0))?])?;
            }
        }
        db.execute(
            "UPDATE conversation_titles SET attempts=2,epoch=?3 WHERE unit=?1 AND key=?2",
            params![
                unit,
                key,
                storage::db(saved["epoch"].as_u64().unwrap_or(0))?
            ],
        )?;
        return Ok(());
    }
    let Some(title) = saved["title"].as_str().filter(|title| {
        !title.is_empty() && title.chars().count() <= 120 && !title.chars().any(char::is_control)
    }) else {
        return Ok(());
    };
    let source = saved["title_source"].as_str().unwrap_or_default();
    if !["manual", "runtime", "generated", "local"].contains(&source) {
        return Ok(());
    }
    let key = bind(db, unit)?;
    db.execute("UPDATE conversation_titles SET manual=CASE WHEN ?3='manual' THEN ?4 ELSE manual END,runtime=CASE WHEN ?3='runtime' THEN ?4 ELSE runtime END,generated=CASE WHEN ?3='generated' THEN ?4 ELSE generated END,local=CASE WHEN ?3='local' THEN ?4 ELSE local END,attempts=2 WHERE unit=?1 AND key=?2", params![unit,key,source,title])?;
    Ok(())
}

pub(crate) fn observe(
    db: &Connection,
    unit: &str,
    events: &[crate::runtimes::TranscriptEvent],
    native: Option<&str>,
    _now: u64,
) -> Result<bool> {
    if mode(db)? == "off" {
        return Ok(false);
    }
    let key = bind(db, unit)?;
    let mut changed = false;
    let spoken = || events.iter().filter(|event| event.kind == "user").take(8);
    if let Some(user) = spoken()
        .find(|event| phrase(&event.text) != "New conversation")
        .or_else(|| spoken().next())
    {
        changed |= input(db, unit, &user.text)?;
    }
    if let Some(native) = native {
        let title = candidate(native);
        changed |= db.execute("UPDATE conversation_titles SET runtime=?3,epoch=epoch+1 WHERE unit=?1 AND key=?2 AND runtime IS NOT ?3", params![unit,key,title])? > 0;
    }
    Ok(changed)
}

pub(crate) fn input(db: &Connection, unit: &str, text: &str) -> Result<bool> {
    if mode(db)? == "off" {
        return Ok(false);
    }
    let key = bind(db, unit)?;
    Ok(db.execute("UPDATE conversation_titles SET local=?3,first_user=NULL,first_reply=NULL,attempts=2 WHERE unit=?1 AND key=?2 AND (local IS NULL OR local='New conversation') AND local IS NOT ?3", params![unit,key,phrase(text)])? > 0)
}

fn mode(db: &Connection) -> Result<String> {
    db.query_row("SELECT mode FROM title_settings WHERE id=1", [], |row| {
        row.get(0)
    })
    .map_err(Into::into)
}

pub(crate) fn apply(db: &mut Connection, request: Request, now: u64) -> Result<Value> {
    work::apply(db, request, now)
}

#[cfg(test)]
mod tests;
