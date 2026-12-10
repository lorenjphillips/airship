use super::document::{self, Document};
use crate::{
    operations::{Authorization, RequestKey, hash, random_hex},
    paths::{OwnerLock, Paths},
    storage::{self, db, unsigned},
};
use airship_protocol::public::ErrorRecord;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Edit {
    pub key: String,
    pub value: Option<Value>,
    pub host: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum HostAction {
    Add,
    Set,
    Remove { force: bool },
    RemoveChecked,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Framework(crate::framework::publish::Publication),
    Edit(Edit),
    Batch(Vec<Edit>),
    Push {
        host: Option<String>,
    },
    Permissions {
        id: String,
        mode: String,
        confirmation: Option<String>,
        apply: Option<String>,
    },
    Host {
        action: HostAction,
        id: String,
        fields: serde_json::Map<String, Value>,
    },
}

pub struct Request {
    pub authorization: Authorization,
    pub generation: String,
    pub key: RequestKey,
    pub action: Action,
    pub dry_run: bool,
    #[cfg(test)]
    pub(crate) cutpoint: Option<Cutpoint>,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cutpoint {
    Intent,
    Published,
    ConfigPublished,
}

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS config_publications(operation TEXT PRIMARY KEY REFERENCES operations(id) ON DELETE CASCADE,before_hash TEXT NOT NULL,content TEXT NOT NULL,content_hash TEXT NOT NULL,phase TEXT NOT NULL CHECK(phase IN ('intent','applied')),write_config INTEGER NOT NULL);
CREATE UNIQUE INDEX IF NOT EXISTS config_publication_pending ON config_publications(phase) WHERE phase='intent';
CREATE TABLE IF NOT EXISTS config_host_publications(operation TEXT NOT NULL REFERENCES operations(id) ON DELETE CASCADE,host TEXT NOT NULL,before_hash TEXT NOT NULL,content TEXT NOT NULL,digest TEXT NOT NULL,local INTEGER NOT NULL,PRIMARY KEY(operation,host));
CREATE TABLE IF NOT EXISTS config_host_push(host TEXT PRIMARY KEY,digest TEXT NOT NULL,pushed_at INTEGER,stale INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS config_permission_intents(operation TEXT PRIMARY KEY REFERENCES operations(id),content TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS config_push_retry(host TEXT PRIMARY KEY,digest TEXT NOT NULL,next_attempt INTEGER NOT NULL,attempts INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS config_saved(singleton INTEGER PRIMARY KEY CHECK(singleton=1),revision INTEGER NOT NULL,content TEXT NOT NULL,digest TEXT NOT NULL);
";

pub(crate) fn bytes(request: &Request) -> storage::Result<usize> {
    let bytes = serde_json::to_vec(&request.action)?.len()
        + request.generation.len()
        + request.authorization.principal_key.len()
        + request.key.random.len();
    if bytes > 1024 * 1024 {
        return Err(storage::Error::InvalidRequest("payload"));
    }
    Ok(bytes)
}

pub(crate) fn source(path: &Path) -> storage::Result<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.nlink() != 1
        || metadata.len() > 1024 * 1024
    {
        return Err(storage::Error::InvalidRequest("config_file"));
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    let opened = file.metadata()?;
    if opened.dev() != metadata.dev() || opened.ino() != metadata.ino() {
        return Err(storage::Error::RevisionChanged);
    }
    let mut bytes = Vec::new();
    file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 1024 * 1024 {
        return Err(storage::Error::InvalidRequest("payload"));
    }
    Ok(Some(bytes))
}

pub(crate) fn source_hash(bytes: &Option<Vec<u8>>) -> String {
    bytes
        .as_ref()
        .map_or_else(|| "absent".into(), |bytes| hash(bytes))
}

fn publish(
    paths: &Paths,
    owner: &OwnerLock,
    operation: &str,
    before: &str,
    content: &str,
) -> storage::Result<()> {
    publish_file(paths, owner, "config.json", operation, before, content)
}

pub(crate) fn publish_file(
    paths: &Paths,
    owner: &OwnerLock,
    name: &str,
    operation: &str,
    before: &str,
    content: &str,
) -> storage::Result<()> {
    owner.validate()?;
    let path = paths.home().join(name);
    let current = source_hash(&source(&path)?);
    if current == hash(content.as_bytes()) {
        return Ok(());
    }
    if current != before {
        return Err(storage::Error::RevisionChanged);
    }
    let temporary = paths
        .home()
        .join(format!(".config-{operation}-{}", random_hex(8)?));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        owner.validate()?;
        if source_hash(&source(&path)?) != before {
            return Err(storage::Error::RevisionChanged);
        }
        fs::rename(&temporary, &path)?;
        fs::File::open(
            path.parent()
                .ok_or(storage::Error::InvalidRequest("publication path"))?,
        )?
        .sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

struct Prepared {
    before: String,
    content: String,
    write_config: bool,
    hosts: Vec<(String, String, String, String, bool)>,
    transitions: Vec<super::permissions::Transition>,
    migration: Option<(String, String)>,
}

fn prepare(
    paths: &Paths,
    action: &Action,
    now: u64,
    applied: &Value,
    dry_run: bool,
) -> Result<Prepared, ErrorRecord> {
    let before = source_hash(
        &source(&paths.home().join("config.json"))
            .map_err(|e| document::error("config_invalid", e.to_string()))?,
    );
    let mut document = Document::load(paths.home())?;
    if !document.controller {
        return Err(document::error(
            "not_controller",
            "configuration changes require the controller",
        ));
    }
    let mut migration = None;
    if matches!(
        action,
        Action::Host {
            action: HostAction::Add,
            ..
        }
    ) && document.raw["self"].as_str().unwrap_or("local") == "local"
    {
        let added = if let Action::Host { id, .. } = action {
            Some(id.as_str())
        } else {
            None
        };
        let next = crate::install::controller_target(paths.home(), added)?;
        if paths.home().join("identity").exists()
            && !crate::transport::rename::ready(paths.home(), &next).map_err(|_| {
                document::error("config_invalid", "controller rotation record unavailable")
            })?
            && !dry_run
        {
            return Err(document::error(
                "busy",
                "authenticated controller trust rotation is required before identity migration",
            ));
        }
        super::identity::rename_document(&mut document.raw, &next)?;
        migration = Some(("local".into(), next));
    }
    let (write_config, selected) = match action {
        Action::Framework(publication) => {
            if !["framework use", "framework new", "framework eject"]
                .contains(&publication.command.as_str())
            {
                return Err(document::error(
                    "bad_args",
                    "invalid framework publication operation",
                ));
            }
            if let Some(active) = &publication.select {
                crate::framework::publish::sync_directories(
                    paths.home(),
                    &crate::framework::publish::Sync {
                        active: active.clone(),
                        entries: publication.chain.clone(),
                    },
                )
                .map_err(|failure| document::error(&failure.code, failure.message))?;
            }
            for directory in &publication.directories {
                crate::framework::publish::validate_directory(directory)
                    .map_err(|failure| document::error(&failure.code, failure.message))?;
            }
            if let Some(name) = &publication.select {
                document.raw = document.changed("framework", Some(json!(name)), None)?;
            }
            (
                publication.select.is_some(),
                publication.host.as_deref().filter(|host| *host != "all"),
            )
        }
        Action::Edit(edit) => {
            if edit.host.as_ref().is_some_and(|host| {
                document.raw["hosts"].get(host).is_none()
                    && !(host == "local" && document.raw.get("hosts").is_none())
            }) {
                return Err(document::error("host_not_found", "unknown host overlay"));
            }
            document.raw = document.changed(&edit.key, edit.value.clone(), edit.host.as_deref())?;
            (true, edit.host.as_deref())
        }
        Action::Batch(edits) => {
            let first = edits.first().filter(|_| edits.len() <= 16).ok_or_else(|| {
                document::error(
                    "invalid_value",
                    "configuration batch requires 1 to 16 edits",
                )
            })?;
            if edits.iter().any(|edit| edit.host != first.host) {
                return Err(document::error(
                    "invalid_value",
                    "configuration batch must select one overlay",
                ));
            }
            let mut keys = std::collections::BTreeSet::new();
            for edit in edits {
                if !edit.key.starts_with("models.")
                    && !edit.key.starts_with("tiers.")
                    && !edit.key.starts_with("context.")
                {
                    return Err(document::error(
                        "invalid_value",
                        "configuration batch only accepts model, tier and context settings",
                    ));
                }
                if !keys.insert(&edit.key) {
                    return Err(document::error(
                        "invalid_value",
                        "duplicate configuration batch key",
                    ));
                }
                if edit.host.as_ref().is_some_and(|host| {
                    document.raw["hosts"].get(host).is_none()
                        && !(host == "local" && document.raw.get("hosts").is_none())
                }) {
                    return Err(document::error("host_not_found", "unknown host overlay"));
                }
                document.raw =
                    document.changed(&edit.key, edit.value.clone(), edit.host.as_deref())?;
            }
            (true, first.host.as_deref())
        }
        Action::Permissions {
            id,
            mode,
            confirmation,
            apply,
        } => {
            if document.raw["hosts"].get(id).is_none() {
                return Err(document::error("host_not_found", "unknown inventory host"));
            }
            let from = super::permissions::Mode::parse(
                applied["hosts"][id]["permissions"]["mode"]
                    .as_str()
                    .unwrap_or(
                        document.raw["hosts"][id]["permissions"]["mode"]
                            .as_str()
                            .unwrap_or("ask"),
                    ),
            )?;
            let to = super::permissions::Mode::parse(mode)?;
            super::permissions::Change {
                host: id,
                from,
                to,
                apply: apply.as_deref(),
                confirmation: confirmation.as_deref(),
                dry_run,
            }
            .external_plan(&[])?;
            document.raw["hosts"][id]["permissions"]["mode"] = json!(mode);
            (true, Some(id.as_str()))
        }
        Action::Push { host } => (false, host.as_deref().filter(|host| *host != "all")),
        Action::Host { action, id, fields } => {
            if !super::valid_id(id) || (id == "local" && matches!(action, HostAction::Add)) {
                return Err(document::error(
                    "invalid_value",
                    "invalid inventory host id",
                ));
            }
            if fields.keys().any(|key| {
                ![
                    "ssh",
                    "label",
                    "slots",
                    "heavy_slots",
                    "min_free_pct",
                    "min_disk_gb",
                    "tags",
                    "accepts",
                    "evacuate_target",
                    "extra_path",
                ]
                .contains(&key.as_str())
            }) {
                return Err(document::error("unknown_key", "unknown host option"));
            }
            let identity = document.raw["self"].as_str().unwrap_or("local").to_owned();
            let exists = document.raw["hosts"].get(id).is_some();
            match action {
                HostAction::Add if exists => {
                    return Err(document::error("already_exists", "host already exists"));
                }
                HostAction::Set | HostAction::Remove { .. } | HostAction::RemoveChecked
                    if !exists =>
                {
                    return Err(document::error("host_not_found", "unknown inventory host"));
                }
                HostAction::Remove { .. } | HostAction::RemoveChecked if id == &identity => {
                    return Err(document::error(
                        "invalid_value",
                        "cannot remove the controller",
                    ));
                }
                HostAction::Remove { force: false } => {
                    let mut failure = document::error(
                        "preflight_failed",
                        "host removal requires a successful remote live-unit check",
                    );
                    failure.details = json!({"host":id});
                    failure.hint = Some(format!(
                        "retry airship host rm {id} through the controller service; use airship host rm {id} --force only to forget the entry without stopping remote units"
                    ));
                    return Err(failure);
                }
                HostAction::Remove { .. } | HostAction::RemoveChecked => {
                    if let Some(hosts) = document.raw["hosts"].as_object_mut() {
                        hosts.remove(id);
                    }
                }
                HostAction::Add | HostAction::Set => {
                    if !exists {
                        document.raw["hosts"][id] = json!({});
                    }
                    let entry = document.raw["hosts"][id].as_object_mut().ok_or_else(|| {
                        document::error("config_invalid", "host entry must be an object")
                    })?;
                    entry.extend(fields.clone());
                    entry.retain(|k, v| {
                        k != "label" || v.as_str().is_none_or(|v| !v.trim().is_empty())
                    });
                }
            }
            document::validate(&document.raw)?;
            (true, None)
        }
    };
    let operator = std::env::var("USER").unwrap_or_default();
    let resolved = document.resolved(None, &operator, paths.home())?;
    let current_host = resolved["self"].as_str().unwrap_or("local");
    if selected.is_some_and(|host| resolved["hosts"].get(host).is_none()) {
        return Err(document::error("host_not_found", "unknown push host"));
    }
    let mut hosts = Vec::new();
    let mut transitions = Vec::new();
    let mut host_bytes = 0usize;
    for (id, _) in resolved["hosts"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, _)| selected.is_none_or(|host| host == id.as_str()))
    {
        if matches!(action, Action::Framework(publication) if publication.select.is_none()) {
            continue;
        }
        let local = id == current_host;
        let mut host_document = document.host_document(id, now, &operator, paths.home())?;
        if let Action::Framework(publication) = action
            && let Some(active) = &publication.select
        {
            host_document["framework_sync"] = json!(crate::framework::publish::Sync {
                active: active.clone(),
                entries: publication.chain.clone()
            });
        }
        let old_mode = super::permissions::Mode::parse(
            applied["hosts"][id]["permissions"]["mode"]
                .as_str()
                .unwrap_or("ask"),
        )?;
        let new_mode = super::permissions::Mode::parse(
            host_document["host"]["permissions"]["mode"]
                .as_str()
                .unwrap_or("ask"),
        )?;
        if old_mode != new_mode {
            let apply = match action {
                Action::Permissions { apply, .. } => apply.as_deref(),
                _ => None,
            }
            .unwrap_or(if new_mode < old_mode {
                "idle"
            } else {
                "next-restart"
            });
            transitions.push(super::permissions::Transition {
                host: id.clone(),
                from: old_mode,
                to: new_mode,
                apply: apply.into(),
                changed_by: if matches!(action, Action::Permissions { .. }) {
                    "operator (cli)"
                } else {
                    "file-edit"
                }
                .into(),
            });
        }
        let previous = if local {
            source_hash(
                &source(&paths.home().join("host.json"))
                    .map_err(|e| document::error("config_invalid", e.to_string()))?,
            )
        } else {
            "absent".into()
        };
        let serialized = serde_json::to_string_pretty(&host_document)
            .map_err(|error| document::error("internal", error.to_string()))?;
        host_bytes = host_bytes.saturating_add(serialized.len());
        if host_bytes > 4 * 1024 * 1024 {
            return Err(document::error(
                "store_busy",
                "host publication exceeds the writer batch budget",
            ));
        }
        hosts.push((
            id.clone(),
            previous,
            serialized,
            host_document["digest"].as_str().unwrap_or_default().into(),
            local,
        ));
    }
    let mut content = serde_json::to_string_pretty(&document.raw)
        .map_err(|e| document::error("internal", e.to_string()))?;
    content.push('\n');
    if content.len() > 1024 * 1024 {
        return Err(document::error(
            "invalid_value",
            "configuration exceeds the size limit",
        ));
    }
    if source_hash(
        &source(&paths.home().join("config.json"))
            .map_err(|e| document::error("config_invalid", e.to_string()))?,
    ) != before
    {
        return Err(document::error(
            "store_busy",
            "configuration changed while preparing publication",
        ));
    }
    Ok(Prepared {
        before,
        content,
        write_config,
        hosts,
        transitions,
        migration,
    })
}

pub(crate) fn apply(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    request: Request,
    now: u64,
) -> storage::Result<Result<Value, ErrorRecord>> {
    owner.validate()?;
    if let Action::Edit(edit) = &request.action
        && (edit.key == "providers"
            || edit.key.starts_with("providers.")
            || edit.key.contains(".providers."))
        && !matches!(
            request.authorization.inspect,
            crate::operations::InspectionScope::Operator
                | crate::operations::InspectionScope::External
        )
    {
        return Err(storage::Error::Refused);
    }
    let payload = serde_json::to_string(&request.action)?;
    let command = match &request.action {
        Action::Framework(publication) => publication.command.as_str(),
        Action::Edit(edit) if edit.value.is_some() => "config set",
        Action::Edit(_) => "config unset",
        Action::Batch(_) => "config set",
        Action::Push { .. } => "config push",
        Action::Permissions { .. } => "host set",
        Action::Host { action, .. } => match action {
            HostAction::Add => "host add",
            HostAction::Set => "host set",
            HostAction::Remove { .. } | HostAction::RemoveChecked => "host rm",
        },
    };
    let payload_hash = if let Action::Framework(publication) = &request.action {
        hash(serde_json::to_string(&publication.input)?.as_bytes())
    } else {
        hash(payload.as_bytes())
    };
    let existing: Option<(String,String,String,Option<String>)> = connection.query_row("SELECT id,principal_key,payload_hash,result FROM operations WHERE generation=?1 AND request_key=?2", params![request.generation,request.key.random], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?;
    if existing.is_none()
        && let Action::Edit(edit) = &request.action
        && let Some(id) = edit.key.strip_prefix("providers.")
        && edit.value.is_none()
    {
        let in_use: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM units WHERE closed IS NULL AND (json_extract(spec,'$.launch.provider.id')=?1 OR json_extract(spec,'$.launch.provider')=?1)) OR EXISTS(SELECT 1 FROM runner_steps AS steps JOIN units ON units.id=steps.unit WHERE units.closed IS NULL AND steps.unfinished=1 AND json_extract(steps.payload,'$.provider')=?1 AND steps.revision=(SELECT max(revision) FROM runner_steps WHERE unit=steps.unit AND key=steps.key))",
            [id], |row| row.get(0))?;
        if in_use {
            return Ok(Err(document::error(
                "provider_in_use",
                "provider is used by a managed unit",
            )));
        }
    }
    if matches!(
        &request.action,
        Action::Permissions { .. } | Action::Framework(_)
    ) && !matches!(
        request.authorization.inspect,
        crate::operations::InspectionScope::External
    ) {
        return Err(storage::Error::Refused);
    }
    let prepared = if existing.is_none() {
        let applied: Option<String> = connection
            .query_row(
                "SELECT content FROM config_saved WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let applied: Value = applied
            .map(|content| serde_json::from_str(&content))
            .transpose()?
            .unwrap_or(Value::Null);
        match prepare(paths, &request.action, now, &applied, request.dry_run) {
            Ok(prepared) => Some(prepared),
            Err(error) => return Ok(Err(error)),
        }
    } else {
        None
    };
    if prepared
        .as_ref()
        .is_some_and(|p| !p.transitions.is_empty() || p.migration.is_some())
        && matches!(
            crate::moves::store::apply(connection, crate::moves::Request::Active, now)?,
            crate::moves::Reply::Active(true)
        )
    {
        return Ok(Err(document::error(
            "move_in_progress",
            "resolve active moves before changing host permissions",
        )));
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (generation, policy, current_host): (String, u64, String) = transaction.query_row(
        "SELECT generation,policy_revision,host_identity FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?, row.get(2)?)),
    )?;
    if generation != request.generation {
        return Err(storage::Error::IdempotencyConflict("generation"));
    }
    if request.authorization.policy_revision != policy {
        return Err(storage::Error::RevisionChanged);
    }
    if matches!(
        request.authorization.inspect,
        crate::operations::InspectionScope::Unverified
    ) {
        return Err(storage::Error::Refused);
    }
    let operation = if let Some((operation, principal, saved_hash, result)) = existing {
        if principal != request.authorization.principal_key || saved_hash != payload_hash {
            return Err(storage::Error::IdempotencyConflict("payload_or_principal"));
        }
        if let Some(result) = result {
            let receipt: Value = serde_json::from_str(&result)?;
            return Ok(serde_json::from_value(receipt["result"].clone())?);
        }
        if request.dry_run {
            return Ok(Ok(json!({"dry_run":true,"pending":true})));
        }
        operation
    } else {
        request.key.validate(now)?;
        let operations: u64 =
            transaction.query_row("SELECT count(*) FROM operations", [], |row| {
                unsigned(row, 0)
            })?;
        if operations >= 180000 {
            return Err(storage::Error::StoreBusy);
        }
        let pending: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM config_publications WHERE phase='intent')",
            [],
            |row| row.get(0),
        )?;
        if pending {
            return Err(storage::Error::StoreBusy);
        }
        let mut prepared = prepared.ok_or(storage::Error::RevisionChanged)?;
        if (!prepared.transitions.is_empty() || prepared.migration.is_some())
            && !matches!(
                request.authorization.inspect,
                crate::operations::InspectionScope::External
            )
        {
            return Err(storage::Error::Refused);
        }
        let raw: Value = serde_json::from_str(&prepared.content)?;
        if raw["self"].as_str().unwrap_or("local") != current_host && prepared.migration.is_none() {
            return Ok(Err(document::error(
                "invalid_value",
                "controller identity changes require init migration",
            )));
        }
        if request.dry_run {
            return Ok(Ok(
                json!({"dry_run":true,"config":raw,"hosts":prepared.hosts.iter().map(|host| &host.0).collect::<Vec<_>>(),"permissions":prepared.transitions}),
            ));
        }
        let source_revision: u64 = transaction.query_row(
            "SELECT COALESCE((SELECT revision FROM config_saved WHERE singleton=1),0)+1",
            [],
            |r| unsigned(r, 0),
        )?;
        let operation = format!("op-{}", random_hex(16)?);
        for (id, _, body, _, local) in &mut prepared.hosts {
            if !*local {
                let mut raw: Value = serde_json::from_str(body)?;
                raw["publication"] = json!({"generation":generation,"revision":source_revision,"operation":operation,"permission":prepared.transitions.iter().find(|change| change.host==*id)});
                *body = serde_json::to_string_pretty(&raw)?;
            }
        }
        transaction.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'publishing','unknown',1,?9,?9,?10)", params![generation,operation,request.key.random,db(request.key.issued_at)?,request.authorization.principal_key,payload_hash,payload,command,db(now)?,db(policy)?])?;
        if let Some((old, new)) = &prepared.migration {
            transaction.execute(
                "INSERT INTO config_identity_intents VALUES(?1,?2,?3)",
                params![operation, old, new],
            )?;
        }
        for change in &prepared.transitions {
            let _ = super::permissions::units(&transaction, &change.host)?;
            let pending: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM runtime_pending_policy WHERE json_extract(payload,'$.applied')=0 AND (json_extract(payload,'$.operation') IS NOT NULL OR json_extract(payload,'$.apply')<>?1))", [&change.apply], |r| r.get(0))?;
            if pending {
                return Err(storage::Error::StoreBusy);
            }
        }
        transaction.execute(
            "INSERT INTO config_permission_intents VALUES(?1,?2)",
            params![operation, serde_json::to_string(&prepared.transitions)?],
        )?;
        transaction.execute(
            "INSERT INTO config_publications VALUES(?1,?2,?3,?4,'intent',?5)",
            params![
                operation,
                prepared.before,
                prepared.content,
                hash(prepared.content.as_bytes()),
                prepared.write_config
            ],
        )?;
        for (id, before, content, digest, local) in prepared.hosts {
            transaction.execute(
                "UPDATE config_host_publications SET content='' WHERE host=?1 AND digest<>?2",
                params![id, digest],
            )?;
            transaction.execute(
                "INSERT INTO config_host_publications VALUES(?1,?2,?3,?4,?5,?6)",
                params![operation, id, before, content, digest, local],
            )?;
            transaction.execute("INSERT INTO config_host_push(host,digest,stale) VALUES(?1,?2,1) ON CONFLICT(host) DO UPDATE SET digest=excluded.digest,stale=1", params![id,digest])?;
        }
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'config.publication_intent',?1,1,'public',?2,?3)", params![operation,"{}",db(now)?])?;
        operation
    };
    transaction.commit()?;
    let (before, content, write_config): (String, String, bool) = connection.query_row("SELECT before_hash,content,write_config FROM config_publications WHERE operation=?1 AND phase='intent'", [&operation], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
    #[cfg(test)]
    if request.cutpoint == Some(Cutpoint::Intent) {
        return Err(storage::Error::Closed);
    }
    if let Action::Framework(publication) = &request.action {
        crate::framework::publish::publish(paths, owner, &operation, &publication.directories)?;
        if let Some(active) = &publication.select {
            let sync = crate::framework::publish::Sync {
                active: active.clone(),
                entries: publication.chain.clone(),
            };
            let directories = crate::framework::publish::sync_directories(paths.home(), &sync)
                .map_err(|_| storage::Error::InvalidRequest("framework sync"))?;
            crate::framework::publish::publish(
                paths,
                owner,
                &format!("{operation}-sync"),
                &directories,
            )?;
        }
    }
    if write_config {
        publish(paths, owner, &operation, &before, &content)?;
    }
    #[cfg(test)]
    if request.cutpoint == Some(Cutpoint::ConfigPublished) {
        return Err(storage::Error::Closed);
    }
    let hosts = connection.prepare("SELECT host,before_hash,content,digest,local FROM config_host_publications WHERE operation=?1 ORDER BY host")?.query_map([&operation], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?,row.get::<_,bool>(4)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for (_, before, content, _, local) in &hosts {
        if *local {
            publish_file(paths, owner, "host.json", &operation, before, content)?;
        }
    }
    #[cfg(test)]
    if request.cutpoint == Some(Cutpoint::Published) {
        return Err(storage::Error::Closed);
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let revision: u64 = transaction.query_row(
        "SELECT COALESCE((SELECT revision FROM config_saved WHERE singleton=1),0)+1",
        [],
        |row| unsigned(row, 0),
    )?;
    let stale = hosts
        .iter()
        .filter(|host| !host.4)
        .map(|host| host.0.clone())
        .collect::<Vec<_>>();
    let pushed = hosts
        .iter()
        .filter(|host| host.4)
        .map(|host| host.0.clone())
        .collect::<Vec<_>>();
    let migration: Option<(String, String)> = transaction
        .query_row(
            "SELECT old_host,new_host FROM config_identity_intents WHERE operation=?1",
            [&operation],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let mut data = match &request.action {
        Action::Framework(publication) => publication.result.clone(),
        Action::Edit(edit) => json!({"key":edit.key,"value":edit.value}),
        Action::Batch(edits) => json!({"edits":edits}),
        Action::Push { .. } => json!({}),
        Action::Host { id, .. } | Action::Permissions { id, .. } => json!({"id":id}),
    };
    data["revision"] = json!(revision);
    if let Some((old, new)) = &migration {
        data["controller_renamed"] = json!([old, new]);
    }
    data["pushed"] = json!(pushed);
    data["stale"] = json!(stale);
    let result: Result<Value, ErrorRecord> = if stale.is_empty() {
        Ok(data)
    } else {
        let mut error = document::error(
            "partial",
            "configuration saved; remote host publication is pending",
        );
        error.details = data;
        Err(error)
    };
    for (id, _, _, _, local) in &hosts {
        if *local {
            transaction.execute(
                "UPDATE config_host_push SET stale=0,pushed_at=?2 WHERE host=?1",
                params![id, db(now)?],
            )?;
        }
    }
    if let Action::Host {
        action: HostAction::Remove { .. } | HostAction::RemoveChecked,
        id,
        ..
    } = &request.action
    {
        transaction.execute("DELETE FROM config_host_push WHERE host=?1", [id])?;
    }
    if let Some((old, new)) = &migration {
        super::identity::apply(&transaction, old, new, now)?;
    }
    let permission_intents: Option<String> = transaction
        .query_row(
            "SELECT content FROM config_permission_intents WHERE operation=?1",
            [&operation],
            |r| r.get(0),
        )
        .optional()?;
    for change in serde_json::from_str::<Vec<super::permissions::Transition>>(
        permission_intents.as_deref().unwrap_or("[]"),
    )? {
        super::permissions::record(
            &transaction,
            &change,
            &request.authorization,
            &request.generation,
            &operation,
            command,
            now,
        )?;
    }
    if matches!(&request.action, Action::Framework(_)) {
        transaction.execute(
            "UPDATE meta SET policy_revision=policy_revision+1 WHERE singleton=1",
            [],
        )?;
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'framework.published','framework',?2,'public',?3,?4)", params![operation,db(revision)?,data_for_framework(&request.action)?,db(now)?])?;
    }
    transaction.execute("INSERT INTO config_saved VALUES(1,?1,?2,?3) ON CONFLICT(singleton) DO UPDATE SET revision=excluded.revision,content=excluded.content,digest=excluded.digest", params![db(revision)?,content,hash(content.as_bytes())])?;
    transaction.execute(
        "UPDATE config_publications SET phase='applied',content='' WHERE operation=?1",
        [&operation],
    )?;
    transaction.execute(
        "UPDATE config_host_publications SET content='' WHERE operation=?1 AND local=1",
        [&operation],
    )?;
    transaction.execute("UPDATE operations SET phase='succeeded',outcome='succeeded',revision=2,result=?2,updated_at=?3 WHERE id=?1", params![operation,serde_json::to_string(&json!({"command":command,"result":result}))?,db(now)?])?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'config.saved','config',?2,'public','{}',?3)", params![operation,db(revision)?,db(now)?])?;
    transaction.commit()?;
    Ok(result)
}

pub(crate) fn recover(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    now: u64,
) -> storage::Result<()> {
    let rows = connection.prepare("SELECT o.generation,o.request_key,o.issued_at,o.principal_key,o.policy_revision,o.payload FROM operations o JOIN config_publications p ON p.operation=o.id WHERE p.phase='intent' ORDER BY o.created_at,o.id LIMIT 2")?
        .query_map([], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,unsigned(row,2)?,row.get::<_,String>(3)?,unsigned(row,4)?,row.get::<_,String>(5)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (generation, random, issued_at, principal_key, policy_revision, payload) in rows {
        let request = Request {
            authorization: Authorization {
                principal_key,
                asker_key: "recovery".into(),
                policy_revision,
                inspect: crate::operations::InspectionScope::External,
            },
            generation,
            key: RequestKey { random, issued_at },
            action: serde_json::from_str(&payload)?,
            dry_run: false,
            #[cfg(test)]
            cutpoint: None,
        };
        match apply(connection, paths, owner, request, now) {
            Ok(_) | Err(storage::Error::RevisionChanged) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

fn data_for_framework(action: &Action) -> storage::Result<String> {
    match action {
        Action::Framework(publication) => Ok(serde_json::to_string(&publication.result)?),
        _ => Ok("{}".into()),
    }
}
