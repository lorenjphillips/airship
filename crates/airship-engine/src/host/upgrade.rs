use super::{Artifact, MAX_ARTIFACT, Runner, Target, quote, read};
use crate::{
    config::document::error,
    install::manager::{Action, Backend, OwnedDefinition, ServiceManager},
    operations::{Authorization, InspectionScope, RequestKey, hash, random_hex},
    paths::Paths,
    storage::{self, db},
    transport::ssh::SshRoute,
};
use airship_protocol::public::ErrorRecord;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub host: String,
    pub home: PathBuf,
    pub generation: String,
    pub previous: String,
    pub artifact: String,
    pub version: String,
    pub definition: OwnedDefinition,
    pub token_hash: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permit {
    pub operation: String,
    pub token: String,
    pub plan: Plan,
}

pub enum Request {
    Prepare {
        authorization: Authorization,
        generation: String,
        key: RequestKey,
        artifact: String,
        token: String,
    },
    Finish {
        authorization: Authorization,
        operation: String,
        token: String,
        succeeded: bool,
    },
    Pending {
        authorization: Authorization,
    },
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn blocked(connection: &Connection, except: &str) -> storage::Result<()> {
    let moving: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM move_records WHERE terminal=0)",
        [],
        |r| r.get(0),
    )?;
    if moving {
        return Err(storage::Error::InvalidRequest("upgrade_active_moves"));
    }
    let uncertain: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM operations WHERE id<>?1 AND (phase NOT IN ('succeeded','failed','cancelled') OR outcome='unknown'))", [except], |r| r.get(0))?;
    if uncertain {
        return Err(storage::Error::InvalidRequest(
            "upgrade_uncertain_operations",
        ));
    }
    Ok(())
}

fn native(paths: &Paths, uid: u32) -> storage::Result<()> {
    if crate::migrate::selector::admission(paths.home(), uid)?.is_none() {
        return Err(storage::Error::MigrationRequired);
    }
    Ok(())
}

fn definition(connection: &Connection, uid: u32) -> storage::Result<OwnedDefinition> {
    let content: String = connection.query_row(
        "SELECT content FROM installation WHERE singleton=1",
        [],
        |r| r.get(0),
    )?;
    let state: crate::install::State = serde_json::from_str(&content)?;
    if !state.scheduler {
        return Err(storage::Error::InvalidRequest(
            "upgrade_requires_installed_service",
        ));
    }
    let mut definitions = state
        .outside
        .into_iter()
        .filter(|r| ["party.airship.service", "airship.service"].contains(&r.label.as_str()));
    let registration = definitions.next().ok_or(storage::Error::InvalidRequest(
        "upgrade_requires_installed_service",
    ))?;
    if definitions.next().is_some() {
        return Err(storage::Error::Refused);
    }
    let definition = OwnedDefinition {
        path: registration.path,
        digest: registration.digest,
        label: registration.label,
        uid,
        backend: if cfg!(target_os = "macos") {
            Backend::Launchd
        } else {
            Backend::Systemd
        },
    };
    definition.validate()?;
    let content = fs::read(&definition.path)?;
    let text = std::str::from_utf8(&content).map_err(|_| storage::Error::Refused)?;
    if !(match definition.backend {
        Backend::Launchd => {
            text.contains("<key>AbandonProcessGroup</key><true/>")
                || text.contains("<key>AbandonProcessGroup</key>\n<true/>")
        }
        Backend::Systemd => text.lines().any(|line| line == "KillMode=process"),
    }) {
        return Err(storage::Error::Refused);
    }
    Ok(definition)
}

pub(crate) fn apply(
    connection: &mut Connection,
    paths: &Paths,
    request: Request,
    now: u64,
) -> storage::Result<Value> {
    let authorization = match &request {
        Request::Prepare { authorization, .. }
        | Request::Finish { authorization, .. }
        | Request::Pending { authorization } => authorization,
    };
    if !matches!(
        authorization.inspect,
        InspectionScope::External | InspectionScope::Operator
    ) {
        return Err(storage::Error::Refused);
    }
    let policy: u64 = connection.query_row(
        "SELECT policy_revision FROM meta WHERE singleton=1",
        [],
        |r| crate::storage::unsigned(r, 0),
    )?;
    if policy != authorization.policy_revision {
        return Err(storage::Error::RevisionChanged);
    }
    let uid = fs::metadata(paths.home())?.uid();
    native(paths, uid)?;
    match request {
        Request::Prepare {
            authorization,
            generation,
            key,
            artifact,
            token,
        } => {
            if !digest(&artifact) || !digest(&token) {
                return Err(storage::Error::InvalidRequest("upgrade_digest"));
            }
            key.validate(now)?;
            let current = read(&paths.home().join("bin/airship"), MAX_ARTIFACT)?;
            let definition = definition(connection, uid)?;
            let (host, actual): (String, String) = connection.query_row(
                "SELECT host_identity,generation FROM meta WHERE singleton=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if generation != actual {
                return Err(storage::Error::RevisionChanged);
            }
            let plan = Plan {
                host,
                home: paths.home().into(),
                generation,
                previous: hash(&current),
                artifact,
                version: airship_protocol::VERSION.into(),
                definition,
                token_hash: hash(token.as_bytes()),
            };
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            blocked(&tx, "")?;
            let operation = format!("op-{}", random_hex(16)?);
            let payload = serde_json::to_vec(&plan)?;
            tx.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES(?1,?2,?3,?4,?5,?6,?7,'host upgrade','prepared','unknown',1,?8,?8,?9)",params![plan.generation,operation,key.random,db(key.issued_at)?,authorization.principal_key,hash(&payload),payload,db(now)?,db(policy)?])?;
            tx.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'host.upgrade_prepared',?2,1,'operator',?3,?4)",params![operation,plan.host,json!({"artifact":plan.artifact}).to_string(),db(now)?])?;
            tx.commit()?;
            Ok(json!(Permit {
                operation,
                token,
                plan
            }))
        }
        Request::Finish {
            operation,
            token,
            succeeded,
            ..
        } => {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (plan, phase) = saved(&tx, &operation, &token)?;
            let expected = if succeeded {
                &plan.artifact
            } else {
                &plan.previous
            };
            if phase != if succeeded { "starting" } else { "rollback" }
                || hash(&read(&paths.home().join("bin/airship"), MAX_ARTIFACT)?) != *expected
            {
                return Err(storage::Error::RevisionChanged);
            }
            let result = json!({"ok":succeeded,"version":if succeeded {Some(plan.version)} else {None},"python":null,"upgraded":succeeded,"rolled_back":!succeeded,"generation":plan.generation,"operation":operation});
            tx.execute("UPDATE operations SET phase=?2,outcome='confirmed',result=?3,revision=revision+1,updated_at=?4 WHERE id=?1", params![operation,if succeeded {"succeeded"} else {"failed"},result.to_string(),db(now)?])?;
            tx.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'host.upgrade_finished',?2,2,'operator',?3,?4)",params![operation,plan.host,result.to_string(),db(now)?])?;
            tx.commit()?;
            Ok(result)
        }
        Request::Pending { .. } => {
            let row: Option<(String,Vec<u8>,String)> = connection.query_row("SELECT id,payload,phase FROM operations WHERE kind='host upgrade' AND outcome='unknown' ORDER BY created_at DESC LIMIT 1", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
            if let Some((operation, payload, phase)) = row {
                Ok(
                    json!({"operation":operation,"plan":serde_json::from_slice::<Plan>(&payload)?,"phase":phase}),
                )
            } else {
                Ok(Value::Null)
            }
        }
    }
}

fn saved(connection: &Connection, operation: &str, token: &str) -> storage::Result<(Plan, String)> {
    let (payload,phase): (Vec<u8>,String) = connection.query_row("SELECT payload,phase FROM operations WHERE id=?1 AND kind='host upgrade' AND outcome='unknown'",[operation],|r| Ok((r.get(0)?,r.get(1)?)))?;
    let plan: Plan = serde_json::from_slice(&payload)?;
    if !digest(token) || hash(token.as_bytes()) != plan.token_hash {
        return Err(storage::Error::Refused);
    }
    Ok((plan, phase))
}

pub fn stage(
    runner: &dyn Runner,
    route: &SshRoute,
    target: &Target,
    artifact: &Artifact,
) -> Result<(), ErrorRecord> {
    if hash(&artifact.bytes) != artifact.sha256 || !target.platform.matches(&artifact.bytes) {
        return Err(error(
            "requirement_missing",
            "upgrade artifact failed verification",
        ));
    }
    let command = format!(
        "set -eu; umask 077; h={}; test ! -L \"$h\"; test -d \"$h\"; test -O \"$h\"; test ! -L \"$h/bin\"; test -d \"$h/bin\"; test -O \"$h/bin\"; p=\"$h/bin/.upgrade-{}\"; test ! -e \"$p\"; trap 'rm -f \"$p\"' EXIT HUP INT TERM; (set -C; cat > \"$p\"); if command -v shasum >/dev/null 2>&1; then sum=$(shasum -a 256 \"$p\"); else sum=$(sha256sum \"$p\"); fi; test \"${{sum%% *}}\" = {}; chmod 700 \"$p\"; trap - EXIT HUP INT TERM",
        quote(&target.home),
        artifact.sha256,
        quote(&artifact.sha256)
    );
    runner.run(route, &command, &artifact.bytes)?;
    Ok(())
}

pub fn staged(plan: &Plan) -> PathBuf {
    plan.home
        .join("bin")
        .join(format!(".upgrade-{}", plan.artifact))
}
fn previous(permit: &Permit) -> PathBuf {
    permit
        .plan
        .home
        .join("bin")
        .join(format!(".previous-{}", permit.operation))
}

pub trait Probe {
    fn version(&self, home: &Path, executable: &Path, expected: &str) -> Result<(), ErrorRecord>;
    fn ready(&self, plan: &Plan) -> Result<(), ErrorRecord>;
}

fn failure() -> ErrorRecord {
    error(
        "operation_outcome_unknown",
        "host upgrade could not be confirmed; inspect its operation before retrying",
    )
}
fn map<T>(result: impl Into<Result<T, storage::Error>>) -> Result<T, ErrorRecord> {
    result.into().map_err(|_| failure())
}
fn ro(paths: &Paths) -> storage::Result<Connection> {
    Ok(Connection::open_with_flags(
        paths.database(),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?)
}
fn rw(paths: &Paths) -> storage::Result<Connection> {
    let connection = Connection::open_with_flags(
        paths.database(),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL; PRAGMA busy_timeout=250;")?;
    Ok(connection)
}
fn phase(connection: &Connection, permit: &Permit, phase: &str) -> storage::Result<()> {
    connection.execute(
        "UPDATE operations SET phase=?2,revision=revision+1 WHERE id=?1 AND outcome='unknown'",
        params![permit.operation, phase],
    )?;
    Ok(())
}
fn owner(paths: &Paths) -> Result<crate::paths::OwnerLock, ErrorRecord> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match paths.acquire_owner() {
            Ok(owner) => return Ok(owner),
            Err(crate::paths::Error::OwnerBusy) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100))
            }
            Err(_) => return Err(failure()),
        }
    }
}
fn start(manager: &dyn ServiceManager, definition: &OwnedDefinition) -> io::Result<()> {
    if definition.backend == Backend::Launchd {
        manager.request(definition.clone(), Action::Register)?;
    }
    manager.request(definition.clone(), Action::Start)
}

pub fn execute(
    permit: &Permit,
    rollback: bool,
    manager: &dyn ServiceManager,
    probe: &dyn Probe,
) -> Result<Value, ErrorRecord> {
    let uid = fs::metadata(&permit.plan.home)
        .map_err(|_| failure())?
        .uid();
    let paths = Paths::resolve(&permit.plan.home, uid).map_err(|_| failure())?;
    map(native(&paths, uid))?;
    let connection = map(ro(&paths))?;
    let (plan, initial) = map(saved(&connection, &permit.operation, &permit.token))?;
    if serde_json::to_vec(&plan).ok() != serde_json::to_vec(&permit.plan).ok()
        || (!rollback && initial != "prepared")
        || (rollback && initial != "starting")
    {
        return Err(failure());
    }
    map(blocked(&connection, &permit.operation))?;
    drop(connection);
    manager.preflight().map_err(|_| failure())?;
    let observed = manager.inspect(&plan.definition).map_err(|_| failure())?;
    if !observed.loaded
        || !observed.active
        || !observed.definition_current
        || observed.loaded_path.as_ref() != Some(&plan.definition.path)
        || observed.owner_uid != Some(uid)
    {
        return Err(failure());
    }
    let binary = plan.home.join("bin/airship");
    if !rollback {
        if hash(&read(&binary, MAX_ARTIFACT).map_err(|_| failure())?) != plan.previous
            || hash(&read(&staged(&plan), MAX_ARTIFACT).map_err(|_| failure())?) != plan.artifact
        {
            return Err(failure());
        }
        probe.version(&plan.home, &staged(&plan), &plan.version)?;
    }
    manager
        .request(plan.definition.clone(), Action::Stop)
        .map_err(|_| failure())?;
    let result = (|| {
        let owner = owner(&paths)?;
        let connection = map(rw(&paths))?;
        map(saved(&connection, &permit.operation, &permit.token))?;
        map(blocked(&connection, &permit.operation))?;
        owner.validate().map_err(|_| failure())?;
        if rollback {
            if hash(&read(&previous(permit), MAX_ARTIFACT).map_err(|_| failure())?) != plan.previous
            {
                return Err(failure());
            }
            map(phase(&connection, permit, "rollback"))?;
            fs::rename(previous(permit), &binary).map_err(|_| failure())?;
        } else {
            if hash(&read(&binary, MAX_ARTIFACT).map_err(|_| failure())?) != plan.previous
                || hash(&read(&staged(&plan), MAX_ARTIFACT).map_err(|_| failure())?)
                    != plan.artifact
            {
                return Err(failure());
            }
            if previous(permit).exists() {
                return Err(failure());
            }
            fs::hard_link(&binary, previous(permit)).map_err(|_| failure())?;
            File::open(binary.parent().ok_or_else(failure)?)
                .and_then(|f| f.sync_all())
                .map_err(|_| failure())?;
            map(phase(&connection, permit, "starting"))?;
            fs::rename(staged(&plan), &binary).map_err(|_| failure())?;
        }
        File::open(binary.parent().ok_or_else(failure)?)
            .and_then(|f| f.sync_all())
            .map_err(|_| failure())?;
        drop(connection);
        drop(owner);
        start(manager, &plan.definition).map_err(|_| failure())?;
        probe.ready(&plan)?;
        Ok(
            json!({"ok":!rollback,"rolled_back":rollback,"version":plan.version,"python":null,"generation":plan.generation,"operation":permit.operation}),
        )
    })();
    if result.is_err() && !rollback {
        let _ = manager.request(plan.definition.clone(), Action::Stop);
        if let Ok(owner) = owner(&paths) {
            if let Ok(connection) = rw(&paths) {
                if previous(permit).is_file()
                    && read(&previous(permit), MAX_ARTIFACT)
                        .is_ok_and(|bytes| hash(&bytes) == plan.previous)
                {
                    if phase(&connection, permit, "rollback").is_ok()
                        && fs::rename(previous(permit), &binary).is_ok()
                    {
                        let _ = File::open(plan.home.join("bin")).and_then(|f| f.sync_all());
                    }
                }
            }
            drop(owner);
        }
        let _ = start(manager, &plan.definition);
    }
    result
}
