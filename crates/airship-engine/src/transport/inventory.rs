use super::{ChannelPool, Enrollment, ServiceIdentity, TrustStore};
use crate::{
    paths::{OwnerLock, Paths},
    storage::{self, DbReply, DbRequest, Error, Result, Writer},
};
use airship_protocol::ipc::{Endpoint, HostHome};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone)]
pub struct Context {
    pub identity: Arc<ServiceIdentity>,
    pub trust: TrustStore,
    pub pool: ChannelPool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PeerRecord {
    pub enrollment: Enrollment,
    pub state: String,
    pub revision: u64,
}

pub enum Request {
    InitializeIdentity,
    EnrollPeers {
        controller: HostHome,
        peers: Vec<Enrollment>,
    },
    Upgrade(crate::host::deploy::upgrade::Request),
    DeployIntent(crate::host::deploy::Intent),
    DeployFinished(crate::host::deploy::Finished),
    Bootstrap(crate::host::deploy::Bootstrap),
    Open,
    List,
    Enroll(Enrollment),
    Rotate(Enrollment),
    Revoke(HostHome),
    PrepareRename(String),
    RotateHost {
        previous: HostHome,
        replacement: Enrollment,
    },
    MigrateHost {
        previous: HostHome,
        replacement: Enrollment,
    },
    RenameAcknowledged(String),
    ActivateRename(String),
}

impl Request {
    pub(crate) fn bytes(&self) -> Result<usize> {
        let bytes = match self {
            Self::EnrollPeers { controller, peers } => {
                serde_json::to_vec(&(controller, peers))?.len()
            }
            Self::Upgrade(request) => request.bytes()?,
            Self::DeployIntent(request) => serde_json::to_vec(&request.bootstrap)?.len() + 4096,
            Self::DeployFinished(request) => serde_json::to_vec(&request.result)?.len() + 4096,
            Self::Bootstrap(document) => serde_json::to_vec(document)?.len(),
            Self::Enroll(document) | Self::Rotate(document) => serde_json::to_vec(document)?.len(),
            Self::Revoke(peer) => serde_json::to_vec(peer)?.len(),
            Self::RotateHost {
                previous,
                replacement,
            }
            | Self::MigrateHost {
                previous,
                replacement,
            } => serde_json::to_vec(&(previous, replacement))?.len(),
            Self::PrepareRename(host)
            | Self::RenameAcknowledged(host)
            | Self::ActivateRename(host) => host.len(),
            _ => 0,
        };
        if bytes > 512 * 1024 {
            return Err(Error::FieldTooLong("peer enrollment"));
        }
        Ok(bytes)
    }
}

pub enum Reply {
    Identity(Enrollment),
    Deployment(serde_json::Value),
    Bootstrap {
        enrollment: Enrollment,
        authorization: crate::operations::Authorization,
    },
    Context(Option<Context>),
    Inventory(Vec<PeerRecord>),
    Updated,
    Rename(super::rename::Plan),
}

pub async fn request(writer: &Writer, request: Request) -> Result<Reply> {
    match writer.submit(DbRequest::Transport(request)).await? {
        DbReply::Transport(reply) => Ok(reply),
        _ => Err(Error::InvalidRequest("transport reply")),
    }
}

pub(super) fn records(connection: &Connection, latest: bool) -> Result<Vec<PeerRecord>> {
    let sql = if latest {
        "SELECT host,home,generation,certificate,state,revision FROM peer_trust WHERE revision IN (SELECT max(revision) FROM peer_trust GROUP BY host,home) AND state!='revoked' ORDER BY revision"
    } else {
        "SELECT host,home,generation,certificate,state,revision FROM peer_trust ORDER BY revision"
    };
    let mut query = connection.prepare(sql)?;
    let rows = query.query_map([], |row| {
        Ok(PeerRecord {
            enrollment: Enrollment {
                endpoint: Endpoint {
                    identity: HostHome {
                        host: row.get(0)?,
                        home: row.get(1)?,
                    },
                    generation: row.get(2)?,
                },
                certificate: row.get(3)?,
            },
            state: row.get(4)?,
            revision: storage::unsigned(row, 5)?,
        })
    })?;
    let mut records = Vec::new();
    let mut bytes = 0usize;
    for row in rows {
        let record = row?;
        bytes = bytes
            .checked_add(serde_json::to_vec(&record)?.len())
            .ok_or(Error::StoreBusy)?;
        if bytes > airship_protocol::ipc::MAX_FRAME_LEN {
            return Err(Error::StoreBusy);
        }
        records.push(record);
    }
    Ok(records)
}

pub(super) fn open(
    connection: &Connection,
    paths: &Paths,
    runtime: &mut Option<Context>,
) -> Result<()> {
    if runtime.is_some() || !paths.home().join("identity").exists() {
        return Ok(());
    }
    let (host, generation): (String, String) = connection.query_row(
        "SELECT host_identity,generation FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let identity = Arc::new(
        ServiceIdentity::load(
            paths,
            Endpoint {
                identity: HostHome {
                    host,
                    home: paths
                        .home()
                        .to_str()
                        .ok_or(Error::InvalidRequest("home"))?
                        .into(),
                },
                generation,
            },
        )
        .map_err(|_| Error::Refused)?,
    );
    let trust = TrustStore::new(&identity);
    for record in records(connection, true)? {
        trust
            .restore(record.enrollment)
            .map_err(|_| Error::Refused)?;
    }
    *runtime = Some(Context {
        identity,
        trust,
        pool: ChannelPool::new(),
    });
    Ok(())
}

pub(crate) fn apply(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    runtime: &mut Option<Context>,
    request: Request,
    now: u64,
) -> Result<Reply> {
    if let Request::EnrollPeers { controller, peers } = request {
        let document =
            crate::config::document::Document::load(paths.home()).map_err(|_| Error::Refused)?;
        if document.controller
            || crate::config::document::read(&document.path).map_err(|_| Error::Refused)?["controller"]
                != controller.host
            || peers.len() > 64
        {
            return Err(Error::Refused);
        }
        open(connection, paths, runtime)?;
        let enrolled = runtime
            .as_ref()
            .ok_or(Error::Refused)?
            .trust
            .enrollment(&controller.host)
            .map_err(|_| Error::Refused)?;
        if enrolled.endpoint.identity != controller {
            return Err(Error::Refused);
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut updates = Vec::new();
        for peer in peers {
            if !seen.insert(peer.endpoint.identity.host.clone())
                || peer.endpoint.identity.host == document.raw["self"]
                || document.raw["hosts"]
                    .get(&peer.endpoint.identity.host)
                    .is_none()
            {
                return Err(Error::Refused);
            }
            super::identity::verify_certificate(
                &rustls::pki_types::CertificateDer::from(peer.certificate.clone()),
                &peer.endpoint.identity,
            )
            .map_err(|_| Error::Refused)?;
            let previous = records(connection, false)?
                .into_iter()
                .filter(|record| {
                    record.enrollment.endpoint.identity.host == peer.endpoint.identity.host
                })
                .last();
            match previous {
                Some(record)
                    if record.state != "revoked"
                        && record.enrollment.endpoint == peer.endpoint
                        && record.enrollment.certificate == peer.certificate => {}
                Some(_) => return Err(Error::Refused),
                None => updates.push(peer),
            }
        }
        for peer in updates {
            apply(
                connection,
                paths,
                owner,
                runtime,
                Request::Enroll(peer),
                now,
            )?;
        }
        return Ok(Reply::Updated);
    }
    if let Request::Upgrade(request) = request {
        return crate::host::deploy::upgrade::apply(connection, paths, request, now)
            .map(Reply::Deployment);
    }
    if let Request::DeployIntent(request) = request {
        return crate::host::deploy::intent(connection, request, now).map(Reply::Deployment);
    }
    if let Request::DeployFinished(request) = request {
        return crate::host::deploy::finished(connection, request, now).map(Reply::Deployment);
    }
    if let Request::Bootstrap(payload) = request {
        return bootstrap(connection, paths, owner, runtime, payload, now);
    }
    if matches!(
        &request,
        Request::PrepareRename(_)
            | Request::RotateHost { .. }
            | Request::MigrateHost { .. }
            | Request::RenameAcknowledged(_)
            | Request::ActivateRename(_)
    ) {
        return super::rename::apply(connection, paths, owner, runtime, request, now);
    }
    if matches!(request, Request::InitializeIdentity) {
        if !paths.home().join("identity").exists() {
            let (host, generation): (String, String) = connection.query_row(
                "SELECT host_identity,generation FROM meta WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            ServiceIdentity::generate_owned(paths, &host, &generation, owner, &mut |_, file| {
                file.sync_all()
            })
            .map_err(|_| Error::Refused)?;
        }
        open(connection, paths, runtime)?;
        let context = runtime.as_ref().ok_or(Error::Refused)?;
        return Ok(Reply::Identity(Enrollment {
            endpoint: context.identity.endpoint().clone(),
            certificate: context.identity.certificate(),
        }));
    }
    if matches!(request, Request::List) {
        return Ok(Reply::Inventory(records(connection, false)?));
    }
    open(connection, paths, runtime)?;
    if matches!(request, Request::Open) {
        return Ok(Reply::Context(runtime.clone()));
    }
    let trust = &runtime.as_ref().ok_or(Error::Refused)?.trust;
    let (peer, document, state) = match request {
        Request::Enroll(document) => (document.endpoint.identity.clone(), Some(document), "active"),
        Request::Rotate(document) => (
            document.endpoint.identity.clone(),
            Some(document),
            "rotated",
        ),
        Request::Revoke(peer) => (peer, None, "revoked"),
        _ => return Err(Error::InvalidRequest("peer transition")),
    };
    trust.transition(&peer, document.clone(), || {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous: Option<(String,Vec<u8>,String)> = transaction.query_row("SELECT generation,certificate,state FROM peer_trust WHERE host=?1 AND home=?2 ORDER BY revision DESC LIMIT 1", params![peer.host,peer.home], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
        match (&previous,state) {
            (None, "rotated" | "revoked") => return Err(Error::Refused),
            (Some((_,_,previous_state)), "active") if previous_state != "revoked" => return Err(Error::Refused),
            (Some((_,_,previous_state)), "rotated") if previous_state == "revoked" => return Err(Error::Refused),
            _ => {}
        }
        let (generation,certificate) = match document {
            Some(document) => (document.endpoint.generation,document.certificate),
            None => { let (generation,certificate,_) = previous.ok_or(Error::NotFound)?; (generation,certificate) },
        };
        transaction.execute("INSERT INTO peer_trust(host,home,generation,certificate,state) VALUES(?1,?2,?3,?4,?5)", params![peer.host,peer.home,generation,certificate,state])?;
        let revision = transaction.last_insert_rowid();
        let now = now.max(transaction.query_row("SELECT clock_floor FROM meta WHERE singleton=1",[],|row| storage::unsigned(row,0))?);
        transaction.execute("UPDATE meta SET clock_floor=?1 WHERE singleton=1",[storage::db(now)?])?;
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'peer.trust_changed',?2,?3,'operator',?4,?5)", params![crate::operations::random_hex(16)?,peer.host,revision,serde_json::json!({"state":state}).to_string(),storage::db(now)?])?;
        transaction.commit()?;
        Ok(Reply::Updated)
    })
}

pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS host_deploy_intents(host TEXT PRIMARY KEY,alias TEXT NOT NULL,home TEXT NOT NULL,bootstrap TEXT NOT NULL); CREATE TABLE IF NOT EXISTS host_bootstrap(singleton INTEGER PRIMARY KEY CHECK(singleton=1),digest TEXT NOT NULL,content TEXT NOT NULL,phase TEXT NOT NULL); CREATE TABLE IF NOT EXISTS peer_trust(revision INTEGER PRIMARY KEY AUTOINCREMENT,host TEXT NOT NULL,home TEXT NOT NULL,generation TEXT NOT NULL,certificate BLOB NOT NULL,state TEXT NOT NULL CHECK(state IN ('active','rotated','revoked'))); CREATE INDEX IF NOT EXISTS peer_trust_identity ON peer_trust(host,home,revision);";

fn bootstrap(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    runtime: &mut Option<Context>,
    payload: crate::host::deploy::Bootstrap,
    now: u64,
) -> Result<Reply> {
    owner.validate()?;
    let host = payload
        .validate(paths.home())
        .map_err(|_| Error::Refused)?
        .to_owned();
    let stored_host: String = connection.query_row(
        "SELECT host_identity FROM meta WHERE singleton=1",
        [],
        |row| row.get(0),
    )?;
    if host != stored_host || paths.home().join("config.json").exists() {
        return Err(Error::Refused);
    }
    for peer in std::iter::once(&payload.controller).chain(payload.peers.iter()) {
        super::identity::verify_certificate(
            &rustls::pki_types::CertificateDer::from(peer.certificate.clone()),
            &peer.endpoint.identity,
        )
        .map_err(|_| Error::Refused)?;
        if peer.endpoint.identity.host == host || peer.endpoint.generation.is_empty() {
            return Err(Error::Refused);
        }
    }
    let content = serde_json::to_string(&payload)?;
    let digest = crate::operations::hash(content.as_bytes());
    let existing: Option<String> = connection
        .query_row(
            "SELECT digest FROM host_bootstrap WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(existing) = existing {
        if existing != digest {
            return Err(Error::Refused);
        }
    } else {
        let occupied: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM installation) OR EXISTS(SELECT 1 FROM peer_trust) OR EXISTS(SELECT 1 FROM units) OR EXISTS(SELECT 1 FROM operations)", [], |row| row.get(0))?;
        if occupied
            || paths.home().join("host.json").exists()
            || paths.home().join("identity").exists()
        {
            return Err(Error::Refused);
        }
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO host_bootstrap VALUES(1,?1,?2,'intent')",
            params![digest, content],
        )?;
        tx.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'host.bootstrap_intent',?2,1,'operator','{}',?3)", params![crate::operations::random_hex(16)?,host,storage::db(now)?])?;
        tx.commit()?;
    }
    if let Some(sync) = payload.document.get("framework_sync") {
        let sync: crate::framework::publish::Sync = serde_json::from_value(sync.clone())?;
        crate::framework::publish::publish_sync(
            paths,
            owner,
            &format!("bootstrap-{}", &digest[..16]),
            &sync,
        )?;
    }
    let document = serde_json::to_string_pretty(&payload.document)?;
    let path = paths.home().join("host.json");
    if path.exists() {
        if crate::config::document::read(&path).map_err(|_| Error::Refused)? != payload.document {
            return Err(Error::Refused);
        }
    } else {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let temporary = paths
            .home()
            .join(format!(".bootstrap-{}", crate::operations::random_hex(12)?));
        let result = (|| -> Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)?;
            file.write_all(document.as_bytes())?;
            file.sync_all()?;
            owner.validate()?;
            std::fs::hard_link(&temporary, &path)?;
            std::fs::File::open(paths.home())?.sync_all()?;
            Ok(())
        })();
        let _ = std::fs::remove_file(temporary);
        result?;
    }
    let Reply::Identity(enrollment) = apply(
        connection,
        paths,
        owner,
        runtime,
        Request::InitializeIdentity,
        now,
    )?
    else {
        return Err(Error::Refused);
    };
    for peer in std::iter::once(payload.controller).chain(payload.peers) {
        let current = records(connection, false)?
            .into_iter()
            .filter(|record| record.enrollment.endpoint.identity == peer.endpoint.identity)
            .last();
        match current {
            Some(record)
                if record.state != "revoked"
                    && record.enrollment.endpoint == peer.endpoint
                    && record.enrollment.certificate == peer.certificate => {}
            Some(_) => return Err(Error::Refused),
            None => {
                apply(
                    connection,
                    paths,
                    owner,
                    runtime,
                    Request::Enroll(peer),
                    now,
                )?;
            }
        }
    }
    let policy_revision = connection.query_row(
        "SELECT policy_revision FROM meta WHERE singleton=1",
        [],
        |row| storage::unsigned(row, 0),
    )?;
    connection.execute(
        "UPDATE host_bootstrap SET phase='enrolled' WHERE singleton=1",
        [],
    )?;
    Ok(Reply::Bootstrap {
        enrollment,
        authorization: crate::operations::Authorization {
            principal_key: format!("bootstrap:{host}:{digest}"),
            asker_key: "bootstrap".into(),
            policy_revision,
            inspect: crate::operations::InspectionScope::External,
        },
    })
}

pub fn existing_bootstrap(
    home: &std::path::Path,
    payload: &crate::host::deploy::Bootstrap,
) -> Result<Option<Enrollment>> {
    payload.validate(home).map_err(|_| Error::Refused)?;
    let database = home.join("state/control.sqlite3");
    if !database.exists() {
        return Ok(None);
    }
    let metadata = std::fs::symlink_metadata(&database)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(Error::Refused);
    }
    let connection = Connection::open_with_flags(
        database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let digest: Option<String> = connection
        .query_row(
            "SELECT digest FROM host_bootstrap WHERE singleton=1 AND phase='enrolled'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if digest.as_deref() != Some(crate::operations::hash(&serde_json::to_vec(payload)?).as_str()) {
        return Err(Error::Refused);
    }
    let installed: bool =
        connection.query_row("SELECT EXISTS(SELECT 1 FROM installation)", [], |row| {
            row.get(0)
        })?;
    if !installed {
        return Ok(None);
    }
    let endpoint = connection.query_row(
        "SELECT host_identity,generation FROM meta WHERE singleton=1",
        [],
        |row| {
            Ok(Endpoint {
                identity: HostHome {
                    host: row.get(0)?,
                    home: home.to_string_lossy().into_owned(),
                },
                generation: row.get(1)?,
            })
        },
    )?;
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(home.join("identity/service.der"))?;
    if !file.metadata()?.is_file() || file.metadata()?.len() > 65536 {
        return Err(Error::Refused);
    }
    let mut certificate = Vec::new();
    file.take(65537).read_to_end(&mut certificate)?;
    if certificate.len() > 65536 {
        return Err(Error::Refused);
    }
    super::identity::verify_certificate(
        &rustls::pki_types::CertificateDer::from(certificate.clone()),
        &endpoint.identity,
    )
    .map_err(|_| Error::Refused)?;
    Ok(Some(Enrollment {
        endpoint,
        certificate,
    }))
}
