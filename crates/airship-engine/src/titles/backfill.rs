use super::*;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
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
    let mut statement = db.prepare(
        "SELECT unit,session,runtime,path,offset,custom_seen,skipping FROM title_backfill
         WHERE pending=1 AND next_at<=?1 ORDER BY next_at,unit,session LIMIT 1",
    )?;
    let mut rows = statement.query([storage::db(now)?])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let unit: String = row.get(0)?;
    let session: String = row.get(1)?;
    let runtime: String = row.get(2)?;
    let offset = storage::unsigned(row, 4)?;
    let scan = scan(
        &runtime,
        &session,
        &row.get::<_, String>(3)?,
        offset,
        row.get(5)?,
        offset != 0 && row.get(6)?,
    );
    drop(rows);
    let mut scan = match scan {
        Ok(Some(scan)) => scan,
        Ok(None) => {
            db.execute(
                "UPDATE title_backfill SET pending=0 WHERE unit=?1 AND session=?2",
                params![unit, session],
            )?;
            return Ok(None);
        }
        Err(_) => {
            db.execute(
                "UPDATE title_backfill SET next_at=?3 WHERE unit=?1 AND session=?2",
                params![unit, session, storage::db(now.saturating_add(3600))?],
            )?;
            return Ok(None);
        }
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
    db.execute("UPDATE title_backfill SET offset=?3,pending=?4,next_at=?5,custom_seen=?6,skipping=?7 WHERE unit=?1 AND session=?2", params![unit,session,storage::db(scan.offset)?,!scan.done,storage::db(now.saturating_add(5))?,scan.custom_seen,scan.skipping])?;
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
    skipping: bool,
}

fn scan(
    runtime: &str,
    session: &str,
    path: &str,
    offset: u64,
    custom_seen: bool,
    skipping: bool,
) -> io::Result<Option<Scan>> {
    let Some(adapter) = crate::runtimes::ReadAdapter::retained(runtime) else {
        return Ok(None);
    };
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            if std::fs::symlink_metadata(path).is_ok_and(|meta| !meta.is_file()) {
                return Ok(None);
            }
            return Err(error);
        }
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Ok(None);
    }

    file.seek(SeekFrom::Start(offset))?;
    let mut reader = BufReader::new(file.take(64 * 1024));
    let mut parser = adapter.index_parser(session, Vec::new());
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(10);
    let mut result = Scan {
        text: None,
        native: None,
        offset,
        done: false,
        custom_seen,
        skipping,
    };
    let mut line = Vec::new();
    for _ in 0..256 {
        if result.offset >= meta.len()
            || (result.offset > offset && std::time::Instant::now() >= deadline)
        {
            break;
        }
        line.clear();
        let bytes = reader.read_until(b'\n', &mut line)? as u64;
        if bytes == 0 {
            break;
        }
        let terminated = line.ends_with(b"\n");
        if result.skipping {
            result.offset += bytes;
            result.skipping = !terminated;
            continue;
        }
        if !terminated && result.offset + bytes < meta.len() {
            if result.offset == 0 {
                return Ok(None);
            }
            if result.offset == offset {
                result.offset += bytes;
                result.skipping = true;
            }
            break;
        }
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            if result.offset == 0 {
                return Ok(None);
            }
            result.offset += bytes;
            continue;
        };
        if result.offset == 0 && !adapter.retained_header(&value, session) {
            return Ok(None);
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
        result.offset += bytes;
    }
    result.done = result.offset >= meta.len() || result.offset == offset;
    Ok(Some(result))
}
