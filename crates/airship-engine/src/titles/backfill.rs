use super::*;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::OpenOptionsExt;

pub(super) fn run(db: &Connection) -> Result<Option<String>> {
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='retained_sessions')", [], |row| row.get(0))?;
    if !exists || mode(db)? == "off" {
        return Ok(None);
    }
    let row: Option<(String,String,String,Option<String>)> = db.query_row("SELECT h.unit_id,h.session_id,h.runtime,r.path FROM unit_history h LEFT JOIN retained_sessions r ON r.unit=h.unit_id AND r.session=h.session_id WHERE h.session_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM conversation_titles t WHERE t.unit=h.unit_id AND t.key='session:'||h.session_id AND t.local IS NOT NULL) ORDER BY h.closed DESC LIMIT 1", [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?;
    let Some((unit, session, runtime, path)) = row else {
        return Ok(None);
    };
    let text = path.and_then(|path| seed(&runtime, &session, &path));
    let key = format!("session:{session}");
    db.execute("INSERT INTO conversation_titles(unit,key,local,attempts) VALUES(?1,?2,?3,2) ON CONFLICT(unit,key) DO UPDATE SET local=coalesce(local,excluded.local)", params![unit,key,phrase(text.as_deref().unwrap_or_default())])?;
    Ok(Some(unit))
}

fn seed(runtime: &str, session: &str, path: &str) -> Option<String> {
    let adapter = crate::runtimes::ReadAdapter::retained(runtime)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut parser = adapter.index_parser(session, Vec::new());
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(10);
    let mut offset = 0;
    for line in BufReader::new(file.take(64 * 1024)).lines().take(256) {
        if std::time::Instant::now() >= deadline {
            break;
        }
        let line = line.ok()?;
        let value: Value = serde_json::from_str(&line).ok()?;
        if offset == 0 && !adapter.retained_header(&value, session) {
            return None;
        }
        if adapter.retained_record(&value, session) {
            let (events, _) = parser.feed(&value, offset);
            if let Some(event) = events.into_iter().find(|event| event.kind == "user") {
                return Some(event.text);
            }
        }
        offset += line.len() as u64 + 1;
    }
    None
}
