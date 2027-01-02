use super::*;
use std::collections::{BTreeSet, HashMap};

const FOLLOWED: usize = 64;
const FOLLOW: u64 = 3600;

pub(in crate::service) async fn followed(
    service: &Service,
    known: &Value,
    at: u64,
) -> Result<Vec<Value>, ErrorRecord> {
    let ids = known
        .as_object()
        .into_iter()
        .flat_map(|rows| rows.values())
        .map(|row| &row["data"])
        .filter(|data| data["pr"]["state"] == "OPEN")
        .filter_map(|data| data["unit_id"].as_str().map(String::from))
        .collect();
    let query = units::Selection::Branches {
        since: at.saturating_sub(FOLLOW),
        known: ids,
        limit: FOLLOWED as u32,
    };
    let units = units::select(service, query).await?;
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
    Ok(open
        .chain(closed)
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
        .collect())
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
    let known = framework_snapshot(service, &framework).await?;
    let units = followed(service, &known["units"], now()).await?;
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
    for unit in units::select(service, units::Selection::Aliases).await? {
        let saved = state(service, &unit.id).await?;
        for (alias, launch) in &saved.alias_launches {
            let Some(root) = units::launch_record(service, &unit.id, launch)
                .await?
                .launch
                .and_then(|launch| launch.root)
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
    let checks = framework.ticks.iter().map(|tick| tick.id.clone()).collect();
    read_snapshot(service, &framework.identity, checks, &framework.warnings).await
}

async fn read_snapshot(
    service: &Service,
    identity: &str,
    checks: Vec<String>,
    warnings: &[airship_protocol::public::Warning],
) -> Result<Value, ErrorRecord> {
    use airship_engine::framework::jobs::{self, Reply, Request};
    #[cfg(test)]
    let _ =
        crate::service::status_tests::FRAMEWORK_READS.try_with(|count| count.set(count.get() + 1));
    let cached = jobs::request(
        &service.writer,
        Request::CachedStatus {
            framework: identity.into(),
            checks,
        },
    )
    .await
    .map_err(storage_error)?;
    let Reply::CachedStatus {
        result,
        updated_at,
        failure,
        check_failures,
    } = cached
    else {
        return Err(error("internal", "framework status cache unavailable"));
    };
    let mut errors = Vec::new();
    if let Some(failure) = failure {
        errors.push(json!({"hook":"status.collect","error":failure}));
    }
    for (id, failure) in check_failures {
        errors.push(json!({"hook":"tick.check","check":id,"error":failure}));
    }
    Ok(
        json!({"identity":identity,"errors":errors,"warnings":warnings,"updated_at":updated_at,"host":result["host"],"units":result["units"]}),
    )
}

struct UnitGroup {
    identity: String,
    checks: Vec<String>,
    rows: Vec<(usize, String)>,
}

#[derive(Default)]
pub(in crate::service) struct FrameworkRows {
    names: HashMap<String, Option<usize>>,
    identities: HashMap<String, usize>,
    groups: Vec<UnitGroup>,
}

impl FrameworkRows {
    pub(in crate::service) fn add(
        &mut self,
        service: &Service,
        host: &Value,
        unit: &engine_units::Unit,
        index: usize,
    ) {
        let name = unit.spec.framework.split('@').next().unwrap_or_default();
        let group = self.names.entry(name.into()).or_insert_with(|| {
            let (identity, checks) = if let Some(identity) = host["identity"].as_str()
                && service
                    .units
                    .as_ref()
                    .is_some_and(|context| name == context.framework)
            {
                (identity.to_owned(), Vec::new())
            } else {
                let framework = framework_for(service, unit).ok()?;
                (
                    framework.identity,
                    framework.ticks.into_iter().map(|tick| tick.id).collect(),
                )
            };
            Some(*self.identities.entry(identity.clone()).or_insert_with(|| {
                self.groups.push(UnitGroup {
                    identity,
                    checks,
                    rows: Vec::new(),
                });
                self.groups.len() - 1
            }))
        });
        if let Some(group) = group {
            self.groups[*group].rows.push((index, unit.name.clone()));
        }
    }

    pub(in crate::service) async fn apply(
        self,
        service: &Service,
        host: &Value,
        values: &mut [Value],
    ) -> Result<(), ErrorRecord> {
        for group in self.groups {
            let other;
            let snapshot = if host["identity"] == group.identity {
                host
            } else {
                other = read_snapshot(service, &group.identity, group.checks, &[]).await?;
                &other
            };
            for (index, name) in group.rows {
                values[index]["framework"] = snapshot["units"][name].clone();
            }
        }
        Ok(())
    }
}
