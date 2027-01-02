use super::{Search, Transcript, index};
use crate::{
    operations::{hash, random_hex},
    paths::Paths,
    storage::{Error, Result, db, optional_unsigned, unsigned},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

fn invalid() -> Error {
    Error::DeliveryCode("invalid_value")
}

struct Deadline {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Deadline {
    fn start(connection: &Connection) -> Result<Self> {
        let handle = connection.get_interrupt_handle();
        let (stop, receiver) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("session-query-deadline".into())
            .spawn(move || {
                if matches!(
                    receiver.recv_timeout(Duration::from_secs(2)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    handle.interrupt();
                }
            })?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}
impl Drop for Deadline {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
fn timed<T>(connection: &Connection, action: impl FnOnce() -> Result<T>) -> Result<T> {
    let deadline = Deadline::start(connection)?;
    let started = Instant::now();
    let result = action();
    drop(deadline);
    if started.elapsed() >= Duration::from_secs(2) {
        Err(Error::DeliveryCode("timeout"))
    } else {
        result
    }
}

fn cursor(index: &Connection, root: &str, boundary: Option<&Value>, now: u64) -> Result<String> {
    let token = random_hex(24)?;
    index.execute(
        "INSERT INTO cursors VALUES(?1,?2,?3,?4)",
        params![
            token,
            root,
            boundary.map(serde_json::to_string).transpose()?,
            db(now)?
        ],
    )?;
    Ok(token)
}

type Saved = (String, Option<u64>, String, String, u64, Option<String>);
fn saved(index: &Connection, token: &str, scope: &str) -> Result<Saved> {
    index.query_row("SELECT s.id,s.version,s.refs,s.warnings,s.prepared,c.boundary FROM cursors c JOIN snapshots s ON s.id=c.root WHERE c.id=?1 AND s.scope=?2", params![token,scope], |row| Ok((row.get(0)?,optional_unsigned(row,1)?,row.get(2)?,row.get(3)?,unsigned(row,4)?,row.get(5)?))).optional()?.ok_or_else(invalid)
}

pub(super) fn run(
    connection: &Connection,
    paths: &Paths,
    request: Search,
    now: u64,
) -> Result<Value> {
    if request.query.trim().is_empty()
        || request.query.chars().count() > 256
        || !(1..=100).contains(&request.limit)
    {
        return Err(invalid());
    }
    let scope =
        hash(serde_json::to_vec(&json!([request.host, request.unit, request.query]))?.as_slice());
    let mut index = index::open(paths, now)?;
    index::synchronize_retention(&index, connection)?;
    let token = if request.before.is_empty() {
        let references = index::references(connection, &request.unit)?;
        if !request.unit.is_empty() && references.is_empty() {
            let known: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 OR name=?1) OR EXISTS(SELECT 1 FROM unit_history WHERE name=?1)",[&request.unit],|row|row.get(0))?;
            if !known {
                return Err(Error::DeliveryCode("unit_not_found"));
            }
        }
        let root = random_hex(24)?;
        index.execute(
            "INSERT INTO snapshots VALUES(?1,?2,NULL,?3,'[]',0,?4)",
            params![root, scope, serde_json::to_string(&references)?, db(now)?],
        )?;
        cursor(&index, &root, None, now)?
    } else {
        request.before.clone()
    };
    let (root, mut snapshot, references, warnings, prepared, boundary) =
        saved(&index, &token, &scope)?;
    let references: Vec<index::Reference> = serde_json::from_str(&references)?;
    let title_hits = super::title_search::hits(&references, &request);
    let prepared = usize::try_from(prepared).map_err(|_| invalid())?;
    if prepared > references.len() {
        return Err(invalid());
    }
    let mut warnings: Vec<Value> = serde_json::from_str(&warnings)?;
    index::owners(&index, &references)?;
    if snapshot.is_none() {
        index::forget_changed(&mut warnings);
        let deadline = Instant::now() + Duration::from_secs(2);
        let prepared = index::prepare(
            connection,
            &mut index,
            &references,
            &mut warnings,
            deadline,
            prepared,
        )?;
        let complete = prepared == references.len()
            && index::ingest(connection, &mut index, &references, &mut warnings, deadline)?;
        if complete {
            snapshot = Some(
                index.query_row("SELECT version FROM index_meta", [], |row| unsigned(row, 0))?,
            );
        }
        index.execute(
            "UPDATE snapshots SET version=?1,warnings=?2,prepared=?3 WHERE id=?4",
            params![
                snapshot.map(db).transpose()?,
                serde_json::to_string(&warnings)?,
                i64::try_from(prepared).map_err(|_| invalid())?,
                root
            ],
        )?;
        if !complete {
            return Ok(
                json!({"results":title_hits.iter().take(request.limit).collect::<Vec<_>>(),"complete":false,"before":token,"cursor":token,"warnings":warnings}),
            );
        }
    }
    let snapshot = snapshot.ok_or_else(invalid)?;
    let boundary: Option<Value> = boundary
        .map(|value| serde_json::from_str(&value))
        .transpose()?;
    let folded = super::fold::fold(&request.query);
    let (results, next) = timed(&index, || {
        let mut statement = index.prepare("SELECT ts,name,runtime,session,id,text FROM (SELECT v.ts,o.name,o.runtime,o.session,v.id,v.text FROM versions v JOIN owners o ON o.source=v.source WHERE v.born<=?1 AND (v.dead IS NULL OR v.dead>?1) AND instr(v.folded,?2)>0 UNION ALL SELECT 0,json_extract(value,'$.unit'),json_extract(value,'$.runtime'),json_extract(value,'$.session_id'),'',json_extract(value,'$.snippet') FROM json_each(?8)) WHERE (?3 IS NULL OR (ts,name,session,id)<(?3,?4,?5,?6)) ORDER BY ts DESC,name DESC,session DESC,id DESC LIMIT ?7")?;
        let mut rows = statement.query(params![
            db(snapshot)?,
            folded,
            boundary.as_ref().and_then(|b| b[0].as_f64()),
            boundary.as_ref().and_then(|b| b[1].as_str()),
            boundary.as_ref().and_then(|b| b[2].as_str()),
            boundary.as_ref().and_then(|b| b[3].as_str()),
            i64::try_from(request.limit + 1).map_err(|_| invalid())?,
            serde_json::to_string(&title_hits)?
        ])?;
        let mut results = Vec::new();
        let mut last = None;
        let mut more = false;
        while let Some(row) = rows.next()? {
            if results.len() == request.limit {
                more = true;
                break;
            }
            let text: String = row.get(5)?;
            let (snippet, ranges) = snippet(&text, &folded);
            let ts: f64 = row.get(0)?;
            let name: String = row.get(1)?;
            let session: String = row.get(3)?;
            let event: String = row.get(4)?;
            last = Some(json!([ts, name, session, event]));
            let title = references
                .iter()
                .find(|reference| reference.name == name && reference.session == session)
                .map(|reference| &reference.title)
                .unwrap_or(&Value::Null);
            results.push(json!({"title":title["title"],"title_source":title["title_source"],"host":request.host,"unit":name,"runtime":row.get::<_,String>(2)?,"session_id":session,"event_id":event,"ts":if event.is_empty() {None} else {Some(ts)},"snippet":snippet,"ranges":ranges}));
        }
        Ok((results, more.then_some(last).flatten()))
    })?;
    let before = next
        .as_ref()
        .map(|boundary| cursor(&index, &root, Some(boundary), now))
        .transpose()?;
    Ok(
        json!({"results":results,"complete":true,"before":before,"cursor":token,"warnings":warnings}),
    )
}

fn mapped(chars: &[char]) -> (String, Vec<usize>) {
    let mut folded = String::new();
    let mut map = Vec::new();
    for (index, ch) in chars.iter().enumerate() {
        let value = super::fold::scalar(*ch);
        map.extend(std::iter::repeat_n(index, value.len()));
        folded.push_str(&value);
    }
    (folded, map)
}
fn snippet(text: &str, query: &str) -> (String, Vec<[usize; 2]>) {
    if text.is_ascii() {
        let folded = text.to_ascii_lowercase();
        if let Some(hit) = folded.find(query) {
            let start = hit.saturating_sub(80);
            let end = (start + 336).min(text.len());
            let ranges = folded[start..end]
                .match_indices(query)
                .take(32)
                .map(|(offset, value)| [offset, offset + value.len()])
                .collect();
            return (text[start..end].to_owned(), ranges);
        }
        return (text.chars().take(336).collect(), Vec::new());
    }
    let mut input = text.chars();
    let mut chunk: Vec<char> = Vec::new();
    loop {
        chunk.extend(input.by_ref().take(2048));
        let (folded, map) = mapped(&chunk);
        if let Some(hit) = folded.find(query) {
            let start = map[hit].saturating_sub(80);
            let end = (start + 336).min(chunk.len());
            let chars = &chunk[start..end];
            let (folded, map) = mapped(chars);
            let mut ranges = Vec::new();
            let mut offset = 0;
            while ranges.len() < 32 {
                let Some(hit) = folded[offset..].find(query).map(|hit| hit + offset) else {
                    break;
                };
                let range = [map[hit], map[hit + query.len() - 1] + 1];
                if ranges.last() != Some(&range) {
                    ranges.push(range);
                }
                offset = hit + query.len();
            }
            return (chars.iter().collect(), ranges);
        }
        if chunk.len() < 2048 {
            break;
        }
        let keep = chunk.len().saturating_sub(336);
        chunk.drain(..keep);
        let next = input.next();
        if let Some(next) = next {
            chunk.push(next);
        } else {
            break;
        }
    }
    (text.chars().take(336).collect(), Vec::new())
}

pub(super) fn passes(
    deadline: Instant,
    mut pass: impl FnMut(&mut Vec<Value>) -> Result<bool>,
) -> Result<Vec<Value>> {
    loop {
        let mut warnings = Vec::new();
        if pass(&mut warnings)? {
            return Ok(warnings);
        }
        if Instant::now() >= deadline {
            return Err(Error::DeliveryCode("timeout"));
        }
    }
}

pub(super) fn transcript(
    connection: &Connection,
    paths: &Paths,
    request: Transcript,
    now: u64,
) -> Result<Value> {
    if request.session.is_empty() || request.tail == 0 || request.tail > i64::MAX as usize {
        return Err(invalid());
    }
    if !request.around.is_empty() && (!request.full.is_empty() || !request.before.is_empty())
        || !request.full.is_empty() && !request.before.is_empty()
    {
        return Err(Error::DeliveryCode("bad_args"));
    }
    let scope = hash(
        serde_json::to_vec(&json!([
            "transcript",
            request.host,
            request.unit,
            request.session
        ]))?
        .as_slice(),
    );
    let mut index = index::open(paths, now)?;
    index::synchronize_retention(&index, connection)?;
    let token = if request.before.is_empty() {
        let references = if request.unit.is_empty() {
            index::selected(connection, "session=?1", [&request.session])?
        } else {
            index::selected(
                connection,
                "rowid IN (SELECT rowid FROM retained_sessions WHERE name=?1 AND session=?2
                    UNION ALL SELECT rowid FROM retained_sessions WHERE unit=?1 AND session=?2)",
                [&request.unit, &request.session],
            )?
        };
        if references.is_empty()
            || references
                .iter()
                .any(|reference| reference.key() != references[0].key())
        {
            return Err(invalid());
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        let warnings = passes(deadline, |warnings| {
            Ok(
                index::prepare(connection, &mut index, &references, warnings, deadline, 0)?
                    == references.len()
                    && index::ingest(connection, &mut index, &references, warnings, deadline)?,
            )
        })?;
        let root = random_hex(24)?;
        let version =
            index.query_row("SELECT version FROM index_meta", [], |row| unsigned(row, 0))?;
        index.execute(
            "INSERT INTO snapshots VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                root,
                scope,
                db(version)?,
                serde_json::to_string(&references)?,
                serde_json::to_string(&warnings)?,
                i64::try_from(references.len()).map_err(|_| invalid())?,
                db(now)?
            ],
        )?;
        cursor(&index, &root, None, now)?
    } else {
        request.before.clone()
    };
    let (root, version, references, warnings, _, boundary) = saved(&index, &token, &scope)?;
    let version = version.ok_or_else(invalid)?;
    let references: Vec<index::Reference> = serde_json::from_str(&references)?;
    let reference = references.first().ok_or_else(invalid)?;
    let key = reference.key();
    let before: Option<u64> = boundary
        .map(|value| serde_json::from_str::<u64>(&value))
        .transpose()?;
    let warnings: Vec<Value> = serde_json::from_str(&warnings)?;
    let (events, oldest, more) = timed(&index, || {
        let selected = if request.full.is_empty() {
            &request.around
        } else {
            &request.full
        };
        let selected: Option<u64> = if selected.is_empty() {
            None
        } else {
            Some(index.query_row("SELECT position FROM versions WHERE source=?1 AND id=?2 AND born<=?3 AND (dead IS NULL OR dead>?3)",params![key,selected,db(version)?],|row|unsigned(row,0)).optional()?.ok_or_else(invalid)?)
        };
        let count = if !request.full.is_empty() {
            1
        } else if !request.around.is_empty() {
            request.tail.min(100) + 1
        } else {
            request.tail
        };
        let end = if request.around.is_empty() {
            selected
        } else {
            let mut context = index.prepare("SELECT position FROM versions WHERE source=?1 AND born<=?2 AND (dead IS NULL OR dead>?2) AND position>=?3 ORDER BY position LIMIT ?4")?;
            let positions = context
                .query_map(
                    params![
                        key,
                        db(version)?,
                        selected.map(db).transpose()?,
                        i64::try_from(count / 2 + 1).map_err(|_| invalid())?
                    ],
                    |row| unsigned(row, 0),
                )?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            positions.last().copied()
        };
        let mut events = Vec::new();
        let mut bytes = 0;
        let mut statement = index.prepare("SELECT position,payload FROM versions WHERE source=?1 AND born<=?2 AND (dead IS NULL OR dead>?2) AND (?3 IS NULL OR position<?3) AND (?4 IS NULL OR position<=?4) ORDER BY position DESC LIMIT ?5")?;
        let mut rows = statement.query(params![
            key,
            db(version)?,
            before.map(db).transpose()?,
            end.map(db).transpose()?,
            i64::try_from(count).map_err(|_| invalid())?
        ])?;
        let mut oldest = None;
        while let Some(row) = rows.next()? {
            let position = unsigned(row, 0)?;
            let payload: String = row.get(1)?;
            let mut event: Value = serde_json::from_str(&payload)?;
            crate::delivery::transcript::bound(&mut event, !request.full.is_empty());
            bytes += serde_json::to_vec(&event)?.len();
            if bytes > 850 * 1024 {
                return Err(Error::DeliveryCode("content_too_large"));
            }
            oldest = Some(position);
            events.push(event);
        }
        events.reverse();
        let more = oldest.map(|position|index.query_row("SELECT EXISTS(SELECT 1 FROM versions WHERE source=?1 AND born<=?2 AND (dead IS NULL OR dead>?2) AND position<?3)",params![key,db(version)?,db(position)?],|row|row.get::<_,bool>(0))).transpose()?.unwrap_or(false);
        Ok((events, oldest, more))
    })?;
    let before = if more {
        oldest
            .map(|position| cursor(&index, &root, Some(&json!(position)), now))
            .transpose()?
    } else {
        None
    };
    Ok(
        json!({"unit":reference.name,"host":request.host,"runtime":reference.runtime,"session_id":request.session,"events":events,"before":before,"cursor":token,"warnings":warnings}),
    )
}
