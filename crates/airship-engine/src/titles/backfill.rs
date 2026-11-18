use super::*;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;

pub(super) fn run(db: &Connection, now: u64) -> Result<Option<String>> {
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='title_backfill')",
        [],
        |row| row.get(0),
    )?;
    if !exists || mode(db)? == "off" {
        return Ok(None);
    }
    let row: Option<(String,String,String,String,u64,bool)> = db.query_row("SELECT unit,session,runtime,path,offset,custom_seen FROM title_backfill WHERE pending=1 AND next_at<=?1 ORDER BY next_at,unit,session LIMIT 1", [storage::db(now)?], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,storage::unsigned(row,4)?,row.get(5)?))).optional()?;
    let Some((unit, session, runtime, path, offset, custom_seen)) = row else {
        return Ok(None);
    };
    let Some(mut scan) = scan(&runtime, &session, &path, offset, custom_seen) else {
        db.execute(
            "UPDATE title_backfill SET next_at=?3 WHERE unit=?1 AND session=?2",
            params![unit, session, storage::db(now.saturating_add(3600))?],
        )?;
        return Ok(None);
    };
    if let Some(adapter) = crate::runtimes::ReadAdapter::retained(&runtime) {
        let env: Option<String> = db
            .query_row(
                "SELECT env FROM retained_sessions WHERE unit=?1 AND session=?2 LIMIT 1",
                params![unit, session],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(env) = env.and_then(|env| serde_json::from_str(&env).ok())
            && let Some(title) = adapter.retained_title(&env, &session)
        {
            scan.native = Some(candidate(&title));
        }
    }
    db.execute("UPDATE title_backfill SET offset=?3,pending=?4,next_at=?5,custom_seen=?6 WHERE unit=?1 AND session=?2", params![unit,session,storage::db(scan.offset)?,!scan.done,storage::db(now.saturating_add(5))?,scan.custom_seen])?;
    let key = format!("session:{session}");
    let local = scan
        .text
        .as_deref()
        .map(phrase)
        .filter(|text| text != "New conversation");
    if local.is_none() && scan.native.is_none() {
        return Ok(None);
    }
    db.execute(
        "INSERT OR IGNORE INTO conversation_titles(unit,key,attempts) VALUES(?1,?2,2)",
        params![unit, key],
    )?;
    let mut changed = false;
    if let Some(local) = local {
        changed |= db.execute("UPDATE conversation_titles SET local=?3 WHERE unit=?1 AND key=?2 AND (local IS NULL OR local='New conversation')", params![unit,key,local])? > 0;
    }
    if let Some(native) = scan.native {
        changed |= db.execute("UPDATE conversation_titles SET runtime=?3 WHERE unit=?1 AND key=?2 AND runtime IS NOT ?3", params![unit,key,native])? > 0;
    }
    Ok(changed.then_some(unit))
}

struct Scan {
    text: Option<String>,
    native: Option<Option<String>>,
    offset: u64,
    done: bool,
    custom_seen: bool,
}

fn scan(runtime: &str, session: &str, path: &str, offset: u64, custom_seen: bool) -> Option<Scan> {
    let adapter = crate::runtimes::ReadAdapter::retained(runtime)?;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let offset = if offset > meta.len() { 0 } else { offset };
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut reader = BufReader::new(file.take(64 * 1024));
    let mut parser = adapter.index_parser(session, Vec::new());
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(10);
    let mut result = Scan {
        text: None,
        native: None,
        offset,
        done: false,
        custom_seen: offset != 0 && custom_seen,
    };
    for _ in 0..256 {
        if std::time::Instant::now() >= deadline {
            break;
        }
        let mut line = String::new();
        let bytes = reader.read_line(&mut line).ok()?;
        if bytes == 0 {
            result.done = result.offset >= meta.len();
            break;
        }
        if !line.ends_with('\n') && result.offset + (bytes as u64) < meta.len() {
            break;
        }
        let value: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(_) => {
                result.offset += bytes as u64;
                continue;
            }
        };
        if result.offset == 0 && !adapter.retained_header(&value, session) {
            return None;
        }
        if adapter.retained_record(&value, session) {
            if let Some(title) = adapter.record_title(&value, &mut result.custom_seen) {
                result.native = Some(title);
            }
            let (events, _) = parser.feed(&value, result.offset);
            if result.text.is_none() {
                result.text = events
                    .into_iter()
                    .find(|event| event.kind == "user" && phrase(&event.text) != "New conversation")
                    .map(|event| event.text);
            }
        }
        result.offset += bytes as u64;
    }
    if result.offset == offset && !result.done {
        return None;
    }
    Some(result)
}
