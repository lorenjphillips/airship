use crate::{
    delivery::transcript::cursor::{extend, fingerprint, unchanged},
    operations::{hash, random_hex},
    paths::Paths,
    runtimes::{ReadAdapter, TranscriptEvent},
    storage::{self, Error, Result, db, unsigned},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    time::{Duration, Instant},
};

pub(super) const LIMIT: usize = 8 * 1024 * 1024;
const RECORD: usize = 4 * 1024 * 1024;
const CHANGED: &str = "transcript_changed_retry";

#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub(super) struct Reference {
    #[serde(default)]
    pub title: Value,
    pub unit: String,
    pub name: String,
    pub runtime: String,
    pub session: String,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub path: Option<String>,
}
impl Reference {
    pub fn key(&self) -> String {
        hash(format!("{}\0{}", self.runtime, self.session).as_bytes())
    }
}

pub(super) fn references(connection: &Connection, unit: &str) -> Result<Vec<Reference>> {
    let mut statement = connection.prepare("SELECT DISTINCT unit,name,runtime,session,cwd,env,path FROM retained_sessions WHERE (?1='' OR name=?1 OR unit=?1) ORDER BY runtime,session,observed DESC LIMIT 10001")?;
    let mut result = Vec::new();
    let mut bytes = 0;
    let mut rows = statement.query([unit])?;
    while let Some(row) = rows.next()? {
        if result.len() >= 10_000 {
            return Err(Error::StoreBusy);
        }
        let env: String = row.get(5)?;
        let reference = Reference {
            title: crate::titles::read(
                connection,
                &row.get::<_, String>(0)?,
                &format!("session:{}", row.get::<_, String>(3)?),
            )?,
            unit: row.get(0)?,
            name: row.get(1)?,
            runtime: row.get(2)?,
            session: row.get(3)?,
            cwd: row.get(4)?,
            env: serde_json::from_str(&env)?,
            path: row.get(6)?,
        };
        bytes +=
            env.len() + reference.path.as_ref().map_or(0, String::len) + reference.cwd.len() + 1024;
        if bytes > 16 * 1024 * 1024 {
            return Err(Error::StoreBusy);
        }
        result.push(reference);
    }
    Ok(result)
}

pub(super) fn open(paths: &Paths, now: u64) -> Result<Connection> {
    paths.validate()?;
    let path = paths.session_index();
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != std::fs::metadata(paths.home())?.uid()
        || metadata.mode() & 0o077 != 0
    {
        return Err(Error::InvalidRequest("session_index"));
    }
    let connection = Connection::open(&path)?;
    let after = std::fs::symlink_metadata(&path)?;
    if after.dev() != metadata.dev() || after.ino() != metadata.ino() {
        return Err(Error::RevisionChanged);
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    connection.busy_timeout(Duration::from_millis(250))?;
    connection.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;
CREATE TABLE IF NOT EXISTS index_meta(singleton INTEGER PRIMARY KEY,generation TEXT NOT NULL,version INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS sources(id TEXT PRIMARY KEY,path TEXT NOT NULL,stamp TEXT NOT NULL,offset INTEGER NOT NULL,target INTEGER NOT NULL,complete INTEGER NOT NULL,warning TEXT);
DROP TABLE IF EXISTS message_checkpoints;
CREATE TABLE IF NOT EXISTS checkpoints(source TEXT PRIMARY KEY REFERENCES sources(id) ON DELETE CASCADE,segments TEXT NOT NULL,messages TEXT);
CREATE TABLE IF NOT EXISTS versions(source TEXT NOT NULL,id TEXT NOT NULL,born INTEGER NOT NULL,dead INTEGER,position INTEGER NOT NULL,ts REAL NOT NULL,byte_offset INTEGER NOT NULL,payload TEXT NOT NULL,text TEXT NOT NULL,folded TEXT NOT NULL,PRIMARY KEY(source,id,born));
CREATE INDEX IF NOT EXISTS version_order ON versions(ts DESC,source,id);
CREATE INDEX IF NOT EXISTS version_source ON versions(source,dead,position);
DROP TABLE IF EXISTS token_totals;
CREATE TABLE IF NOT EXISTS usage_totals(source TEXT NOT NULL,id TEXT NOT NULL,tokens INTEGER NOT NULL,observed REAL,input INTEGER,cache_write INTEGER,cache_write_5m INTEGER,cache_write_1h INTEGER,cache_read INTEGER,output INTEGER,reasoning INTEGER,requests INTEGER,cold_requests INTEGER,PRIMARY KEY(source,id));
CREATE TABLE IF NOT EXISTS snapshots(id TEXT PRIMARY KEY,scope TEXT NOT NULL,version INTEGER,refs TEXT NOT NULL,warnings TEXT NOT NULL,prepared INTEGER NOT NULL,created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS cursors(id TEXT PRIMARY KEY,root TEXT NOT NULL,boundary TEXT,created INTEGER NOT NULL);
CREATE TEMP TABLE owners(source TEXT NOT NULL,unit TEXT NOT NULL,name TEXT NOT NULL,runtime TEXT NOT NULL,session TEXT NOT NULL,PRIMARY KEY(source,name));")?;
    connection.execute(
        "INSERT OR IGNORE INTO index_meta VALUES(1,?1,0)",
        [random_hex(16)?],
    )?;
    connection.execute(
        "DELETE FROM snapshots WHERE created<?1",
        [db(now.saturating_sub(900))?],
    )?;
    connection.execute("DELETE FROM snapshots WHERE id IN (SELECT id FROM snapshots ORDER BY created DESC,id DESC LIMIT -1 OFFSET 32)", [])?;
    connection.execute(
        "DELETE FROM cursors WHERE root NOT IN (SELECT id FROM snapshots)",
        [],
    )?;
    connection.execute("DELETE FROM cursors WHERE id IN (SELECT id FROM cursors ORDER BY created DESC,id DESC LIMIT -1 OFFSET 128)", [])?;
    let floor: Option<u64> =
        connection.query_row("SELECT min(version) FROM snapshots", [], |row| {
            storage::optional_unsigned(row, 0)
        })?;
    connection.execute("DELETE FROM versions WHERE rowid IN (SELECT rowid FROM versions WHERE dead IS NOT NULL AND dead<=?1 LIMIT 1000)", [db(floor.unwrap_or(i64::MAX as u64))?])?;
    Ok(connection)
}

pub(super) fn owners(index: &Connection, references: &[Reference]) -> Result<()> {
    for reference in references {
        index.execute(
            "INSERT OR REPLACE INTO owners VALUES(?1,?2,?3,?4,?5)",
            params![
                reference.key(),
                reference.unit,
                reference.name,
                reference.runtime,
                reference.session
            ],
        )?;
    }
    Ok(())
}

fn version(index: &Connection) -> Result<u64> {
    index.execute(
        "UPDATE index_meta SET version=version+1 WHERE singleton=1",
        [],
    )?;
    Ok(index.query_row("SELECT version FROM index_meta", [], |row| unsigned(row, 0))?)
}

pub(super) fn warn(warnings: &mut Vec<Value>, runtime: &str, session: &str, reason: &str) {
    if warnings.len() < 20 {
        warnings.push(json!(format!("{runtime}/{session}: {reason}")));
    }
}
pub(super) fn forget_changed(warnings: &mut Vec<Value>) {
    warnings.retain(|warning| {
        !warning
            .as_str()
            .and_then(|text| text.strip_suffix(CHANGED))
            .is_some_and(|text| text.ends_with(": "))
    });
}
fn stamp(
    authority: &Connection,
    reference: &Reference,
    adapter: ReadAdapter,
    metadata: &std::fs::Metadata,
) -> Result<String> {
    let mut identity = format!(
        "{}{}:{}:",
        adapter.transcript_revision(),
        metadata.dev(),
        metadata.ino()
    );
    if !adapter.transcript_revision().is_empty()
        && authority.table_exists(None, "delivery_native_receipts")?
    {
        let mut statement = authority.prepare_cached(
            "SELECT owner.unit,(SELECT max(r.rowid) FROM delivery_native_receipts r
                                WHERE r.unit=owner.unit AND r.session=?1)
             FROM (SELECT DISTINCT unit FROM retained_sessions WHERE runtime=?2 AND session=?1) owner
             ORDER BY owner.unit")?;
        let mut rows = statement.query(params![reference.session, reference.runtime])?;
        let mut revisions = String::new();
        while let Some(row) = rows.next()? {
            if let Some(revision) = row.get::<_, Option<i64>>(1)? {
                revisions.push_str(&format!("{}:{revision};", row.get::<_, String>(0)?));
            }
        }
        identity.push_str(&hash(revisions.as_bytes()));
    }
    Ok(format!(
        "{identity}#{}:{}:{}:{}:{}",
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec()
    ))
}

fn identity(signature: &str) -> (&str, Option<&str>) {
    let (stamp, attempt) = match signature.split_once('|') {
        Some((stamp, attempt)) => (stamp, Some(attempt)),
        None => (signature, None),
    };
    (
        stamp
            .split_once('#')
            .map_or(stamp, |(identity, _)| identity),
        attempt,
    )
}

type Segments = Vec<(u64, String)>;

fn checkpoint(index: &Connection, key: &str) -> Result<(Segments, Option<String>)> {
    let saved: Option<(String, Option<String>)> = index
        .query_row(
            "SELECT segments,messages FROM checkpoints WHERE source=?1",
            [key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(match saved {
        Some((segments, messages)) => (serde_json::from_str(&segments)?, messages),
        None => (Vec::new(), None),
    })
}

fn intact(file: &File, segments: &Segments) -> Result<bool> {
    let mut start = 0;
    for (end, digest) in segments {
        if !unchanged(file, start, *end, digest)? {
            return Ok(false);
        }
        start = *end;
    }
    Ok(true)
}

fn verified(index: &Connection, key: &str, path: &str, offset: u64) -> Result<bool> {
    let (segments, _) = checkpoint(index, key)?;
    if segments.last().is_none_or(|(end, _)| *end != offset) {
        return Ok(false);
    }
    File::open(path).map_or(Ok(false), |file| intact(&file, &segments))
}

fn restart(
    index: &mut Connection,
    key: &str,
    path: &str,
    signature: &str,
    target: u64,
) -> Result<()> {
    let transaction = index.transaction()?;
    let epoch = version(&transaction)?;
    transaction.execute(
        "UPDATE versions SET dead=?1 WHERE source=?2 AND dead IS NULL",
        params![db(epoch)?, key],
    )?;
    transaction.execute("DELETE FROM usage_totals WHERE source=?1", [key])?;
    transaction.execute("DELETE FROM checkpoints WHERE source=?1", [key])?;
    transaction.execute("INSERT INTO sources VALUES(?1,?2,?3,0,?4,0,NULL) ON CONFLICT(id) DO UPDATE SET path=excluded.path,stamp=excluded.stamp,offset=0,target=excluded.target,complete=0,warning=NULL",params![key,path,signature,db(target)?])?;
    transaction.commit()?;
    Ok(())
}

fn receipt_revisions(authority: &Connection) -> Result<BTreeMap<String, String>> {
    let mut revisions = BTreeMap::new();
    if has_receipts(authority)? {
        let mut statement = authority.prepare(
            "SELECT session,attempt FROM delivery_receipts ORDER BY rowid DESC LIMIT 200",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            revisions.entry(row.get(0)?).or_insert(row.get(1)?);
        }
    }
    Ok(revisions)
}

pub(super) fn prepare(
    authority: &Connection,
    index: &mut Connection,
    references: &[Reference],
    warnings: &mut Vec<Value>,
    deadline: Instant,
    start: usize,
) -> Result<usize> {
    let mut seen: BTreeSet<_> = references[..start].iter().map(Reference::key).collect();
    let revisions = receipt_revisions(authority)?;
    let mut prepared = start;
    for reference in &references[start..] {
        if !seen.insert(reference.key()) {
            prepared += 1;
            continue;
        }
        if Instant::now() >= deadline {
            return Ok(prepared);
        }
        prepared += 1;
        let Some(adapter) = ReadAdapter::retained(&reference.runtime) else {
            warn(
                warnings,
                &reference.runtime,
                &reference.session,
                "runtime_unsupported",
            );
            continue;
        };
        let path = adapter.retained_path(
            &reference.env,
            Path::new(&reference.cwd),
            &reference.session,
            reference.path.as_deref().map(Path::new),
        );
        let Some(path) = path else {
            invalidate(index, &reference.key())?;
            warn(
                warnings,
                &reference.runtime,
                &reference.session,
                "transcript_missing_or_undiscovered",
            );
            continue;
        };
        if path.extension().is_some_and(|ext| ext == "zst") {
            invalidate(index, &reference.key())?;
            warn(
                warnings,
                &reference.runtime,
                &reference.session,
                "compressed_transcript",
            );
            continue;
        }
        let Ok(metadata) = std::fs::metadata(&path) else {
            warn(
                warnings,
                &reference.runtime,
                &reference.session,
                "transcript_missing",
            );
            continue;
        };
        if !metadata.is_file() {
            warn(
                warnings,
                &reference.runtime,
                &reference.session,
                "transcript_not_regular",
            );
            continue;
        }
        let mut signature = stamp(authority, reference, adapter, &metadata)?;
        if let Some(attempt) = revisions.get(&reference.session) {
            signature.push('|');
            signature.push_str(attempt);
        }
        let key = reference.key();
        let previous: Option<(String, String, u64, bool)> = index
            .query_row(
                "SELECT path,stamp,offset,complete FROM sources WHERE id=?1",
                [&key],
                |row| Ok((row.get(0)?, row.get(1)?, unsigned(row, 2)?, row.get(3)?)),
            )
            .optional()?;
        let path = path.to_string_lossy();
        if let Some((old_path, old, offset, complete)) = previous
            && old_path == path
        {
            if old == signature {
                continue;
            }
            if identity(&old) == identity(&signature)
                && metadata.len() >= offset
                && (!complete || offset >= LIMIT as u64)
                && verified(index, &key, &path, offset)?
            {
                index.execute(
                    "UPDATE sources SET stamp=?1,target=?2,complete=0 WHERE id=?3",
                    params![signature, db(metadata.len())?, key],
                )?;
                continue;
            }
        }
        restart(index, &key, &path, &signature, metadata.len())?;
    }
    Ok(prepared)
}
fn invalidate(index: &Connection, key: &str) -> Result<()> {
    let epoch = version(index)?;
    index.execute(
        "UPDATE versions SET dead=?1 WHERE source=?2 AND dead IS NULL",
        params![db(epoch)?, key],
    )?;
    index.execute("DELETE FROM sources WHERE id=?1", [key])?;
    index.execute("DELETE FROM usage_totals WHERE source=?1", [key])?;
    Ok(())
}

pub(super) fn ingest(
    authority: &Connection,
    index: &mut Connection,
    references: &[Reference],
    warnings: &mut Vec<Value>,
    deadline: Instant,
) -> Result<bool> {
    let mut remaining = LIMIT;
    ingest_bounded(
        authority,
        index,
        references,
        warnings,
        deadline,
        &mut remaining,
        0,
    )
    .map(|progress| progress.complete)
}

pub(super) struct Ingestion {
    pub complete: bool,
    pub serviced: BTreeSet<String>,
}

pub(super) fn ingest_bounded(
    authority: &Connection,
    index: &mut Connection,
    references: &[Reference],
    warnings: &mut Vec<Value>,
    deadline: Instant,
    remaining: &mut usize,
    reserve: usize,
) -> Result<Ingestion> {
    let mut progress = Ingestion {
        complete: false,
        serviced: BTreeSet::new(),
    };
    let mut seen = BTreeSet::new();
    for reference in references {
        let key = reference.key();
        if !seen.insert(key.clone()) {
            continue;
        }
        let Some(adapter) = ReadAdapter::retained(&reference.runtime) else {
            continue;
        };
        let source: Option<(String, String, u64, u64, bool, Option<String>)> = index
            .query_row(
                "SELECT path,stamp,offset,target,complete,warning FROM sources WHERE id=?1",
                [&key],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        unsigned(row, 2)?,
                        unsigned(row, 3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((path, signature, mut offset, target, complete, warning)) = source else {
            continue;
        };
        if let Some(warning) = warning {
            warn(warnings, &reference.runtime, &reference.session, &warning);
        }
        if complete {
            continue;
        }
        if *remaining <= reserve
            || (!progress.serviced.is_empty() || reserve > 0) && Instant::now() >= deadline
        {
            return Ok(progress);
        }
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(_) => {
                warn(
                    warnings,
                    &reference.runtime,
                    &reference.session,
                    "transcript_missing",
                );
                continue;
            }
        };
        let metadata = file.metadata()?;
        let file_stamp = signature
            .split_once('|')
            .map_or(signature.as_str(), |(stamp, _)| stamp);
        let current = stamp(authority, reference, adapter, &metadata)?;
        if !metadata.is_file()
            || current != file_stamp
                && (identity(&current).0 != identity(file_stamp).0 || metadata.len() < target)
        {
            warn(warnings, &reference.runtime, &reference.session, CHANGED);
            prepare(
                authority,
                index,
                std::slice::from_ref(reference),
                warnings,
                deadline,
                0,
            )?;
            return Ok(progress);
        }
        let pending = {
            let mut statement = index.prepare("SELECT payload FROM versions WHERE source=?1 AND dead IS NULL AND json_extract(payload,'$.tool.status') IN ('running','interrupted') ORDER BY json_extract(payload,'$.tool.status') = 'running' DESC, position DESC LIMIT 129")?;
            let rows = statement.query_map([&key], |row| row.get::<_, String>(0))?;
            let mut pending = Vec::new();
            let mut bytes = 0;
            for row in rows {
                let row = row?;
                bytes += row.len();
                if bytes > RECORD || pending.len() >= 128 {
                    warn(
                        warnings,
                        &reference.runtime,
                        &reference.session,
                        "pending_tool_limit",
                    );
                    break;
                }
                pending.push(serde_json::from_str::<TranscriptEvent>(&row)?);
            }
            pending.reverse();
            pending
        };
        let receipts = receipts(authority, reference)?;
        let mut submitted = crate::delivery::store::SubmittedInput::retained(
            authority,
            &reference.runtime,
            &reference.session,
            crate::delivery::Source {
                path: path.clone(),
                device: metadata.dev(),
                inode: metadata.ino(),
                offset: 0,
            },
        );
        let mut parser = adapter.index_parser(&reference.session, pending);
        let (mut segments, messages) = checkpoint(index, &key)?;
        if let Some(messages) = messages {
            parser.restore_messages(&messages)?;
        }
        let mut seen = Sha256::new();
        let open = segments.len().saturating_sub(1);
        let start = open.checked_sub(1).map_or(0, |last| segments[last].0);
        if offset - start < LIMIT as u64
            && let Some((_, digest)) = segments.pop()
        {
            let same = match extend(&file, &mut seen, start, offset) {
                Ok(()) => fingerprint(seen.clone()) == digest,
                Err(Error::RevisionChanged) => false,
                Err(failure) => return Err(failure),
            };
            if !same {
                restart(index, &key, &path, &signature, target)?;
                warn(warnings, &reference.runtime, &reference.session, CHANGED);
                return Ok(progress);
            }
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut reader = BufReader::new(file.take(target.saturating_sub(offset)));
        let transaction = index.transaction()?;
        let mut line = Vec::new();
        let mut warning: Option<&str> = None;
        let mut done = false;
        let first = progress.serviced.is_empty();
        progress.serviced.insert(key.clone());
        while *remaining > reserve && (first && reserve == 0 || Instant::now() < deadline) {
            line.clear();
            let count = (&mut reader)
                .take((RECORD + 1) as u64)
                .read_until(b'\n', &mut line)?;
            if count == 0 {
                done = true;
                break;
            }
            if count > RECORD {
                warning = Some("oversized_record");
                done = true;
                break;
            }
            if reserve > 0 && count > remaining.saturating_sub(reserve) {
                break;
            }
            if line.last() != Some(&b'\n') {
                done = true;
                break;
            }
            let start = offset;
            offset += count as u64;
            seen.update(&line);
            *remaining = remaining.saturating_sub(count);
            let record: Value = match serde_json::from_slice(&line) {
                Ok(record) => record,
                Err(_) => {
                    warning = Some("malformed_record");
                    continue;
                }
            };
            if start == 0 && !adapter.retained_header(&record, &reference.session) {
                warning = Some("session_header_mismatch");
                done = true;
                break;
            }
            if !adapter.retained_record(&record, &reference.session) {
                warning = Some("session_mismatch_or_subagent");
                continue;
            }
            if let Some(tokens) = adapter.retained_tokens(&record, &reference.session) {
                super::usage::record(&transaction, &key, &tokens)?;
            }
            let (events, bounded) = parser.feed_chat(&record, start, Some(&mut submitted))?;
            if bounded {
                warning = Some("parser_context_limit");
            }
            for event in events {
                let mut event = serde_json::to_value(event)?;
                if event["kind"] == "user" && !receipts.is_empty() {
                    let source = crate::delivery::Source {
                        path: path.clone(),
                        device: metadata.dev(),
                        inode: metadata.ino(),
                        offset: start,
                    };
                    receipts
                        .iter()
                        .any(|receipt| receipt.project(&mut event, &source));
                }
                let payload = serde_json::to_string(&event)?;
                let old: Option<(String,u64)> = transaction.query_row("SELECT payload,position FROM versions WHERE source=?1 AND id=?2 AND dead IS NULL",params![key,event["id"].as_str()],|row|Ok((row.get(0)?,unsigned(row,1)?))).optional()?;
                if old.as_ref().is_some_and(|(old, _)| old == &payload) {
                    continue;
                }
                let position = if let Some((_, position)) = &old {
                    *position
                } else {
                    transaction.query_row(
                        "SELECT coalesce(max(position)+1,0) FROM versions WHERE source=?1",
                        [&key],
                        |row| unsigned(row, 0),
                    )?
                };
                let epoch = version(&transaction)?;
                transaction.execute(
                    "UPDATE versions SET dead=?1 WHERE source=?2 AND id=?3 AND dead IS NULL",
                    params![db(epoch)?, key, event["id"].as_str()],
                )?;
                let text = searchable(&event);
                let folded = super::fold::fold(&text);
                transaction.execute(
                    "INSERT INTO versions VALUES(?1,?2,?3,NULL,?4,?5,?6,?7,?8,?9)",
                    params![
                        key,
                        event["id"].as_str(),
                        db(epoch)?,
                        db(position)?,
                        event["ts"].as_f64().unwrap_or(0.0),
                        db(start)?,
                        payload,
                        text,
                        folded
                    ],
                )?;
            }
            if offset >= target {
                done = true;
                break;
            }
        }
        if segments.last().map_or(0, |(end, _)| *end) < offset {
            segments.push((offset, fingerprint(seen)));
        }
        let file = reader.get_ref().get_ref();
        if stamp(authority, reference, adapter, &file.metadata()?)? != file_stamp
            && !intact(file, &segments)?
        {
            transaction.rollback()?;
            restart(index, &key, &path, &signature, target)?;
            warn(warnings, &reference.runtime, &reference.session, CHANGED);
            return Ok(progress);
        }
        transaction.execute(
            "INSERT OR REPLACE INTO checkpoints VALUES(?1,?2,?3)",
            params![
                key,
                serde_json::to_string(&segments)?,
                parser.message_checkpoint()?
            ],
        )?;
        transaction.execute(
            "UPDATE sources SET offset=?1,complete=?2,warning=coalesce(?3,warning) WHERE id=?4",
            params![db(offset)?, done, warning, key],
        )?;
        transaction.commit()?;
        if let Some(warning) = warning {
            warn(warnings, &reference.runtime, &reference.session, warning);
        }
        if !done {
            return Ok(progress);
        }
    }
    progress.complete = true;
    Ok(progress)
}

fn searchable(event: &Value) -> String {
    let mut text = event["text"].as_str().unwrap_or_default().to_owned();
    if let Some(tool) = event.get("tool").filter(|tool| tool.is_object()) {
        for value in [
            &tool["title"],
            &tool["input"],
            &tool["result"]["text"],
            &tool["result"]["diff"],
        ] {
            if value.is_null() {
                continue;
            }
            text.push('\n');
            if let Some(value) = value.as_str() {
                text.push_str(value);
            } else {
                text.push_str(&value.to_string());
            }
        }
    }
    text
}

pub(super) fn synchronize_retention(index: &Connection, authority: &Connection) -> Result<()> {
    let retained: BTreeSet<_> = references(authority, "")?
        .iter()
        .map(Reference::key)
        .collect();
    let mut statement = index.prepare("SELECT id FROM sources")?;
    let ids = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut purged = false;
    for id in ids {
        if retained.contains(&id) {
            continue;
        }
        index.execute("DELETE FROM sources WHERE id=?1", [&id])?;
        index.execute("DELETE FROM versions WHERE source=?1", [&id])?;
        index.execute("DELETE FROM usage_totals WHERE source=?1", [&id])?;
        purged = true;
    }
    if purged {
        index.execute_batch("DELETE FROM snapshots; DELETE FROM cursors;")?;
    }
    Ok(())
}

fn receipts(
    connection: &Connection,
    reference: &Reference,
) -> Result<Vec<crate::delivery::NativeReceipt>> {
    if !has_receipts(connection)? {
        return Ok(Vec::new());
    }
    let mut statement = connection.prepare("SELECT payload FROM delivery_receipts WHERE session=?1 AND unit IN (SELECT unit FROM retained_sessions WHERE runtime=?2 AND session=?1) ORDER BY rowid DESC LIMIT 200")?;
    let mut receipts = Vec::new();
    let mut bytes = 0;
    for row in statement.query_map(params![reference.session, reference.runtime], |row| {
        row.get::<_, String>(0)
    })? {
        let payload = row?;
        bytes += payload.len();
        if bytes > 4 * 1024 * 1024 {
            return Err(Error::StoreBusy);
        }
        receipts.push(serde_json::from_str(&payload)?);
    }
    Ok(receipts)
}

fn has_receipts(connection: &Connection) -> Result<bool> {
    Ok(connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='delivery_receipts')",[],|row|row.get(0))?)
}
