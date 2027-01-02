use super::{
    ChannelPool, Enrollment, ServiceIdentity, TrustStore,
    inventory::{self, Context, Reply, Request},
};
use crate::{
    config::{
        document::{self, Document},
        write,
    },
    paths::{OwnerLock, Paths},
    storage::{self, Error, Result},
};
use airship_protocol::ipc::{Endpoint, HostHome};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::json;
use std::{fs, path::Path, sync::Arc};

pub(crate) const SCHEMA:&str="
CREATE TABLE IF NOT EXISTS controller_transport_rename(singleton INTEGER PRIMARY KEY CHECK(singleton=1),old_host TEXT NOT NULL,new_host TEXT NOT NULL,generation TEXT NOT NULL,certificate BLOB NOT NULL,phase TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS controller_rename_peers(host TEXT PRIMARY KEY,enrollment TEXT NOT NULL,phase TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS controller_peer_rename(old_host TEXT PRIMARY KEY,old_home TEXT NOT NULL,new_host TEXT NOT NULL,document TEXT NOT NULL,operation TEXT NOT NULL,phase TEXT NOT NULL,before_hash TEXT NOT NULL,content TEXT NOT NULL);
";

pub struct Plan {
    pub previous: HostHome,
    pub replacement: Enrollment,
    pub context: Context,
    pub peers: Vec<Enrollment>,
}

fn readonly(home: &Path) -> Result<Option<Connection>> {
    if !home.join("state/control.sqlite3").exists() {
        return Ok(None);
    }
    let connection = crate::storage::open_connection(
        home.join("state/control.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let exists:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='controller_transport_rename')",[],|r|r.get(0))?;
    Ok(exists.then_some(connection))
}

pub fn pending_target(home: &Path) -> Result<Option<String>> {
    let Some(connection) = readonly(home)? else {
        return Ok(None);
    };
    Ok(connection.query_row("SELECT new_host FROM controller_transport_rename WHERE singleton=1 AND phase!='committed'",[],|r|r.get(0)).optional()?)
}

pub fn ready(home: &Path, host: &str) -> Result<bool> {
    let Some(connection) = readonly(home)? else {
        return Ok(false);
    };
    Ok(connection.query_row("SELECT EXISTS(SELECT 1 FROM controller_transport_rename WHERE singleton=1 AND new_host=?1 AND phase IN ('activated','committed'))",[host],|r|r.get(0))?)
}

fn endpoint(paths: &Paths, host: &str, generation: &str) -> Result<Endpoint> {
    Ok(Endpoint {
        identity: HostHome {
            host: host.into(),
            home: paths
                .home()
                .to_str()
                .ok_or(Error::InvalidRequest("home"))?
                .into(),
        },
        generation: generation.into(),
    })
}

fn context(identity: ServiceIdentity, peers: &[Enrollment]) -> Result<Context> {
    let identity = Arc::new(identity);
    let trust = TrustStore::new(&identity);
    for peer in peers {
        trust.restore(peer.clone()).map_err(|_| Error::Refused)?;
    }
    Ok(Context {
        identity,
        trust,
        pool: ChannelPool::new(),
    })
}

pub(crate) fn apply(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    runtime: &mut Option<Context>,
    request: Request,
    now: u64,
) -> Result<Reply> {
    owner.validate()?;
    if matches!(
        crate::moves::store::apply(connection, crate::moves::Request::Active, now)?,
        crate::moves::Reply::Active(true)
    ) {
        return Err(Error::StoreBusy);
    }
    inventory::open(connection, paths, runtime)?;
    match request {
        Request::PrepareRename(new_host) => prepare(connection, paths, owner, &new_host, now),
        Request::RotateHost {
            previous,
            replacement,
        } => rotate_peer(connection, paths, runtime, &previous, replacement, now),
        Request::MigrateHost {
            previous,
            replacement,
        } => migrate_peer(
            connection,
            paths,
            owner,
            runtime,
            &previous,
            replacement,
            now,
        ),
        Request::RenameAcknowledged(host) => {
            if connection.execute(
                "UPDATE controller_rename_peers SET phase='migrated' WHERE host=?1",
                [host],
            )? != 1
            {
                return Err(Error::NotFound);
            }
            Ok(Reply::Updated)
        }
        Request::ActivateRename(host) => activate(connection, paths, owner, runtime, &host),
        _ => Err(Error::InvalidRequest("controller trust transition")),
    }
}

fn prepare(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    new_host: &str,
    now: u64,
) -> Result<Reply> {
    let (old_host, generation): (String, String) = connection.query_row(
        "SELECT host_identity,generation FROM meta WHERE singleton=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let document = Document::load(paths.home()).map_err(|_| Error::Refused)?;
    if !document.controller
        || old_host != "local"
        || !crate::config::valid_id(new_host)
        || new_host == old_host
        || document.raw["hosts"].get(new_host).is_some()
    {
        return Err(Error::Refused);
    }
    let existing:Option<(String,String,Vec<u8>,String)>=connection.query_row("SELECT new_host,generation,certificate,phase FROM controller_transport_rename WHERE singleton=1",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
    let peer_records = inventory::records(connection, true)?;
    let peers = peer_records
        .into_iter()
        .map(|record| record.enrollment)
        .collect::<Vec<_>>();
    let phase = if let Some((saved, saved_generation, _, phase)) = &existing {
        if saved != new_host || saved_generation != &generation {
            return Err(Error::RevisionChanged);
        }
        phase.as_str()
    } else {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO controller_transport_rename VALUES(1,?1,?2,?3,x'','preparing')",
            params![old_host, new_host, generation],
        )?;
        for peer in &peers {
            transaction.execute(
                "INSERT INTO controller_rename_peers VALUES(?1,?2,'pending')",
                params![peer.endpoint.identity.host, serde_json::to_string(peer)?],
            )?;
        }
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'peer.controller_rotation_intent',?2,1,'operator',?3,?4)",params![crate::operations::random_hex(16)?,old_host,json!({"replacement":new_host}).to_string(),storage::db(now)?])?;
        transaction.commit()?;
        "preparing"
    };
    let target = endpoint(paths, new_host, &generation)?;
    let active_matches = existing.as_ref().is_some_and(|(_, _, certificate, _)| {
        !certificate.is_empty()
            && ServiceIdentity::load_at(paths, target.clone(), "identity")
                .is_ok_and(|identity| identity.certificate() == *certificate)
    });
    let directory = if active_matches || ["activated", "committed"].contains(&phase) {
        "identity"
    } else {
        "identity-next"
    };
    let identity = if paths.home().join(directory).exists() {
        ServiceIdentity::load_at(paths, target.clone(), directory).map_err(|_| Error::Refused)?
    } else {
        ServiceIdentity::generate_at(
            paths,
            new_host,
            &generation,
            owner,
            directory,
            Some(&old_host),
            &mut |_, file| file.sync_all(),
        )
        .map_err(|_| Error::Refused)?
    };
    if let Some((_, _, certificate, _)) = &existing
        && !certificate.is_empty()
        && *certificate != identity.certificate()
    {
        return Err(Error::RevisionChanged);
    }
    connection.execute("UPDATE controller_transport_rename SET certificate=?1,phase=CASE WHEN phase='preparing' THEN 'prepared' ELSE phase END WHERE singleton=1",[identity.certificate()])?;
    let pending = connection
        .prepare(
            "SELECT enrollment FROM controller_rename_peers WHERE phase!='migrated' ORDER BY host",
        )?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|s| serde_json::from_str(&s).map_err(Error::from))
        .collect::<Result<Vec<Enrollment>>>()?;
    let replacement = Enrollment {
        endpoint: target,
        certificate: identity.certificate(),
    };
    Ok(Reply::Rename(Plan {
        previous: endpoint(paths, &old_host, &generation)?.identity,
        replacement,
        context: context(identity, &peers)?,
        peers: pending,
    }))
}

fn rotate_peer(
    connection: &mut Connection,
    paths: &Paths,
    runtime: &Option<Context>,
    previous: &HostHome,
    replacement: Enrollment,
    now: u64,
) -> Result<Reply> {
    let document = document::read(&paths.home().join("host.json")).map_err(|_| Error::Refused)?;
    let new = &replacement.endpoint.identity;
    if previous.home != new.home
        || previous.host == new.host
        || document["controller"] != previous.host
        || document["self"] == new.host
        || document["inventory"].get(&new.host).is_some()
    {
        return Err(Error::Refused);
    }
    let bytes = serde_json::to_string(&replacement)?;
    let saved: Option<String> = connection
        .query_row(
            "SELECT document FROM controller_peer_rename WHERE old_host=?1",
            [&previous.host],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(saved) = saved {
        return if saved == bytes {
            Ok(Reply::Updated)
        } else {
            Err(Error::RevisionChanged)
        };
    }
    let context = runtime.as_ref().ok_or(Error::Refused)?;
    let old = context
        .trust
        .enrollment(&previous.host)
        .map_err(|_| Error::Refused)?;
    if old.endpoint.identity != *previous
        || old.endpoint.generation != replacement.endpoint.generation
        || context.trust.enrollment(&new.host).is_ok()
    {
        return Err(Error::Refused);
    }
    context.trust.transition(new,Some(replacement.clone()),||{
        let transaction=connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute("INSERT INTO controller_peer_rename VALUES(?1,?2,?3,?4,?5,'staged','','')",params![previous.host,previous.home,new.host,bytes,crate::operations::random_hex(16)?])?;
        transaction.execute("INSERT INTO peer_trust(host,home,generation,certificate,state) VALUES(?1,?2,?3,?4,'rotated')",params![new.host,new.home,replacement.endpoint.generation,replacement.certificate])?;
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'peer.controller_rotated',?2,1,'operator',?3,?4)",params![crate::operations::random_hex(16)?,previous.host,json!({"replacement":new.host}).to_string(),storage::db(now)?])?;
        transaction.commit()?;
        Ok(Reply::Updated)
    })
}

fn migrate_peer(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    runtime: &Option<Context>,
    previous: &HostHome,
    replacement: Enrollment,
    now: u64,
) -> Result<Reply> {
    let (saved,operation,phase,before,content):(String,String,String,String,String)=connection.query_row("SELECT document,operation,phase,before_hash,content FROM controller_peer_rename WHERE old_host=?1 AND old_home=?2",params![previous.host,previous.home],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    if saved != serde_json::to_string(&replacement)? {
        return Err(Error::RevisionChanged);
    }
    if phase == "migrated" {
        return Ok(Reply::Updated);
    }
    let (before, content) = if phase == "staged" {
        let mut document =
            document::read(&paths.home().join("host.json")).map_err(|_| Error::Refused)?;
        if document["controller"] != previous.host
            || document["inventory"]
                .get(&replacement.endpoint.identity.host)
                .is_some()
        {
            return Err(Error::Refused);
        }
        document["controller"] = json!(replacement.endpoint.identity.host);
        if let Some(inventory) = document["inventory"].as_object_mut()
            && let Some(entry) = inventory.remove(&previous.host)
        {
            inventory.insert(replacement.endpoint.identity.host.clone(), entry);
        }
        document["digest"]=json!(document::digest(&json!({"host":document["host"],"inventory":document["inventory"],"settings":document["settings"]})).map_err(|_|Error::Refused)?);
        let before = write::source_hash(&write::source(&paths.home().join("host.json"))?);
        let content = serde_json::to_string_pretty(&document)?;
        connection.execute("UPDATE controller_peer_rename SET phase='migrating',before_hash=?2,content=?3 WHERE old_host=?1",params![previous.host,before,content])?;
        (before, content)
    } else {
        (before, content)
    };
    write::publish_file(paths, owner, "host.json", &operation, &before, &content)?;
    let context = runtime.as_ref().ok_or(Error::Refused)?;
    context.trust.transition(previous,None,||{
        let transaction=connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute("INSERT INTO peer_trust(host,home,generation,certificate,state) SELECT host,home,generation,certificate,'revoked' FROM peer_trust WHERE host=?1 AND home=?2 ORDER BY revision DESC LIMIT 1",params![previous.host,previous.home])?;
        transaction.execute("UPDATE host_applied SET source=?2 WHERE source=?1",params![previous.host,replacement.endpoint.identity.host])?;
        transaction.execute("UPDATE controller_peer_rename SET phase='migrated' WHERE old_host=?1",[&previous.host])?;
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'peer.controller_migrated',?2,1,'operator',?3,?4)",params![crate::operations::random_hex(16)?,previous.host,json!({"replacement":replacement.endpoint.identity.host}).to_string(),storage::db(now)?])?;
        transaction.commit()?;
        Ok(Reply::Updated)
    })
}

fn activate(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    runtime: &mut Option<Context>,
    host: &str,
) -> Result<Reply> {
    let (old,new,generation,certificate,phase):(String,String,String,Vec<u8>,String)=connection.query_row("SELECT old_host,new_host,generation,certificate,phase FROM controller_transport_rename WHERE singleton=1",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    let pending: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM controller_rename_peers WHERE phase!='migrated')",
        [],
        |r| r.get(0),
    )?;
    if new != host || pending {
        return Err(Error::StoreBusy);
    }
    let peers = inventory::records(connection, true)?
        .into_iter()
        .map(|r| r.enrollment)
        .collect::<Vec<_>>();
    let saved = connection
        .prepare("SELECT enrollment FROM controller_rename_peers")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if peers.len() != saved.len()
        || peers
            .iter()
            .any(|peer| serde_json::to_string(peer).map_or(true, |p| !saved.contains(&p)))
    {
        return Err(Error::RevisionChanged);
    }
    owner.validate()?;
    if !["activated", "committed"].contains(&phase.as_str()) {
        if paths.home().join("identity-next").exists() {
            let candidate = ServiceIdentity::load_at(
                paths,
                endpoint(paths, &new, &generation)?,
                "identity-next",
            )
            .map_err(|_| Error::Refused)?;
            if candidate.certificate() != certificate {
                return Err(Error::RevisionChanged);
            }
            if paths.home().join("identity").exists()
                && !paths.home().join("identity-prior").exists()
            {
                fs::rename(
                    paths.home().join("identity"),
                    paths.home().join("identity-prior"),
                )?;
                fs::File::open(paths.home())?.sync_all()?;
            }
            fs::rename(
                paths.home().join("identity-next"),
                paths.home().join("identity"),
            )?;
            fs::File::open(paths.home())?.sync_all()?;
        }
        connection.execute(
            "UPDATE controller_transport_rename SET phase='activated' WHERE singleton=1",
            [],
        )?;
    }
    let identity = ServiceIdentity::load(paths, endpoint(paths, &new, &generation)?)
        .map_err(|_| Error::Refused)?;
    if identity.certificate() != certificate {
        return Err(Error::RevisionChanged);
    }
    if let Some(previous) = runtime.as_ref() {
        previous
            .trust
            .set_generation(format!("retired-{old}"))
            .map_err(|_| Error::Refused)?;
    }
    *runtime = Some(context(identity, &peers)?);
    Ok(Reply::Updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        decisions::DecisionLimits,
        operations::{Authorization, InspectionScope, RequestKey},
        storage::{Clock, DbReply, DbRequest, SystemClock, Writer},
    };
    use std::os::unix::fs::MetadataExt;

    fn request(writer: &Writer, request: Request) -> Result<Reply> {
        match writer.submit_blocking(DbRequest::Transport(request))? {
            DbReply::Transport(reply) => Ok(reply),
            _ => Err(Error::InvalidRequest("transport test reply")),
        }
    }
    fn identity(writer: &Writer) -> Result<Enrollment> {
        match request(writer, Request::InitializeIdentity)? {
            Reply::Identity(identity) => Ok(identity),
            _ => Err(Error::InvalidRequest("identity test reply")),
        }
    }
    #[test]
    fn enrolled_rotation_precedes_migration_and_retries_preserve_identity()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-rotation-{}",
            crate::operations::random_hex(12)?
        ));
        fs::create_dir(&root)?;
        let result = (|| -> std::result::Result<(), Box<dyn std::error::Error>> {
            let uid = fs::metadata(&root)?.uid();
            let controller = Paths::resolve(&root.join("controller"), uid)?;
            let worker = Paths::resolve(&root.join("worker"), uid)?;
            let source = Document {
                raw: json!({"self":"local","hosts":{"local":{},"box-b":{"ssh":"fixture"}}}),
                path: controller.home().join("config.json"),
                controller: true,
                warnings: Vec::new(),
            };
            fs::write(&source.path, serde_json::to_vec(&source.raw)?)?;
            let body = source
                .host_document("box-b", 1000, "", worker.home())
                .map_err(|e| e.message)?;
            fs::write(worker.home().join("host.json"), serde_json::to_vec(&body)?)?;
            let controller_writer = Writer::open(
                controller.clone(),
                "local".into(),
                Arc::new(SystemClock),
                DecisionLimits::default(),
            )?;
            let worker_writer = Writer::open(
                worker.clone(),
                "box-b".into(),
                Arc::new(SystemClock),
                DecisionLimits::default(),
            )?;
            let original = identity(&controller_writer)?;
            let peer = identity(&worker_writer)?;
            request(&controller_writer, Request::Enroll(peer.clone()))?;
            request(&worker_writer, Request::Enroll(original.clone()))?;
            let Reply::Rename(plan) =
                request(&controller_writer, Request::PrepareRename("box-a".into()))?
            else {
                return Err("rename plan".into());
            };
            assert_ne!(plan.replacement.certificate, original.certificate);
            assert_eq!(plan.peers.len(), 1);
            assert!(matches!(
                controller_writer.submit_blocking(DbRequest::UnitsRevision)?,
                DbReply::UnitsRevision(_)
            ));
            assert!(matches!(
                controller_writer
                    .submit_blocking(DbRequest::Units(crate::units::Request::PendingJobs))?,
                DbReply::Units(crate::units::Reply::PendingJobs(0))
            ));
            assert!(matches!(
                controller_writer.submit_blocking(DbRequest::Units(crate::units::Request::Launch {
                    unit: "absent".into(), launch: "missing".into()
                }))?,
                DbReply::Units(crate::units::Reply::Launch(record)) if record.launch.is_none()
            ));
            assert!(request(&controller_writer, Request::ActivateRename("box-a".into())).is_err());
            assert!(
                controller_writer
                    .submit_blocking(DbRequest::RotateGeneration)
                    .is_err()
            );
            let wrong = HostHome {
                host: "other".into(),
                home: plan.previous.home.clone(),
            };
            assert!(
                request(
                    &worker_writer,
                    Request::RotateHost {
                        previous: wrong,
                        replacement: plan.replacement.clone()
                    }
                )
                .is_err()
            );
            for _ in 0..2 {
                request(
                    &worker_writer,
                    Request::RotateHost {
                        previous: plan.previous.clone(),
                        replacement: plan.replacement.clone(),
                    },
                )?;
            }
            assert_eq!(
                document::read(&worker.home().join("host.json")).map_err(|e| e.message)?["controller"],
                "local"
            );
            let Reply::Inventory(inventory) = request(&worker_writer, Request::List)? else {
                return Err("peer inventory".into());
            };
            assert!(
                inventory
                    .iter()
                    .any(|record| record.enrollment.endpoint.identity.host == "box-a"
                        && record.state == "rotated")
            );
            for _ in 0..2 {
                request(
                    &worker_writer,
                    Request::MigrateHost {
                        previous: plan.previous.clone(),
                        replacement: plan.replacement.clone(),
                    },
                )?;
            }
            let applied =
                document::read(&worker.home().join("host.json")).map_err(|e| e.message)?;
            assert_eq!(applied["controller"], "box-a");
            assert!(applied["inventory"].get("local").is_none());
            let Reply::Context(Some(worker_context)) = request(&worker_writer, Request::Open)?
            else {
                return Err("worker context".into());
            };
            assert!(worker_context.trust.enrollment("local").is_err());
            assert_eq!(
                worker_context.trust.enrollment("box-a")?.certificate,
                plan.replacement.certificate
            );
            request(
                &controller_writer,
                Request::RenameAcknowledged("box-b".into()),
            )?;
            request(&controller_writer, Request::ActivateRename("box-a".into()))?;
            assert!(ready(controller.home(), "box-a")?);
            let DbReply::Status(status) =
                controller_writer.submit_blocking(DbRequest::ReadStatus)?
            else {
                return Err("controller status".into());
            };
            let action = crate::config::write::Action::Host {
                id: "box-c".into(),
                fields: serde_json::Map::new(),
                action: crate::config::write::HostAction::Add,
            };
            let reply = controller_writer.submit_blocking(DbRequest::ConfigWrite(
                crate::config::write::Request {
                    authorization: Authorization {
                        principal_key: "external:local:fixture".into(),
                        asker_key: "fixture".into(),
                        policy_revision: 0,
                        inspect: InspectionScope::External,
                    },
                    generation: status.cursor.generation,
                    key: RequestKey::generate(SystemClock.now())?,
                    action,
                    dry_run: false,
                    cutpoint: None,
                },
            ))?;
            let DbReply::ConfigWritten(saved) = reply else {
                return Err("controller configuration".into());
            };
            let data = match saved {
                Ok(data) => data,
                Err(error) if error.code == "partial" => error.details,
                Err(error) => return Err(error.message.into()),
            };
            assert_eq!(data["controller_renamed"], json!(["local", "box-a"]));
            assert!(pending_target(controller.home())?.is_none());
            let active = ServiceIdentity::load(&controller, plan.replacement.endpoint.clone())?;
            assert_eq!(active.certificate(), plan.replacement.certificate);
            drop(worker_writer);
            drop(controller_writer);
            let reopened = Writer::open(
                controller.clone(),
                "box-a".into(),
                Arc::new(SystemClock),
                DecisionLimits::default(),
            )?;
            let Reply::Context(Some(reopened_context)) = request(&reopened, Request::Open)? else {
                return Err("reopened context".into());
            };
            assert_eq!(reopened_context.identity.endpoint().identity.host, "box-a");
            drop(reopened);
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }
}
