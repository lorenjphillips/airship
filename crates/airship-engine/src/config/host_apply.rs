use super::{
    document::{self, Document},
    permissions::{self, Mode, Transition},
};
use crate::{
    operations::{Authorization, InspectionScope, RequestKey, hash, random_hex},
    paths::{OwnerLock, Paths},
    storage::{self, db, unsigned},
};
use airship_protocol::public::ErrorRecord;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};

pub struct Request {
    pub authorization: Authorization,
    pub generation: String,
    pub source: String,
    pub source_generation: String,
    pub key: RequestKey,
    pub body: String,
    pub dry_run: bool,
}
impl Request {
    pub(crate) fn bytes(&self) -> storage::Result<usize> {
        if self.body.len() > 1024 * 1024 {
            return Err(storage::Error::FieldTooLong("host document"));
        }
        Ok(self.body.len() + 4096)
    }
}
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS host_apply_intents(operation TEXT PRIMARY KEY,source TEXT NOT NULL,source_generation TEXT NOT NULL,source_revision INTEGER NOT NULL,before_hash TEXT NOT NULL,content TEXT NOT NULL,digest TEXT NOT NULL,permission TEXT NOT NULL,phase TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS host_applied(source TEXT PRIMARY KEY,generation TEXT NOT NULL,revision INTEGER NOT NULL,digest TEXT NOT NULL);
";

fn validate(
    paths: &Paths,
    host: &str,
    request: &Request,
) -> Result<(Value, u64, Option<Transition>), ErrorRecord> {
    let document = Document::load(paths.home())?;
    if document.controller {
        return Err(document::error(
            "not_controller",
            "host apply requires an enrolled worker document",
        ));
    }
    let raw: Value = serde_json::from_str(&request.body)
        .map_err(|e| document::error("config_invalid", e.to_string()))?;
    if raw["schema"] != "airship/host/v1"
        || raw["self"] != host
        || raw["controller"] != request.source
        || document::read(&document.path)?["controller"] != request.source
    {
        return Err(document::error(
            "delegation_invalid",
            "host document does not match the enrolled controller and target",
        ));
    }
    if let Some(sync) = raw.get("framework_sync") {
        let sync: crate::framework::publish::Sync = serde_json::from_value(sync.clone())
            .map_err(|e| document::error("framework_invalid", e.to_string()))?;
        crate::framework::publish::sync_directories(paths.home(), &sync)
            .map_err(|e| document::error(&e.code, e.message))?;
        if raw["settings"]["framework"] != sync.active {
            return Err(document::error(
                "framework_invalid",
                "synchronized framework selection mismatch",
            ));
        }
    }
    let version = raw["airship_version"]
        .as_str()
        .unwrap_or_default()
        .split('.')
        .next()
        .unwrap_or_default();
    if version
        != airship_protocol::VERSION
            .split('.')
            .next()
            .unwrap_or_default()
    {
        return Err(document::error(
            "version_skew",
            "host document requires a compatible major version",
        ));
    }
    if raw["digest"]
        != document::digest(
            &json!({"host":raw["host"],"inventory":raw["inventory"],"settings":raw["settings"]}),
        )?
    {
        return Err(document::error(
            "config_invalid",
            "host document digest mismatch",
        ));
    }
    if raw["publication"]["generation"] != request.source_generation {
        return Err(document::error(
            "delegation_invalid",
            "publication generation does not match the authenticated source",
        ));
    }
    let revision = raw["publication"]["revision"]
        .as_u64()
        .filter(|r| *r > 0)
        .ok_or_else(|| document::error("config_invalid", "publication revision is required"))?;
    let mut resolved = raw["settings"].clone();
    if !resolved.is_object() || !raw["inventory"].is_object() || !raw["host"].is_object() {
        return Err(document::error(
            "config_invalid",
            "invalid worker document sections",
        ));
    }
    resolved["self"] = json!(host);
    resolved["hosts"] = raw["inventory"].clone();
    if let Some(hosts) = resolved["hosts"].as_object_mut() {
        for entry in hosts.values_mut() {
            if let Some(entry) = entry.as_object_mut() {
                if let Some(mode) = entry.remove("permission_mode") {
                    entry.insert("permissions".into(), json!({"mode":mode}));
                }
            }
        }
    }
    resolved["hosts"][host] = raw["host"].clone();
    document::validate(&resolved)?;
    let from = Mode::parse(
        document.raw["hosts"][host]["permissions"]["mode"]
            .as_str()
            .unwrap_or("ask"),
    )?;
    let to = Mode::parse(raw["host"]["permissions"]["mode"].as_str().unwrap_or("ask"))?;
    let transition = if from == to {
        None
    } else {
        let apply = raw["publication"]["permission"]["apply"]
            .as_str()
            .unwrap_or(if to < from { "idle" } else { "next-restart" });
        if !["idle", "now", "next-restart"].contains(&apply) {
            return Err(document::error(
                "invalid_value",
                "invalid host permission apply mode",
            ));
        }
        let changed_by = raw["publication"]["permission"]["changed_by"]
            .as_str()
            .filter(|s| ["operator (cli)", "operator (app)", "file-edit"].contains(s))
            .unwrap_or("file-edit");
        Some(Transition {
            host: host.into(),
            from,
            to,
            apply: apply.into(),
            changed_by: changed_by.into(),
        })
    };
    Ok((raw, revision, transition))
}

pub(crate) fn apply(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    request: Request,
    now: u64,
) -> storage::Result<Result<Value, ErrorRecord>> {
    owner.validate()?;
    if !matches!(request.authorization.inspect, InspectionScope::External) {
        return Err(storage::Error::Refused);
    }
    let (host, generation, policy): (String, String, u64) = connection.query_row(
        "SELECT host_identity,generation,policy_revision FROM meta WHERE singleton=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, unsigned(r, 2)?)),
    )?;
    if generation != request.generation || policy != request.authorization.policy_revision {
        return Err(storage::Error::RevisionChanged);
    }
    let digest = hash(request.body.as_bytes());
    let existing: Option<(String,String,String,Option<String>)> = connection.query_row("SELECT id,principal_key,payload_hash,result FROM operations WHERE generation=?1 AND request_key=?2",params![generation,request.key.random],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
    let operation = if let Some((operation, principal, previous, result)) = existing {
        if principal != request.authorization.principal_key || previous != digest {
            return Err(storage::Error::IdempotencyConflict("payload_or_principal"));
        }
        if let Some(result) = result {
            let saved: Value = serde_json::from_str(&result)?;
            return Ok(Ok(saved["result"].clone()));
        }
        operation
    } else {
        request.key.validate(now)?;
        let (raw, revision, permission) = match validate(paths, &host, &request) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
        let prior: Option<(String, u64, String)> = connection
            .query_row(
                "SELECT generation,revision,digest FROM host_applied WHERE source=?1",
                [&request.source],
                |r| Ok((r.get(0)?, unsigned(r, 1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((source_generation, previous, previous_digest)) = prior {
            if source_generation == request.source_generation && revision <= previous {
                if raw["digest"] == previous_digest {
                    return Ok(Ok(
                        json!({"host":host,"digest":previous_digest,"unchanged":true}),
                    ));
                }
                return Ok(Err(document::error(
                    "invalid_value",
                    "stale host publication refused",
                )));
            }
        }
        if permission.is_some()
            && matches!(
                crate::moves::store::apply(connection, crate::moves::Request::Active, now)?,
                crate::moves::Reply::Active(true)
            )
        {
            return Ok(Err(document::error(
                "move_in_progress",
                "resolve active moves before permission application",
            )));
        }
        if let Some(change) = &permission {
            let busy: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM runtime_pending_policy WHERE json_extract(payload,'$.applied')=0 AND (json_extract(payload,'$.operation') IS NOT NULL OR json_extract(payload,'$.apply')<>?1))", [&change.apply], |r| r.get(0))?;
            if busy {
                return Err(storage::Error::StoreBusy);
            }
        }
        if request.dry_run {
            return Ok(Ok(
                json!({"dry_run":true,"host":host,"digest":raw["digest"]}),
            ));
        }
        let before =
            super::write::source_hash(&super::write::source(&paths.home().join("host.json"))?);
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pending: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM host_apply_intents WHERE phase='intent')",
            [],
            |r| r.get(0),
        )?;
        if pending {
            return Err(storage::Error::StoreBusy);
        }
        let operation = format!("op-{}", random_hex(16)?);
        transaction.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES(?1,?2,?3,?4,?5,?6,?7,'_host apply','publishing','unknown',1,?8,?8,?9)",params![generation,operation,request.key.random,db(request.key.issued_at)?,request.authorization.principal_key,digest,request.body,db(now)?,db(policy)?])?;
        transaction.execute(
            "INSERT INTO host_apply_intents VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'intent')",
            params![
                operation,
                request.source,
                request.source_generation,
                db(revision)?,
                before,
                serde_json::to_string_pretty(&raw)?,
                raw["digest"].as_str().unwrap_or_default(),
                serde_json::to_string(&permission)?
            ],
        )?;
        transaction.commit()?;
        operation
    };
    finish(
        connection,
        paths,
        owner,
        &operation,
        &request.authorization,
        now,
    )
    .map(Ok)
}

fn finish(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    operation: &str,
    authorization: &Authorization,
    now: u64,
) -> storage::Result<Value> {
    let (source,source_generation,revision,before,content,digest,permission):(String,String,u64,String,String,String,String)=connection.query_row("SELECT source,source_generation,source_revision,before_hash,content,digest,permission FROM host_apply_intents WHERE operation=?1 AND phase='intent'",[operation],|r|Ok((r.get(0)?,r.get(1)?,unsigned(r,2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?)))?;
    let raw: Value = serde_json::from_str(&content)?;
    if let Some(sync) = raw.get("framework_sync") {
        let sync: crate::framework::publish::Sync = serde_json::from_value(sync.clone())?;
        crate::framework::publish::publish_sync(paths, owner, operation, &sync)?;
    }
    super::write::publish_file(paths, owner, "host.json", operation, &before, &content)?;
    let permission: Option<Transition> = serde_json::from_str(&permission)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let generation: String =
        transaction.query_row("SELECT generation FROM meta WHERE singleton=1", [], |r| {
            r.get(0)
        })?;
    if let Some(change) = permission {
        permissions::record(
            &transaction,
            &change,
            authorization,
            &generation,
            operation,
            "_host apply",
            now,
        )?;
    }
    if raw.get("framework_sync").is_some() {
        transaction.execute(
            "UPDATE meta SET policy_revision=policy_revision+1 WHERE singleton=1",
            [],
        )?;
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'framework.synced','framework',?2,'public','{}',?3)",params![operation,db(revision)?,db(now)?])?;
    }
    transaction.execute("INSERT INTO host_applied VALUES(?1,?2,?3,?4) ON CONFLICT(source) DO UPDATE SET generation=excluded.generation,revision=excluded.revision,digest=excluded.digest",params![source,source_generation,db(revision)?,digest])?;
    let result =
        json!({"host":raw["self"],"digest":digest,"revision":revision,"operation_id":operation});
    transaction.execute(
        "UPDATE host_apply_intents SET phase='applied',content='' WHERE operation=?1",
        [operation],
    )?;
    transaction.execute("UPDATE operations SET phase='succeeded',outcome='confirmed',revision=2,result=?2,updated_at=?3 WHERE id=?1",params![operation,json!({"command":"_host apply","result":result}).to_string(),db(now)?])?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'config.host_applied',?2,?3,'public',?4,?5)",params![operation,source,db(revision)?,json!({"digest":digest}).to_string(),db(now)?])?;
    transaction.commit()?;
    Ok(result)
}

pub(crate) fn recover(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    now: u64,
) -> storage::Result<()> {
    let rows=connection.prepare("SELECT h.operation,o.principal_key,o.policy_revision FROM host_apply_intents h JOIN operations o ON o.id=h.operation WHERE h.phase='intent' ORDER BY o.created_at LIMIT 2")?.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,unsigned(r,2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for (operation, principal, policy) in rows {
        finish(
            connection,
            paths,
            owner,
            &operation,
            &Authorization {
                principal_key: principal,
                asker_key: "recovery".into(),
                policy_revision: policy,
                inspect: InspectionScope::External,
            },
            now,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        decisions::DecisionLimits,
        storage::{DbReply, DbRequest, SystemClock, Writer},
    };
    use std::{fs, os::unix::fs::MetadataExt, sync::Arc};
    #[test]
    fn worker_apply_verifies_source_digest_revision_and_records_permissions()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("airship-host-apply-{}", random_hex(16)?));
        fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let paths = Paths::resolve(&root.join("worker"), fs::metadata(&root)?.uid())?;
            let source = Document {
                raw: json!({"self":"box-a","hosts":{"box-a":{},"box-b":{}}}),
                path: root.join("source.json"),
                controller: true,
                warnings: Vec::new(),
            };
            let mut document = source
                .host_document("box-b", 1000, "", paths.home())
                .map_err(|e| e.message)?;
            fs::write(
                paths.home().join("host.json"),
                serde_json::to_vec(&document)?,
            )?;
            let writer = Writer::open(
                paths.clone(),
                "box-b".into(),
                Arc::new(SystemClock),
                DecisionLimits::default(),
            )?;
            let DbReply::Status(status) = writer.submit_blocking(DbRequest::ReadStatus)? else {
                return Err("status reply".into());
            };
            document["host"]["permissions"]["mode"] = json!("auto");
            document["digest"]=json!(document::digest(&json!({"host":document["host"],"inventory":document["inventory"],"settings":document["settings"]})).map_err(|e|e.message)?);
            document["publication"] = json!({"generation":"source-generation","revision":2,"permission":{"apply":"idle","changed_by":"operator (cli)"}});
            let make = |body: &Value| -> storage::Result<Request> {
                Ok(Request {
                    authorization: Authorization {
                        principal_key: "external:box-a:fixture".into(),
                        asker_key: "fixture".into(),
                        policy_revision: 0,
                        inspect: InspectionScope::External,
                    },
                    generation: status.cursor.generation.clone(),
                    source: "box-a".into(),
                    source_generation: "source-generation".into(),
                    key: RequestKey::generate(crate::storage::Clock::now(&SystemClock))?,
                    body: body.to_string(),
                    dry_run: false,
                })
            };
            let request = make(&document)?;
            let mut wrong = make(&document)?;
            wrong.source = "box-c".into();
            let DbReply::HostApplied(result) =
                writer.submit_blocking(DbRequest::HostApply(wrong))?
            else {
                return Err("apply reply".into());
            };
            assert_eq!(
                result.err().map(|e| e.code),
                Some("delegation_invalid".into())
            );
            let DbReply::HostApplied(result) =
                writer.submit_blocking(DbRequest::HostApply(request))?
            else {
                return Err("apply reply".into());
            };
            assert!(result.is_ok());
            let DbReply::HostApplied(result) =
                writer.submit_blocking(DbRequest::HostApply(make(&document)?))?
            else {
                return Err("apply reply".into());
            };
            assert_eq!(result.map_err(|e| e.message)?["unchanged"], true);
            let mut older = document.clone();
            older["publication"]["revision"] = json!(1);
            older["host"]["slots"] = json!(9);
            older["digest"]=json!(document::digest(&json!({"host":older["host"],"inventory":older["inventory"],"settings":older["settings"]})).map_err(|e|e.message)?);
            let DbReply::HostApplied(result) =
                writer.submit_blocking(DbRequest::HostApply(make(&older)?))?
            else {
                return Err("apply reply".into());
            };
            assert_eq!(result.err().map(|e| e.code), Some("invalid_value".into()));
            let connection = Connection::open_with_flags(
                paths.database(),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            assert_eq!(
                connection.query_row("SELECT count(*) FROM permission_audit", [], |r| r
                    .get::<_, i64>(0))?,
                1
            );
            assert_eq!(
                document::read(&paths.home().join("host.json")).map_err(|e| e.message)?["host"]["permissions"]
                    ["mode"],
                "auto"
            );
            drop(connection);
            drop(writer);
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }
}
