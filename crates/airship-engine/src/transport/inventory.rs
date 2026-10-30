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
    Open,
    List,
    Enroll(Enrollment),
    Rotate(Enrollment),
    Revoke(HostHome),
}

impl Request {
    pub(crate) fn bytes(&self) -> Result<usize> {
        let bytes = match self {
            Self::Enroll(document) | Self::Rotate(document) => serde_json::to_vec(document)?.len(),
            Self::Revoke(peer) => serde_json::to_vec(peer)?.len(),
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
    Context(Option<Context>),
    Inventory(Vec<PeerRecord>),
    Updated,
}

pub async fn request(writer: &Writer, request: Request) -> Result<Reply> {
    match writer.submit(DbRequest::Transport(request)).await? {
        DbReply::Transport(reply) => Ok(reply),
        _ => Err(Error::InvalidRequest("transport reply")),
    }
}

fn records(connection: &Connection, latest: bool) -> Result<Vec<PeerRecord>> {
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

fn open(connection: &Connection, paths: &Paths, runtime: &mut Option<Context>) -> Result<()> {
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

pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS peer_trust(revision INTEGER PRIMARY KEY AUTOINCREMENT,host TEXT NOT NULL,home TEXT NOT NULL,generation TEXT NOT NULL,certificate BLOB NOT NULL,state TEXT NOT NULL CHECK(state IN ('active','rotated','revoked'))); CREATE INDEX IF NOT EXISTS peer_trust_identity ON peer_trust(host,home,revision);";
