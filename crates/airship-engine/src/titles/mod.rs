mod backfill;
mod derive;
mod work;
pub use derive::{candidate, phrase};
pub use work::{Request, request};

use crate::storage::{self, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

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

fn bind(db: &Connection, unit: &str) -> Result<String> {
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
        db.execute("UPDATE conversation_titles SET manual=coalesce(manual,(SELECT manual FROM conversation_titles WHERE unit=?1 AND key=?3)),local=coalesce(local,(SELECT local FROM conversation_titles WHERE unit=?1 AND key=?3)),first_user=coalesce(first_user,(SELECT first_user FROM conversation_titles WHERE unit=?1 AND key=?3)) WHERE unit=?1 AND key=?2", params![unit,key,provisional])?;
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
                .filter(|_| enabled || source == "manual")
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
    db.execute("UPDATE conversation_titles SET manual=?3,epoch=epoch+1,attempts=2 WHERE unit=?1 AND key=?2", params![unit,key,title])?;
    Ok(())
}

pub(crate) fn import(db: &Connection, unit: &str, saved: &Value) -> Result<()> {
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
    now: u64,
) -> Result<bool> {
    if mode(db)? == "off" {
        return Ok(false);
    }
    let key = bind(db, unit)?;
    let mut changed = false;
    if let Some(user) = events.iter().find(|event| event.kind == "user") {
        let first = input(db, unit, &user.text)?;
        changed |= first;
        if first && (!user.ts.is_finite() || user.ts < now.saturating_sub(300) as f64) {
            db.execute(
                "UPDATE conversation_titles SET attempts=2 WHERE unit=?1 AND key=?2",
                params![unit, key],
            )?;
        }
    }
    if let Some(reply) = events
        .iter()
        .find(|event| event.kind == "assistant" && !event.text.trim().is_empty())
    {
        db.execute("UPDATE conversation_titles SET first_reply=?3 WHERE unit=?1 AND key=?2 AND first_reply IS NULL AND first_user IS NOT NULL", params![unit,key,reply.text.chars().take(1000).collect::<String>()])?;
    }
    if let Some(title) = native.and_then(candidate) {
        changed |= db.execute("UPDATE conversation_titles SET runtime=?3,epoch=epoch+1 WHERE unit=?1 AND key=?2 AND runtime IS NULL", params![unit,key,title])? > 0;
    }
    Ok(changed)
}

pub(crate) fn input(db: &Connection, unit: &str, text: &str) -> Result<bool> {
    if mode(db)? == "off" {
        return Ok(false);
    }
    let key = bind(db, unit)?;
    Ok(db.execute("UPDATE conversation_titles SET local=?3,first_user=?4 WHERE unit=?1 AND key=?2 AND local IS NULL", params![unit,key,phrase(text),text.chars().take(1000).collect::<String>()])? > 0)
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
