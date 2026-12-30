use super::*;
use std::collections::BTreeSet;

const FOLLOWED: usize = 64;
const FOLLOW: u64 = 3600;

pub(in crate::service) fn followed(
    units: &[engine_units::Unit],
    known: &Value,
    at: u64,
) -> Vec<Value> {
    let mut names: BTreeSet<&str> = BTreeSet::new();
    let mut open: BTreeSet<&str> = BTreeSet::new();
    for unit in units.iter().filter(|unit| unit.closed.is_none()) {
        names.insert(&unit.name);
        open.insert(&unit.id);
    }
    let mut closed: Vec<_> = units
        .iter()
        .filter(|unit| {
            let data = &known[&unit.name]["data"];
            let recent = |closed: u64| at < closed.saturating_add(FOLLOW);
            unit.spec.role == "lane"
                && unit.closed.is_some_and(|closed| {
                    recent(closed) || data["unit_id"] == unit.id && data["pr"]["state"] == "OPEN"
                })
                && unit
                    .spec
                    .parent
                    .as_deref()
                    .is_some_and(|parent| open.contains(parent))
                && engine_units::worktree::branch(&unit.spec).is_some()
        })
        .collect();
    closed.sort_by_key(|unit| std::cmp::Reverse(unit.closed));
    closed.retain(|unit| names.insert(&unit.name));
    closed.truncate(FOLLOWED);
    let open = units.iter().filter(|unit| unit.closed.is_none());
    open.chain(closed)
        .map(|unit| {
            let mut value = engine_units::public_unit(unit);
            value["branch"] = json!(engine_units::worktree::branch(&unit.spec));
            value["framework"]["data"] = known[&unit.name]["data"].clone();
            if let Some(intent) = unit
                .spec
                .worktree
                .as_ref()
                .filter(|_| unit.closed.is_some())
            {
                value["dir"] = json!(intent.source);
            }
            value
        })
        .collect()
}

pub(in crate::service) async fn collect_status(service: &Service) -> Result<(), ErrorRecord> {
    let framework = load_framework(service, None)?;
    let status = &framework.document["status"];
    if status["exec"].is_null() {
        return Ok(());
    }
    let ttl = status["ttl_s"].as_u64().unwrap_or(120);
    if !framework_due(service, &framework, "status.collect", "status", ttl).await? {
        return Ok(());
    }
    let snapshot = units::snapshot(service).await?;
    let known = framework_snapshot(service, &framework).await?;
    let units = followed(&snapshot.units, &known["units"], now());
    let timeout = status["timeout_s"].as_u64().unwrap_or(60);
    let input = json!({"units":units});
    let _ = framework_hook(
        service,
        &framework,
        "/status/exec",
        "status.collect",
        "status",
        input,
        timeout,
    )
    .await;
    Ok(())
}

pub(super) async fn retire_aliases(service: &Service) -> Result<(), ErrorRecord> {
    let snapshot = units::snapshot(service).await?;
    for unit in &snapshot.units {
        let saved = state(service, &unit.id).await?;
        for (alias, launch) in &saved.alias_launches {
            let Some(root) = snapshot
                .launches
                .iter()
                .find(|saved| saved.id == *launch)
                .and_then(|launch| launch.root.as_ref())
            else {
                continue;
            };
            let root = root.managed().map_err(storage_error)?.process;
            if NativeProcessInspector
                .inspect(root.pid)
                .is_ok_and(|current| current.identity == root)
            {
                continue;
            }
            if !engine_units::valid_name(alias) {
                return Err(error("internal", "invalid retained rename alias"));
            }
            let path = service.home.join("units").join(alias);
            let mut targets = saved
                .aliases
                .iter()
                .map(|name| service.home.join("units").join(name))
                .collect::<Vec<_>>();
            targets.push(service.home.join("units").join(&unit.name));
            let removed = tokio::task::spawn_blocking(move || -> io::Result<bool> {
                match std::fs::symlink_metadata(&path) {
                    Err(failure) if failure.kind() == io::ErrorKind::NotFound => Ok(true),
                    Ok(metadata)
                        if metadata.file_type().is_symlink()
                            && targets.contains(&std::fs::read_link(&path)?) =>
                    {
                        std::fs::remove_file(&path)?;
                        Ok(true)
                    }
                    Ok(_) => Ok(false),
                    Err(failure) => Err(failure),
                }
            })
            .await
            .map_err(|e| error("internal", e.to_string()))?
            .map_err(|e| error("internal", e.to_string()))?;
            if removed {
                session_ops::request(
                    &service.writer,
                    Request::RetireAlias {
                        unit: unit.id.clone(),
                        alias: alias.clone(),
                        launch: launch.clone(),
                    },
                )
                .await
                .map_err(failure)?;
            }
        }
    }
    Ok(())
}

pub(super) async fn upload_retention(service: &Service) -> Result<(), ErrorRecord> {
    let root = service.home.join("uploads");
    tokio::task::spawn_blocking(move || -> io::Result<()> {
        match std::fs::symlink_metadata(&root) {
            Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(()),
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => return Err(io::Error::other("upload retention root changed")),
            Err(failure) => return Err(failure),
        }
        for entry in std::fs::read_dir(&root)?.take(10000) {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let valid = name.len() == 23
                && name.as_bytes()[8] == b'T'
                && name.as_bytes()[15] == b'Z'
                && name.as_bytes()[16] == b'-'
                && name[..8]
                    .bytes()
                    .chain(name[9..15].bytes())
                    .all(|byte| byte.is_ascii_digit())
                && name[17..].bytes().all(|byte| byte.is_ascii_hexdigit());
            if !valid {
                continue;
            }
            let metadata = std::fs::symlink_metadata(entry.path())?;
            if metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && metadata
                    .modified()?
                    .elapsed()
                    .is_ok_and(|age| age.as_secs() > 604800)
            {
                std::fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| error("internal", e.to_string()))?
    .map_err(|e| error("internal", e.to_string()))
}

pub(in crate::service) async fn framework_status(
    service: &Service,
    unit: &engine_units::Unit,
) -> Result<Value, ErrorRecord> {
    match framework_for(service, unit) {
        Ok(framework) => framework_snapshot(service, &framework).await,
        Err(failure) => Ok(
            json!({"identity":unit.spec.framework,"errors":[failure],"warnings":[],"host":{},"units":{}}),
        ),
    }
}

pub(in crate::service) async fn framework_host_status(
    service: &Service,
) -> Result<Value, ErrorRecord> {
    match load_framework(service, None) {
        Ok(framework) => framework_snapshot(service, &framework).await,
        Err(failure) => {
            Ok(json!({"identity":null,"errors":[failure],"warnings":[],"host":{},"units":{}}))
        }
    }
}

pub(super) async fn framework_snapshot(
    service: &Service,
    framework: &airship_engine::framework::Framework,
) -> Result<Value, ErrorRecord> {
    use airship_engine::framework::jobs::{self, Reply, Request};
    let cached = jobs::request(
        &service.writer,
        Request::Cached {
            framework: framework.identity.clone(),
            hook: "status.collect".into(),
            hook_id: "status".into(),
        },
    )
    .await
    .map_err(storage_error)?;
    let Reply::Cached {
        result,
        updated_at,
        failure,
        ..
    } = cached
    else {
        return Err(error("internal", "framework status cache unavailable"));
    };
    let mut errors = Vec::new();
    if let Some(failure) = failure {
        errors.push(json!({"hook":"status.collect","error":failure}));
    }
    for check in framework.document["ticks"]["checks"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(id) = check["id"].as_str() else {
            continue;
        };
        if let Reply::Cached {
            failure: Some(failure),
            ..
        } = jobs::request(
            &service.writer,
            Request::Cached {
                framework: framework.identity.clone(),
                hook: "tick.check".into(),
                hook_id: id.into(),
            },
        )
        .await
        .map_err(storage_error)?
        {
            errors.push(json!({"hook":"tick.check","check":id,"error":failure}));
        }
    }
    Ok(
        json!({"identity":framework.identity,"errors":errors,"warnings":framework.warnings,"updated_at":updated_at,"host":result["host"],"units":result["units"]}),
    )
}
