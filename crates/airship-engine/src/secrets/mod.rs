use crate::{
    operations::{Authorization, InspectionScope, RequestKey, hash, random_hex},
    paths::{OwnerLock, Paths},
    storage::{self, db, unsigned},
};
use airship_protocol::ipc::{MAX_SECRET_INPUT, SecretInput};
use nix::{
    fcntl::{OFlag, openat, renameat},
    sys::stat::Mode,
    unistd::{UnlinkatFlags, unlinkat},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
};

pub struct Mutation {
    pub authorization: Authorization,
    pub generation: String,
    pub key: RequestKey,
    pub id: String,
    pub value: Option<SecretInput>,
    pub dry_run: bool,
}

pub enum Request {
    Present(String),
    Change(Mutation),
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

pub(crate) fn bytes(request: &Request) -> storage::Result<usize> {
    let (id, extra) = match request {
        Request::Present(id) => (id, 0),
        Request::Change(change) => (
            &change.id,
            change
                .value
                .as_ref()
                .map_or(0, |value| value.expose().len())
                + change.generation.len()
                + change.authorization.principal_key.len()
                + change.key.random.len(),
        ),
    };
    if !valid_id(id) || extra > 16384 {
        return Err(storage::Error::InvalidRequest("provider_secret"));
    }
    Ok(id.len() + extra)
}

fn directory(paths: &Paths, create: bool) -> storage::Result<Option<File>> {
    paths.validate()?;
    let path = paths.secrets();
    if create {
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => File::open(paths.home())?.sync_all()?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
    }
    let directory = match OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_DIRECTORY | nix::libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if !create && error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = directory.metadata()?;
    if !metadata.is_dir()
        || metadata.uid() != fs::metadata(paths.home())?.uid()
        || metadata.mode() & 0o777 != 0o700
    {
        return Err(storage::Error::InvalidRequest("provider_secret_directory"));
    }
    Ok(Some(directory))
}

fn read(directory: &File, id: &str) -> storage::Result<Option<SecretInput>> {
    let fd = match openat(
        directory,
        format!("{id}.key").as_str(),
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(nix::errno::Errno::ENOENT) => return Ok(None),
        Err(_) => return Err(storage::Error::InvalidRequest("provider_secret_file")),
    };
    let file = File::from(fd);
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != directory.metadata()?.uid()
        || metadata.mode() & 0o777 != 0o600
        || metadata.nlink() != 1
        || metadata.len() > MAX_SECRET_INPUT as u64
    {
        return Err(storage::Error::InvalidRequest("provider_secret_file"));
    }
    let mut value = String::new();
    file.take(MAX_SECRET_INPUT as u64 + 1)
        .read_to_string(&mut value)?;
    SecretInput::new(value)
        .map(Some)
        .map_err(|_| storage::Error::InvalidRequest("provider_secret_file"))
}

pub(crate) fn credential(paths: &Paths, id: &str) -> storage::Result<Option<SecretInput>> {
    if !valid_id(id) {
        return Err(storage::Error::InvalidRequest("provider_secret"));
    }
    directory(paths, false)?
        .map(|directory| read(&directory, id))
        .transpose()
        .map(Option::flatten)
}

pub fn metadata_key(key: RequestKey) -> RequestKey {
    RequestKey {
        random: hash(format!("providers add:key:{}", key.random).as_bytes())[..32].into(),
        issued_at: key.issued_at,
    }
}

fn write(
    paths: &Paths,
    owner: &OwnerLock,
    id: &str,
    value: Option<&SecretInput>,
) -> storage::Result<()> {
    let directory = directory(paths, value.is_some())?;
    let Some(directory) = directory else {
        return Ok(());
    };
    read(&directory, id)?;
    let name = format!("{id}.key");
    if let Some(value) = value {
        let temporary = format!(".key-{}", random_hex(16)?);
        let result = (|| {
            let fd = openat(
                &directory,
                temporary.as_str(),
                OFlag::O_WRONLY
                    | OFlag::O_CREAT
                    | OFlag::O_EXCL
                    | OFlag::O_NOFOLLOW
                    | OFlag::O_CLOEXEC,
                Mode::S_IRUSR | Mode::S_IWUSR,
            )
            .map_err(|_| storage::Error::InvalidRequest("provider_secret_file"))?;
            let mut file = File::from(fd);
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.write_all(value.expose().as_bytes())?;
            file.sync_all()?;
            owner.validate()?;
            renameat(&directory, temporary.as_str(), &directory, name.as_str())
                .map_err(|_| storage::Error::InvalidRequest("provider_secret_file"))?;
            directory.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = unlinkat(&directory, temporary.as_str(), UnlinkatFlags::NoRemoveDir);
        }
        result
    } else {
        owner.validate()?;
        match unlinkat(&directory, name.as_str(), UnlinkatFlags::NoRemoveDir) {
            Ok(()) | Err(nix::errno::Errno::ENOENT) => (),
            Err(_) => return Err(storage::Error::InvalidRequest("provider_secret_file")),
        }
        directory.sync_all()?;
        Ok(())
    }
}

pub(crate) fn apply(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    request: Request,
    now: u64,
) -> storage::Result<Value> {
    bytes(&request)?;
    owner.validate()?;
    let change = match request {
        Request::Present(id) => {
            let present = directory(paths, false)?
                .map(|directory| read(&directory, &id))
                .transpose()?
                .flatten()
                .is_some();
            return Ok(json!({"id":id,"key_present":present}));
        }
        Request::Change(change) => change,
    };
    let (generation, policy): (String, u64) = connection.query_row(
        "SELECT generation,policy_revision FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?)),
    )?;
    if generation != change.generation || policy != change.authorization.policy_revision {
        return Err(storage::Error::RevisionChanged);
    }
    if !matches!(change.authorization.inspect, InspectionScope::Operator) {
        return Err(storage::Error::Refused);
    }
    change.key.validate(now)?;
    let payload = json!({"provider":change.id,"remove":change.value.is_none()}).to_string();
    let payload_hash = hash(payload.as_bytes());
    let saved: Option<(String, String, Option<String>)> = connection.query_row(
        "SELECT principal_key,payload_hash,result FROM operations WHERE generation=?1 AND request_key=?2",
        params![generation,change.key.random], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
    if let Some((principal, previous, result)) = saved {
        if principal != change.authorization.principal_key || previous != payload_hash {
            return Err(storage::Error::IdempotencyConflict("payload_or_principal"));
        }
        return result
            .map(|result| serde_json::from_str(&result).map_err(Into::into))
            .unwrap_or(Err(storage::Error::StoreBusy));
    }
    if change.dry_run {
        return Ok(json!({"id":change.id,"dry_run":true}));
    }
    let operations: u64 = connection.query_row("SELECT count(*) FROM operations", [], |row| {
        unsigned(row, 0)
    })?;
    if operations >= 180000 {
        return Err(storage::Error::StoreBusy);
    }
    let operation = format!("op-{}", random_hex(16)?);
    connection.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES(?1,?2,?3,?4,?5,?6,?7,'providers key','writing','unknown',1,?8,?8,?9)", params![generation,operation,change.key.random,db(change.key.issued_at)?,change.authorization.principal_key,payload_hash,payload,db(now)?,db(policy)?])?;
    write(paths, owner, &change.id, change.value.as_ref())?;
    let result = json!({"id":change.id,"key_present":change.value.is_some()});
    let transaction = connection.transaction()?;
    transaction.execute("UPDATE operations SET phase='succeeded',outcome='succeeded',revision=2,result=?2,updated_at=?3 WHERE id=?1", params![operation,result.to_string(),db(now)?])?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'provider.key_changed',?2,2,'public','{}',?3)", params![operation,change.id,db(now)?])?;
    transaction.commit()?;
    Ok(result)
}

#[cfg(test)]
mod tests;
