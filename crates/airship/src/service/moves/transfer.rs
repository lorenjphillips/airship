use super::*;

pub(super) fn move_directory(
    service: &Service,
    id: &str,
    name: &str,
) -> Result<PathBuf, ErrorRecord> {
    let path = artifact(service, id, name)?;
    moves::session::directory(
        &service.home,
        path.strip_prefix(&service.home)
            .map_err(|_| error("internal", "move artifact path mismatch"))?,
    )
    .map_err(adapter_error)
}

pub(super) async fn precopy(service: &Service, source: &Record) -> Result<(), ErrorRecord> {
    let saved = unit(service, &source.binding.unit).await?;
    let cache = move_directory(service, &source.binding.id, "precopy")?;
    let cwd = PathBuf::from(&saved.spec.cwd);
    let reference: moves::session::SessionRef =
        serde_json::from_value(source.spec["session_ref"].clone())
            .map_err(|failure| error("internal", failure.to_string()))?;
    let cache_copy = cache.clone();
    tokio::task::spawn_blocking(move || {
        moves::workspace::precopy(&cwd, &cache_copy).map_err(adapter_error)?;
        for path in &reference.files {
            let bytes = moves::session::read(&reference.config, path).map_err(adapter_error)?;
            let digest = airship_engine::operations::hash(&bytes);
            moves::session::put(&cache_copy, Path::new(&digest), &bytes).map_err(adapter_error)?;
        }
        moves::transfer::files(&cache_copy).map_err(adapter_error)?;
        Ok::<_, ErrorRecord>(())
    })
    .await
    .map_err(|e| error("internal", e.to_string()))??;
    Box::pin(stage_precopy(service, source, &cache)).await?;
    Box::pin(agree_on_history(service, source, &saved.spec.cwd)).await
}

async fn agree_on_history(
    service: &Service,
    source: &Record,
    cwd: &str,
) -> Result<(), ErrorRecord> {
    use moves::workspace::history;
    if source.binding.source == source.binding.destination {
        return Ok(());
    }
    let (cwd, home) = (PathBuf::from(cwd), destination_home()?);
    let known = tokio::task::spawn_blocking(move || history::known(&cwd, &home)).await;
    let Ok(Ok(Some(known))) = known else {
        return Ok(());
    };
    for attempt in 1..=2 {
        let source = record(service, &source.binding.id, Role::Source).await?;
        let reply = Box::pin(remote_data(
            service,
            &source,
            CommandId::InternalMoveReserve,
            json!({"precopy":true,"known":known,"attempt":attempt}),
            None,
        ))
        .await;
        if let Ok((_, reply)) = reply {
            if let Ok(base) = serde_json::from_value::<Vec<String>>(reply["base"].clone()) {
                let moved = move_directory(service, &source.binding.id, "")?;
                let _ = history::agree(&moved, &known, &base);
            }
            break;
        }
    }
    Ok(())
}

pub(super) async fn offer_history(
    service: &Service,
    source: &Record,
    known: moves::workspace::history::Known,
) -> Result<Vec<String>, ErrorRecord> {
    let snapshot = units::snapshot(service).await?;
    let mut recent: Vec<_> = snapshot.units.iter().collect();
    recent.sort_by_key(|unit| {
        (
            unit.id != source.binding.unit,
            std::cmp::Reverse(unit.started),
        )
    });
    let mut folders: Vec<PathBuf> = Vec::new();
    for unit in recent {
        let folder = PathBuf::from(&unit.spec.cwd);
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    let home = destination_home()?;
    let moved = move_directory(service, &source.binding.id, "")?;
    tokio::task::spawn_blocking(move || {
        moves::workspace::history::offer(&moved, &known, &home, &folders).unwrap_or_default()
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))
}

async fn stage_precopy(
    service: &Service,
    source: &Record,
    cache: &Path,
) -> Result<(), ErrorRecord> {
    use airship_engine::transport::move_scope::Chunk;
    let local = if source.binding.destination == service.host {
        Some(move_directory(
            service,
            &source.binding.id,
            "precopy-destination",
        )?)
    } else {
        None
    };
    let mut batch = Vec::new();
    for path in moves::transfer::files(cache).map_err(adapter_error)? {
        let digest = path
            .to_str()
            .ok_or_else(|| error("internal", "invalid pre-copy cache path"))?;
        let bytes = moves::session::read(cache, &path).map_err(adapter_error)?;
        if airship_engine::operations::hash(&bytes) != digest {
            return Err(error(
                "preflight_failed",
                "source pre-copy cache digest mismatch",
            ));
        }
        let mut chunks: Vec<_> = bytes
            .chunks(128 * 1024)
            .map(|part| Chunk {
                offset: 0,
                total: part.len() as u64,
                sha256: airship_engine::operations::hash(part),
                bytes: part.to_vec(),
            })
            .collect();
        if chunks.is_empty() {
            chunks.push(Chunk {
                offset: 0,
                total: 0,
                sha256: digest.into(),
                bytes: Vec::new(),
            });
        }
        for chunk in chunks {
            batch.push(chunk);
            if batch.len() == moves::transfer::BATCH_BLOCKS {
                send_precopy_batch(service, source, local.as_deref(), &batch).await?;
                batch.clear();
            }
        }
    }
    if !batch.is_empty() {
        send_precopy_batch(service, source, local.as_deref(), &batch).await?;
    }
    Ok(())
}

async fn send_precopy_batch(
    service: &Service,
    source: &Record,
    local: Option<&Path>,
    batch: &[airship_engine::transport::move_scope::Chunk],
) -> Result<(), ErrorRecord> {
    if let Some(local) = local {
        moves::transfer::cache_batch(local, batch).map_err(adapter_error)?;
    } else {
        remote(
            service,
            source,
            CommandId::InternalMoveReserve,
            json!({"precopy":true,"chunks":batch}),
            None,
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn transfer(service: &Service, source: &Record) -> Result<(), ErrorRecord> {
    use airship_engine::transport::move_scope::Chunk;
    let bundle = artifact(service, &source.binding.id, "bundle")?;
    let inventory = moves::transfer::inventory(&bundle).map_err(adapter_error)?;
    let (_, reply) = Box::pin(remote_data(
        service,
        source,
        CommandId::InternalMoveRecv,
        json!({"inventory":inventory}),
        None,
    ))
    .await?;
    let mut missing: Vec<moves::transfer::Missing> =
        serde_json::from_value(reply["missing"].clone())
            .map_err(|_| error("delegation_invalid", "missing transfer inventory receipt"))?;
    let mut batch = Vec::new();
    missing.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then(left.offset.cmp(&right.offset))
    });
    let mut opened = None;
    for needed in &missing {
        let entry = inventory
            .iter()
            .find(|entry| entry.path == needed.path)
            .ok_or_else(|| {
                error(
                    "delegation_invalid",
                    "destination requested an unlisted file",
                )
            })?;
        if needed.offset % (128 * 1024) != 0
            || needed.offset > entry.bytes
            || needed.bytes != (entry.bytes - needed.offset).min(128 * 1024)
            || entry.blocks.get((needed.offset / (128 * 1024)) as usize) != Some(&needed.sha256)
        {
            return Err(error(
                "delegation_invalid",
                "destination requested an unlisted block",
            ));
        }
        use std::io::{Read, Seek, SeekFrom};
        use std::os::unix::fs::OpenOptionsExt;
        if opened.as_ref().is_none_or(|(path, _)| path != &needed.path) {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NOFOLLOW)
                .open(bundle.join(&needed.path))
                .map_err(|e| error("preflight_failed", e.to_string()))?;
            opened = Some((needed.path.clone(), file));
        }
        let file = opened
            .as_mut()
            .ok_or_else(|| error("internal", "transfer file missing"))?;
        let (_, file) = file;
        file.seek(SeekFrom::Start(needed.offset))
            .map_err(|e| error("preflight_failed", e.to_string()))?;
        let mut bytes = vec![0; needed.bytes as usize];
        file.read_exact(&mut bytes)
            .map_err(|e| error("preflight_failed", e.to_string()))?;
        batch.push(Chunk {
            offset: 0,
            total: needed.bytes,
            sha256: needed.sha256.clone(),
            bytes,
        });
        if batch.len() == moves::transfer::BATCH_BLOCKS {
            remote(
                service,
                source,
                CommandId::InternalMoveRecv,
                json!({"chunks":batch}),
                None,
            )
            .await?;
            batch.clear();
        }
    }
    if !batch.is_empty() {
        remote(
            service,
            source,
            CommandId::InternalMoveRecv,
            json!({"chunks":batch}),
            None,
        )
        .await?;
    }
    if !missing.is_empty() {
        let (_, reply) = Box::pin(remote_data(
            service,
            source,
            CommandId::InternalMoveRecv,
            json!({"inventory":inventory}),
            None,
        ))
        .await?;
        let remaining: Vec<moves::transfer::Missing> =
            serde_json::from_value(reply["missing"].clone())
                .map_err(|_| error("delegation_invalid", "missing final assembly receipt"))?;
        if !remaining.is_empty() {
            return Err(error(
                "preflight_failed",
                "final transfer content is incomplete",
            ));
        }
    }
    Ok(())
}

pub(super) async fn destination_generation(
    service: &Service,
    destination: &str,
) -> Result<String, ErrorRecord> {
    use airship_engine::transport::inventory::{self, Reply, Request};
    if destination == service.host {
        return Ok(service.generation.clone());
    }
    let Reply::Context(Some(context)) = inventory::request(&service.writer, Request::Open)
        .await
        .map_err(storage_error)?
    else {
        return Err(error("delegation_invalid", "peer service is not enrolled"));
    };
    Ok(context
        .trust
        .enrollment(destination)
        .map_err(|e| error(e.code(), e.to_string()))?
        .endpoint
        .generation)
}

pub(super) fn context_socket(service: &Service) -> Result<String, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    Ok(match context.launcher.server.socket() {
        airship_engine::host::tmux::Socket::Name(name) => name.clone(),
        airship_engine::host::tmux::Socket::Path(path) => path.display().to_string(),
    })
}
