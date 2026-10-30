use super::*;
use crate::{
    operations::{hash, random_hex},
    paths::OwnerLock,
};
use rusqlite::{TransactionBehavior, params};
use std::{
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS installation(singleton INTEGER PRIMARY KEY CHECK(singleton=1),content TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS install_effects(path TEXT PRIMARY KEY,before_hash TEXT NOT NULL,digest TEXT NOT NULL,content BLOB NOT NULL,mode INTEGER NOT NULL,phase TEXT NOT NULL CHECK(phase IN ('intent','applied')),kind TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS install_batches(singleton INTEGER PRIMARY KEY CHECK(singleton=1),content TEXT NOT NULL,phase TEXT NOT NULL);
";

pub(super) fn source(path: &Path, uid: u32) -> storage::Result<Option<Vec<u8>>> {
    let m = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !m.is_file()
        || m.file_type().is_symlink()
        || m.nlink() != 1
        || m.uid() != uid
        || m.len() > 1024 * 1024
    {
        return Err(storage::Error::InvalidRequest("install_file"));
    }
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    let opened = f.metadata()?;
    if opened.dev() != m.dev() || opened.ino() != m.ino() {
        return Err(storage::Error::RevisionChanged);
    }
    let mut bytes = Vec::new();
    f.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 1024 * 1024 {
        return Err(storage::Error::InvalidRequest("install_file"));
    }
    Ok(Some(bytes))
}
fn fingerprint(bytes: &Option<Vec<u8>>) -> String {
    bytes.as_ref().map_or_else(|| "absent".into(), |b| hash(b))
}

pub(super) fn parents(path: &Path, create: bool) -> storage::Result<()> {
    let parent = path
        .parent()
        .ok_or(storage::Error::InvalidRequest("install_path"))?;
    if !parent.is_absolute()
        || parent
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(storage::Error::InvalidRequest("install_path"));
    }
    for ancestor in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match fs::symlink_metadata(ancestor) {
            Ok(m) if !m.is_dir() || m.file_type().is_symlink() => {
                return Err(storage::Error::InvalidRequest("install_parent"));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if create {
                    fs::DirBuilder::new().mode(0o700).create(ancestor)?;
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

struct File {
    path: PathBuf,
    bytes: Vec<u8>,
    mode: u32,
    kind: &'static str,
}

pub(crate) fn apply(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    request: Request,
    now: u64,
) -> storage::Result<Result<Value, ErrorRecord>> {
    owner.validate()?;
    if !matches!(
        request.authorization.inspect,
        crate::operations::InspectionScope::External
    ) {
        return Err(storage::Error::Refused);
    }
    let (previous_host, revision): (String, u64) = connection.query_row(
        "SELECT host_identity,policy_revision FROM meta WHERE singleton=1",
        [],
        |r| Ok((r.get(0)?, crate::storage::unsigned(r, 1)?)),
    )?;
    if revision != request.authorization.policy_revision {
        return Err(storage::Error::RevisionChanged);
    }
    let host = if previous_host == "local" {
        request
            .options
            .controller_id
            .clone()
            .unwrap_or(previous_host.clone())
    } else {
        previous_host.clone()
    };
    let migration = (host != previous_host).then(|| (previous_host.clone(), host.clone()));
    if migration.is_some()
        && paths.home().join("identity").exists()
        && !crate::transport::rename::ready(paths.home(), &host)?
        && !request.dry_run
    {
        return Ok(Err(document::error(
            "busy",
            "authenticated controller trust rotation is required before identity migration",
        )));
    }
    if migration.is_some()
        && matches!(
            crate::moves::store::apply(connection, crate::moves::Request::Active, now)?,
            crate::moves::Reply::Active(true)
        )
    {
        return Ok(Err(document::error(
            "move_in_progress",
            "resolve active moves before controller renaming",
        )));
    }
    let document = match validate(paths.home(), &host, &request.options, request.dry_run) {
        Ok(d) => d,
        Err(e) => return Ok(Err(e)),
    };
    let saved: Option<String> = connection
        .query_row(
            "SELECT content FROM installation WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let saved: Option<State> = saved.map(|v| serde_json::from_str(&v)).transpose()?;
    let scheduler = request
        .options
        .scheduler
        .unwrap_or(saved.as_ref().is_none_or(|s| s.scheduler));
    let mut result = match preview(
        paths.home(),
        &host,
        &request.options,
        &request.user_home,
        saved.as_ref(),
    ) {
        Ok(p) => p,
        Err(e) => return Ok(Err(e)),
    };
    if request.dry_run {
        return Ok(Ok(result));
    }
    if scheduler {
        request.manager.preflight()?;
    }
    let pending: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM install_batches WHERE phase='intent')",
        [],
        |r| r.get(0),
    )?;
    if pending {
        recover(connection, paths, owner, now)?;
    }
    let mut files = Vec::new();
    if document.controller {
        files.push(File {
            path: paths.home().join("config.json"),
            bytes: match source(
                &paths.home().join("config.json"),
                fs::metadata(paths.home())?.uid(),
            )? {
                Some(bytes) if serde_json::from_slice::<Value>(&bytes)? == document.raw => bytes,
                _ => serde_json::to_vec_pretty(&document.raw)?,
            },
            mode: 0o600,
            kind: "config",
        });
        let host_doc = match document.host_document(&host, now, "", paths.home()) {
            Ok(d) => d,
            Err(e) => return Ok(Err(e)),
        };
        files.push(File {
            path: paths.home().join("host.json"),
            bytes: serde_json::to_vec_pretty(&host_doc)?,
            mode: 0o600,
            kind: "config",
        });
    }
    for resource in request.resources {
        if !Path::new(&resource.path)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return Err(storage::Error::InvalidRequest("install_resource"));
        }
        files.push(File {
            path: paths.home().join("lib/frameworks").join(resource.path),
            bytes: resource.bytes,
            mode: if resource.executable { 0o700 } else { 0o600 },
            kind: "framework",
        });
    }
    let generation: String =
        connection.query_row("SELECT generation FROM meta WHERE singleton=1", [], |r| {
            r.get(0)
        })?;
    let old_mode: Option<String> = connection
        .query_row(
            "SELECT mode FROM permission_state WHERE host=?1",
            [&previous_host],
            |r| r.get(0),
        )
        .optional()?;
    let old_mode = crate::config::permissions::Mode::parse(old_mode.as_deref().unwrap_or("ask"))
        .map_err(|_| storage::Error::InvalidRequest("permission mode"))?;
    let new_mode = crate::config::permissions::Mode::parse(
        document.raw["hosts"][&host]["permissions"]["mode"]
            .as_str()
            .unwrap_or("ask"),
    )
    .map_err(|_| storage::Error::InvalidRequest("permission mode"))?;
    let transitions = if old_mode != new_mode {
        vec![crate::config::permissions::Transition {
            host: host.clone(),
            from: old_mode,
            to: new_mode,
            apply: if new_mode < old_mode {
                "idle"
            } else {
                "next-restart"
            }
            .into(),
            changed_by: if request.options.permissions.is_some() {
                "operator (cli)"
            } else {
                "file-edit"
            }
            .into(),
        }]
    } else {
        Vec::new()
    };
    let mut state = State {
        scheduler,
        migration,
        outside: saved.map_or_else(Vec::new, |s| s.outside),
        mutation: Some(Mutation {
            operation: format!("op-{}", random_hex(16)?),
            principal: request.authorization.principal_key.clone(),
            asker: request.authorization.asker_key.clone(),
            policy_revision: revision,
            generation,
            transitions,
        }),
    };
    for resource in request.terminfo {
        if !["x/xterm-ghostty", "78/xterm-ghostty"].contains(&resource.path.as_str())
            || resource.bytes.len() > 65536
        {
            return Err(storage::Error::InvalidRequest("terminfo_resource"));
        }
        let path = request.user_home.join(".terminfo").join(&resource.path);
        let before = source(&path, fs::metadata(paths.home())?.uid())?;
        let previous: Option<String> = connection.query_row("SELECT digest FROM install_effects WHERE path=?1 AND kind='terminfo' AND phase='applied'", [path.to_string_lossy().as_ref()], |r| r.get(0)).optional()?;
        if before
            .as_ref()
            .is_some_and(|bytes| previous.as_deref() != Some(hash(bytes).as_str()))
        {
            continue;
        }
        state.outside.retain(|r| r.path != path);
        state.outside.push(Registration {
            path: path.clone(),
            digest: manager::digest(&resource.bytes),
            label: "terminfo".into(),
        });
        files.push(File {
            path,
            bytes: resource.bytes,
            mode: 0o600,
            kind: "terminfo",
        });
    }
    if scheduler {
        let backend = if cfg!(target_os = "macos") {
            manager::Backend::Launchd
        } else {
            manager::Backend::Systemd
        };
        for (path, label) in definitions(&request.user_home) {
            let argv = if label.contains("tmux") {
                let tmux = request
                    .tmux_executable
                    .clone()
                    .or_else(|| {
                        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                            .filter(|p| p.is_absolute())
                            .map(|p| p.join("tmux"))
                            .find(|p| p.is_file())
                    })
                    .ok_or(storage::Error::InvalidRequest("tmux_missing"))?;
                let socket = socket(paths, &request.user_home)
                    .map_err(|_| storage::Error::InvalidRequest("tmux_socket"))?;
                let (flag, value) = match socket {
                    crate::host::tmux::Socket::Name(name) => ("-L", name),
                    crate::host::tmux::Socket::Path(path) => ("-S", path.display().to_string()),
                };
                vec![
                    tmux.display().to_string(),
                    flag.into(),
                    value,
                    "-f".into(),
                    "/dev/null".into(),
                    "-D".into(),
                ]
            } else {
                vec![
                    request.executable.display().to_string(),
                    "service".into(),
                    "run".into(),
                ]
            };
            let bytes = manager::definition(backend, label, &argv, paths.home())?.into_bytes();
            state.outside.retain(|r| r.path != path);
            state.outside.push(Registration {
                path: path.clone(),
                digest: manager::digest(&bytes),
                label: label.into(),
            });
            files.push(File {
                path,
                bytes,
                mode: 0o600,
                kind: "service",
            });
        }
    }
    if let Some(mutation) = &state.mutation {
        for change in &mutation.transitions {
            let busy: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM runtime_pending_policy WHERE json_extract(payload,'$.applied')=0 AND (json_extract(payload,'$.operation') IS NOT NULL OR json_extract(payload,'$.apply')<>?1))", [&change.apply], |r| r.get(0))?;
            if busy {
                return Err(storage::Error::StoreBusy);
            }
        }
    }
    let mut prepared = Vec::new();
    for file in files {
        parents(&file.path, false)?;
        let before = fingerprint(&source(&file.path, fs::metadata(paths.home())?.uid())?);
        let previous: Option<String> = connection
            .query_row(
                "SELECT digest FROM install_effects WHERE path=?1 AND phase='applied'",
                [file.path.to_string_lossy().as_ref()],
                |r| r.get(0),
            )
            .optional()?;
        if before != "absent"
            && file.kind != "config"
            && previous.as_deref() != Some(&before)
            && before != hash(&file.bytes)
        {
            return Ok(Err(document::error(
                "invalid_value",
                format!(
                    "installation preserves an unowned or edited file: {}",
                    file.path.display()
                ),
            )));
        }
        prepared.push((file, before));
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for (file, before) in prepared {
        transaction.execute("INSERT INTO install_effects VALUES(?1,?2,?3,?4,?5,'intent',?6) ON CONFLICT(path) DO UPDATE SET before_hash=excluded.before_hash,digest=excluded.digest,content=excluded.content,mode=excluded.mode,phase='intent',kind=excluded.kind", params![file.path.to_string_lossy(),before,hash(&file.bytes),file.bytes,file.mode,file.kind])?;
    }
    transaction.execute("INSERT INTO install_batches VALUES(1,?1,'intent') ON CONFLICT(singleton) DO UPDATE SET content=excluded.content,phase='intent'", [serde_json::to_string(&state)?])?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'install.intent','installation',1,'public','{}',?2)", params![random_hex(16)?,crate::storage::db(now)?])?;
    transaction.commit()?;
    recover(connection, paths, owner, now)?;
    result["dry_run"] = json!(false);
    result["controller_renamed"] = json!(state.migration);
    result["framework"] = document
        .raw
        .get("framework")
        .cloned()
        .unwrap_or(json!("default"));
    result["message"] =
        json!("no default models set: runtimes will use their own defaults (airship models use …)");
    Ok(Ok(result))
}

pub(crate) fn recover(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    now: u64,
) -> storage::Result<()> {
    let batch: Option<String> = connection
        .query_row(
            "SELECT content FROM install_batches WHERE singleton=1 AND phase='intent'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(batch) = batch else {
        return Ok(());
    };
    let effects = connection.prepare("SELECT path,before_hash,digest,content,mode FROM install_effects WHERE phase='intent' ORDER BY path")?.query_map([], |r| Ok((PathBuf::from(r.get::<_,String>(0)?),r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,Vec<u8>>(3)?,r.get::<_,u32>(4)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for (path, before, digest, bytes, mode) in effects {
        owner.validate()?;
        parents(&path, true)?;
        let current = fingerprint(&source(&path, fs::metadata(paths.home())?.uid())?);
        if current != digest {
            if current != before {
                return Err(storage::Error::RevisionChanged);
            }
            let parent = path
                .parent()
                .ok_or(storage::Error::InvalidRequest("install_path"))?;
            let temporary = parent.join(format!(".airship-install-{}", random_hex(8)?));
            let result = (|| -> storage::Result<()> {
                let mut f = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(mode)
                    .open(&temporary)?;
                f.write_all(&bytes)?;
                f.sync_all()?;
                owner.validate()?;
                parents(&path, false)?;
                if fingerprint(&source(&path, fs::metadata(paths.home())?.uid())?) != before {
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
    }
    owner.validate()?;
    let state: State = serde_json::from_str(&batch)?;
    let document = Document::load(paths.home())
        .map_err(|_| storage::Error::InvalidRequest("installed config"))?;
    let config = serde_json::to_string_pretty(&document.raw)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some((old, new)) = &state.migration {
        crate::config::identity::apply(&transaction, old, new, now)?;
    }
    if let Some(mutation) = &state.mutation {
        let authorization = Authorization {
            principal_key: mutation.principal.clone(),
            asker_key: mutation.asker.clone(),
            policy_revision: mutation.policy_revision,
            inspect: crate::operations::InspectionScope::External,
        };
        for change in &mutation.transitions {
            crate::config::permissions::record(
                &transaction,
                change,
                &authorization,
                &mutation.generation,
                &mutation.operation,
                "init",
                now,
            )?;
        }
    }
    if document.controller {
        transaction.execute("INSERT INTO config_saved VALUES(1,1,?1,?2) ON CONFLICT(singleton) DO UPDATE SET revision=revision+1,content=excluded.content,digest=excluded.digest", params![config,hash(config.as_bytes())])?;
    }
    transaction.execute(
        "UPDATE install_effects SET phase='applied',content=x'' WHERE phase='intent'",
        [],
    )?;
    transaction.execute("DELETE FROM uninstall_maintenance", [])?;
    transaction.execute("INSERT INTO installation VALUES(1,?1) ON CONFLICT(singleton) DO UPDATE SET content=excluded.content", [&batch])?;
    transaction.execute(
        "UPDATE install_batches SET phase='applied' WHERE singleton=1",
        [],
    )?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'install.applied','installation',1,'public','{}',?2)", params![random_hex(16)?,crate::storage::db(now)?])?;
    transaction.commit()?;
    let _ = paths;
    Ok(())
}

pub(crate) fn recovery_identity(
    connection: &Connection,
    old: &str,
    new: &str,
) -> storage::Result<bool> {
    let batch: Option<String> = connection
        .query_row(
            "SELECT content FROM install_batches WHERE singleton=1 AND phase='intent'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let state: Option<State> = batch.map(|b| serde_json::from_str(&b)).transpose()?;
    if state
        .and_then(|s| s.migration)
        .is_some_and(|(from, to)| from == old && to == new)
    {
        return Ok(true);
    }
    Ok(connection.query_row("SELECT EXISTS(SELECT 1 FROM config_identity_intents i JOIN config_publications p ON p.operation=i.operation WHERE i.old_host=?1 AND i.new_host=?2 AND p.phase='intent')", rusqlite::params![old,new], |r| r.get(0))?)
}
