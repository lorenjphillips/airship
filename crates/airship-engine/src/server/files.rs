use super::*;
use crate::{
    install::{Registration, State},
    operations::{hash, random_hex},
    paths::OwnerLock,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS surface_files(path TEXT PRIMARY KEY,before_hash TEXT NOT NULL,content BLOB NOT NULL,digest TEXT NOT NULL,label TEXT NOT NULL,phase TEXT NOT NULL,principal TEXT NOT NULL); CREATE TABLE IF NOT EXISTS server_hosting(singleton INTEGER PRIMARY KEY CHECK(singleton=1),content TEXT NOT NULL);";

pub(crate) struct Publication<'a> {
    pub path: &'a Path,
    pub content: &'a [u8],
    pub label: &'a str,
}

pub(crate) fn publish(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    publication: Publication<'_>,
    principal: &str,
    now: u64,
    dry_run: bool,
) -> storage::Result<()> {
    let Publication {
        path,
        content,
        label,
    } = publication;
    owner.validate()?;
    crate::install::external_parents(path, false)?;
    let before = crate::install::external_source(path, fs::metadata(paths.home())?.uid())?;
    let current = before
        .as_ref()
        .map_or_else(|| "absent".into(), |bytes| hash(bytes));
    let previous: Option<String> = connection
        .query_row(
            "SELECT digest FROM surface_files WHERE path=?1 AND phase='applied'",
            [path.to_string_lossy().as_ref()],
            |row| row.get(0),
        )
        .optional()?;
    let installed: Option<String> = connection
        .query_row(
            "SELECT digest FROM install_effects WHERE path=?1 AND phase='applied'",
            [path.to_string_lossy().as_ref()],
            |row| row.get(0),
        )
        .optional()?;
    if before.is_some()
        && previous.as_deref() != Some(&current)
        && installed.as_deref() != Some(&current)
    {
        return Err(storage::Error::InvalidRequest("surface_file_exists"));
    }
    if label == "skill"
        && previous.is_none()
        && path.parent().is_some_and(|directory| directory.exists())
    {
        return Err(storage::Error::InvalidRequest("surface_file_exists"));
    }
    if dry_run {
        return Ok(());
    }
    let pending: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM surface_files WHERE phase='intent')",
        [],
        |row| row.get(0),
    )?;
    if pending {
        return Err(storage::Error::RevisionChanged);
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute("INSERT INTO surface_files VALUES(?1,?2,?3,?4,?5,'intent',?6) ON CONFLICT(path) DO UPDATE SET before_hash=excluded.before_hash,content=excluded.content,digest=excluded.digest,label=excluded.label,phase='intent',principal=excluded.principal",params![path.to_string_lossy(),current,content,hash(content),label,principal])?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'setup.file_intent',?2,1,'public',?3,?4)",params![random_hex(16)?,path.to_string_lossy(),json!({"caller":principal,"kind":label}).to_string(),storage::db(now)?])?;
    transaction.commit()?;
    recover(connection, paths, owner, now)
}

pub(crate) fn recover(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    now: u64,
) -> storage::Result<()> {
    let effects = connection.prepare("SELECT path,before_hash,content,digest,label FROM surface_files WHERE phase='intent' ORDER BY path")?.query_map([],|row|Ok((PathBuf::from(row.get::<_,String>(0)?),row.get::<_,String>(1)?,row.get::<_,Vec<u8>>(2)?,row.get::<_,String>(3)?,row.get::<_,String>(4)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for (path, before, content, digest, label) in effects {
        owner.validate()?;
        crate::install::external_parents(&path, true)?;
        let uid = fs::metadata(paths.home())?.uid();
        let fingerprint = || {
            crate::install::external_source(&path, uid)
                .map(|bytes| bytes.map_or_else(|| "absent".into(), |bytes| hash(&bytes)))
        };
        let current = fingerprint()?;
        if current != digest {
            if current != before {
                return Err(storage::Error::RevisionChanged);
            }
            let parent = path
                .parent()
                .ok_or(storage::Error::InvalidRequest("surface_path"))?;
            let temporary = parent.join(format!(".airship-surface-{}", random_hex(16)?));
            let result = (|| -> storage::Result<()> {
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&temporary)?;
                file.write_all(&content)?;
                file.sync_all()?;
                owner.validate()?;
                crate::install::external_parents(&path, false)?;
                if fingerprint()? != before {
                    return Err(storage::Error::RevisionChanged);
                }
                fs::rename(&temporary, &path)?;
                fs::File::open(parent)?.sync_all()?;
                Ok(())
            })();
            if result.is_err() {
                let _ = fs::remove_file(&temporary);
            }
            result?;
        }
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state: Option<String> = transaction
            .query_row(
                "SELECT content FROM installation WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let mut state = state
            .map(|state| serde_json::from_str::<State>(&state))
            .transpose()?
            .unwrap_or_default();
        state
            .outside
            .retain(|registration| registration.path != path);
        state.outside.push(Registration {
            path: path.clone(),
            digest: crate::install::manager::digest(&content),
            label,
        });
        transaction.execute("INSERT INTO installation VALUES(1,?1) ON CONFLICT(singleton) DO UPDATE SET content=excluded.content",[serde_json::to_string(&state)?])?;
        transaction.execute(
            "UPDATE surface_files SET phase='applied',content=x'' WHERE path=?1",
            [path.to_string_lossy().as_ref()],
        )?;
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'setup.file_applied',?2,1,'public','{}',?3)",params![random_hex(16)?,path.to_string_lossy(),storage::db(now)?])?;
        transaction.commit()?;
    }
    Ok(())
}
