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

impl Request {
    pub(crate) fn bytes(&self) -> storage::Result<usize> {
        let bytes = match self {
            Self::Prepare {
                artifact, token, ..
            } => artifact.len().saturating_add(token.len()),
            Self::Finish {
                operation, token, ..
            } => operation.len().saturating_add(token.len()),
            Self::Pending { .. } => 0,
        };
        if bytes > 4096 {
            return Err(storage::Error::FieldTooLong("host upgrade"));
        }
        Ok(bytes + 4096)
    }
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn blocked(connection: &Connection, except: &str) -> storage::Result<()> {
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

fn definition(connection: &Connection, home: &Path, uid: u32) -> storage::Result<OwnedDefinition> {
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
    let expected = crate::install::manager::definition(
        definition.backend,
        &definition.label,
        &[
            home.join("bin/airship").to_string_lossy().into_owned(),
            "service".into(),
            "run".into(),
        ],
        home,
    )?;
    if crate::install::manager::digest(expected.as_bytes()) != definition.digest {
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
            let definition = definition(connection, paths.home(), uid)?;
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
                definition,
                token_hash: hash(token.as_bytes()),
            };
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            blocked(&tx, "")?;
            let count: u64 = tx.query_row("SELECT count(*) FROM operations", [], |row| {
                crate::storage::unsigned(row, 0)
            })?;
            if count >= 180000 {
                return Err(storage::Error::StoreBusy);
            }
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
            if (succeeded && phase != "starting")
                || (!succeeded && !["prepared", "rollback"].contains(&phase.as_str()))
                || hash(&read(&paths.home().join("bin/airship"), MAX_ARTIFACT)?) != *expected
            {
                return Err(storage::Error::RevisionChanged);
            }
            let artifact_version: Option<String> = tx.query_row(
                "SELECT json_extract(result,'$.artifact_version') FROM operations WHERE id=?1",
                [&operation],
                |r| r.get(0),
            )?;
            if succeeded && artifact_version.is_none() {
                return Err(storage::Error::RevisionChanged);
            }
            let result = json!({"ok":succeeded,"version":if succeeded {artifact_version} else {None},"python":null,"upgraded":succeeded,"rolled_back":!succeeded && phase=="rollback","generation":plan.generation,"operation":operation});
            tx.execute("UPDATE operations SET phase=?2,outcome='confirmed',result=?3,revision=revision+1,updated_at=?4 WHERE id=?1", params![operation,if succeeded {"succeeded"} else {"failed"},result.to_string(),db(now)?])?;
            tx.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) SELECT ?1,'host.upgrade_finished',?2,revision,'operator',?3,?4 FROM operations WHERE id=?1",params![operation,plan.host,result.to_string(),db(now)?])?;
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
        "set -eu; umask 077; h={}; test ! -L \"$h\"; test -d \"$h\"; test -O \"$h\"; test ! -L \"$h/bin\"; test -d \"$h/bin\"; test -O \"$h/bin\"; p=\"$h/bin/.upgrade-{}\"; test ! -L \"$p\"; if [ -f \"$p\" ]; then if command -v shasum >/dev/null 2>&1; then old=$(shasum -a 256 \"$p\"); else old=$(sha256sum \"$p\"); fi; test \"${{old%% *}}\" = {}; cat >/dev/null; exit 0; fi; trap 'rm -f \"$p\"' EXIT HUP INT TERM; (set -C; cat > \"$p\"); if command -v shasum >/dev/null 2>&1; then sum=$(shasum -a 256 \"$p\"); else sum=$(sha256sum \"$p\"); fi; test \"${{sum%% *}}\" = {}; chmod 700 \"$p\"; trap - EXIT HUP INT TERM",
        quote(&target.home),
        artifact.sha256,
        quote(&artifact.sha256),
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
    fn version(&self, home: &Path, executable: &Path) -> Result<String, ErrorRecord>;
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
    #[cfg(target_os = "macos")]
    connection.execute_batch("PRAGMA fullfsync=ON;")?;
    Ok(connection)
}
fn phase(
    connection: &mut Connection,
    permit: &Permit,
    phase: &str,
    version: Option<&str>,
) -> storage::Result<()> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE operations SET phase=?2,revision=revision+1 WHERE id=?1 AND outcome='unknown'",
        params![permit.operation, phase],
    )?;
    if let Some(version) = version {
        tx.execute(
            "UPDATE operations SET result=?2 WHERE id=?1",
            params![
                permit.operation,
                json!({"artifact_version":version}).to_string()
            ],
        )?;
    }
    tx.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) SELECT ?1,'host.upgrade_phase',?1,revision,'operator',?2,updated_at FROM operations WHERE id=?1", params![permit.operation,json!({"phase":phase}).to_string()])?;
    tx.commit()?;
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
    for directory in [
        &permit.plan.home,
        &permit.plan.home.join("run"),
        &permit.plan.home.join("state"),
        &permit.plan.home.join("bin"),
    ] {
        let metadata = fs::symlink_metadata(directory).map_err(|_| failure())?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != uid
            || metadata.mode() & 0o077 != 0
        {
            return Err(failure());
        }
    }
    let database = fs::symlink_metadata(permit.plan.home.join("state/control.sqlite3"))
        .map_err(|_| failure())?;
    if !database.is_file()
        || database.file_type().is_symlink()
        || database.uid() != uid
        || database.nlink() != 1
        || database.mode() & 0o077 != 0
    {
        return Err(failure());
    }
    let paths = Paths::resolve(&permit.plan.home, uid).map_err(|_| failure())?;
    map(native(&paths, uid))?;
    let bin = fs::symlink_metadata(paths.home().join("bin")).map_err(|_| failure())?;
    if !bin.is_dir() || bin.file_type().is_symlink() || bin.uid() != uid || bin.mode() & 0o022 != 0
    {
        return Err(failure());
    }
    let connection = map(ro(&paths))?;
    let (plan, initial) = map(saved(&connection, &permit.operation, &permit.token))?;
    let (host, generation): (String, String) = map(connection
        .query_row(
            "SELECT host_identity,generation FROM meta WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(storage::Error::from))?;
    if plan.host != host || plan.generation != generation || plan.home != paths.home() {
        return Err(failure());
    }
    map(plan.definition.validate().map_err(storage::Error::from))?;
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
    let artifact_version = if !rollback {
        if hash(&read(&binary, MAX_ARTIFACT).map_err(|_| failure())?) != plan.previous
            || hash(&read(&staged(&plan), MAX_ARTIFACT).map_err(|_| failure())?) != plan.artifact
        {
            return Err(failure());
        }
        Some(probe.version(&plan.home, &staged(&plan))?)
    } else {
        None
    };
    File::open(if rollback {
        previous(permit)
    } else {
        staged(&plan)
    })
    .and_then(|f| f.sync_all())
    .map_err(|_| failure())?;
    File::open(plan.home.join("bin"))
        .and_then(|f| f.sync_all())
        .map_err(|_| failure())?;
    manager
        .request(plan.definition.clone(), Action::Stop)
        .map_err(|_| failure())?;
    let mut swapped = false;
    let result = (|| {
        let owner = owner(&paths)?;
        let mut connection = map(rw(&paths))?;
        let (_, current_phase) = map(saved(&connection, &permit.operation, &permit.token))?;
        if current_phase != initial {
            return Err(failure());
        }
        let generation: String = map(connection
            .query_row("SELECT generation FROM meta WHERE singleton=1", [], |row| {
                row.get(0)
            })
            .map_err(storage::Error::from))?;
        if generation != plan.generation {
            return Err(failure());
        }
        map(native(&paths, uid))?;
        map(blocked(&connection, &permit.operation))?;
        owner.validate().map_err(|_| failure())?;
        if rollback {
            if hash(&read(&previous(permit), MAX_ARTIFACT).map_err(|_| failure())?) != plan.previous
            {
                return Err(failure());
            }
            map(phase(&mut connection, permit, "rollback", None))?;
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
            map(phase(
                &mut connection,
                permit,
                "starting",
                artifact_version.as_deref(),
            ))?;
            fs::rename(staged(&plan), &binary).map_err(|_| failure())?;
            swapped = true;
        }
        File::open(binary.parent().ok_or_else(failure)?)
            .and_then(|f| f.sync_all())
            .map_err(|_| failure())?;
        drop(connection);
        drop(owner);
        start(manager, &plan.definition).map_err(|_| failure())?;
        probe.ready(&plan)?;
        Ok(
            json!({"ok":!rollback,"rolled_back":rollback,"version":artifact_version,"python":null,"generation":plan.generation,"operation":permit.operation}),
        )
    })();
    match result {
        Ok(value) => Ok(value),
        Err(mut cause) => {
            let restored = if !rollback && swapped {
                restore(&paths, permit, manager, probe).is_ok()
            } else {
                start(manager, &plan.definition).is_ok() && probe.ready(&plan).is_ok()
            };
            cause.details = json!({"operation":permit.operation,"rolled_back":restored && swapped && !rollback,"outcome":if restored {"previous_service_ready"} else {"unknown"}});
            Err(cause)
        }
    }
}

pub fn stage_local(home: &Path, artifact: &Artifact) -> Result<PathBuf, ErrorRecord> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    if hash(&artifact.bytes) != artifact.sha256 {
        return Err(error("requirement_missing", "upgrade checksum mismatch"));
    }
    let directory = home.join("bin");
    let metadata = fs::symlink_metadata(&directory).map_err(|_| failure())?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != fs::metadata(home).map_err(|_| failure())?.uid()
    {
        return Err(failure());
    }
    let path = directory.join(format!(".upgrade-{}", artifact.sha256));
    if path.exists() {
        if read(&path, MAX_ARTIFACT).is_ok_and(|bytes| hash(&bytes) == artifact.sha256) {
            return Ok(path);
        }
        return Err(failure());
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&path)
        .map_err(|_| failure())?;
    file.write_all(&artifact.bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| failure())?;
    File::open(directory)
        .and_then(|f| f.sync_all())
        .map_err(|_| failure())?;
    Ok(path)
}

pub fn installed(
    runner: &dyn Runner,
    route: &SshRoute,
    target: &Target,
) -> Result<Option<String>, ErrorRecord> {
    let command = format!(
        "set -eu; h={}; if [ -L \"$h/bin/airship\" ] || [ -f \"$h/bin/airship.pyz\" ]; then printf 'legacy\\n'; exit 0; fi; if [ ! -e \"$h/bin/airship\" ]; then if [ -e \"$h/install.json\" ]; then printf 'legacy\\n'; else printf 'absent\\n'; fi; exit 0; fi; test -f \"$h/bin/airship\"; if command -v shasum >/dev/null 2>&1; then sum=$(shasum -a 256 \"$h/bin/airship\"); else sum=$(sha256sum \"$h/bin/airship\"); fi; printf '%s\\n' \"${{sum%% *}}\"; AIRSHIP_HOME=\"$h\" \"$h/bin/airship\" version --json",
        quote(&target.home)
    );
    let output = runner.run(route, &command, &[])?;
    if output == b"absent\n" {
        return Ok(None);
    }
    let refusal = || {
        let mut e = error(
            "migration_required",
            "existing installation requires offline migration before native deployment",
        );
        e.hint = Some("airship migrate check".into());
        e
    };
    let (sum, report) = output.split_at(
        output
            .iter()
            .position(|b| *b == b'\n')
            .ok_or_else(refusal)?,
    );
    let sum = std::str::from_utf8(sum).map_err(|_| refusal())?;
    let envelope: airship_protocol::public::Envelope =
        serde_json::from_slice(report).map_err(|_| refusal())?;
    if !digest(sum)
        || !envelope.ok
        || envelope.command != "version"
        || envelope.schema != airship_protocol::SCHEMA
        || !envelope.data["python"].is_null()
        || envelope.data["zipapp"] != false
        || envelope.data["version"].as_str().is_none()
    {
        return Err(refusal());
    }
    Ok(Some(sum.into()))
}

pub struct NativeProbe;
impl NativeProbe {
    fn inspect(
        home: &Path,
        executable: &Path,
        arguments: &[&str],
    ) -> Result<airship_protocol::public::Envelope, ErrorRecord> {
        use crate::install::manager::CommandRunner;
        let mut argv = vec![
            format!("AIRSHIP_HOME={}", home.display()).into(),
            executable.as_os_str().to_owned(),
        ];
        argv.extend(arguments.iter().map(|arg| (*arg).into()));
        let output = crate::install::manager::NativeRunner
            .inspect(Path::new("/usr/bin/env"), &argv)
            .map_err(|_| failure())?;
        let envelope: airship_protocol::public::Envelope = serde_json::from_str(&output.text)
            .map_err(|_| error("version_skew", "upgrade probe returned an invalid envelope"))?;
        if !output.success || !envelope.ok || envelope.schema != airship_protocol::SCHEMA {
            return Err(error("version_skew", "upgrade probe is incompatible"));
        }
        Ok(envelope)
    }
}
impl Probe for NativeProbe {
    fn version(&self, home: &Path, executable: &Path) -> Result<String, ErrorRecord> {
        let envelope = Self::inspect(home, executable, &["version", "--json"])?;
        super::native_version_response(&serde_json::to_vec(&envelope).map_err(|_| failure())?)
    }
    fn ready(&self, plan: &Plan) -> Result<(), ErrorRecord> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match Self::inspect(
                &plan.home,
                &plan.home.join("bin/airship"),
                &["service", "status", "--json"],
            ) {
                Ok(envelope)
                    if envelope.command == "service status"
                        && envelope.data["running"] == true
                        && envelope.data["generation"] == plan.generation
                        && envelope.data["host"] == plan.host =>
                {
                    return Ok(());
                }
                _ if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(200)),
                _ => return Err(failure()),
            }
        }
    }
}

pub fn invoke(
    runner: &dyn Runner,
    route: &SshRoute,
    permit: &Permit,
    rollback: bool,
) -> Result<Value, ErrorRecord> {
    let executable = if rollback {
        permit.plan.home.join("bin/airship")
    } else {
        staged(&permit.plan)
    };
    let command = format!(
        "AIRSHIP_HOME={} {} _host-upgrade-owner{}",
        quote(&permit.plan.home.to_string_lossy()),
        quote(&executable.to_string_lossy()),
        if rollback { " --rollback" } else { "" }
    );
    let output = runner.run(
        route,
        &command,
        &serde_json::to_vec(permit).map_err(|_| failure())?,
    )?;
    let response: Value = serde_json::from_slice(&output).map_err(|_| failure())?;
    if response["operation"] != permit.operation
        || response["generation"] != permit.plan.generation
        || (response["ok"] != true && response["rolled_back"] != true)
    {
        return Err(failure());
    }
    Ok(response)
}

pub fn pending(home: &Path) -> storage::Result<bool> {
    let connection = Connection::open_with_flags(
        home.join("state/control.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM operations WHERE kind='host upgrade' AND outcome='unknown')",
        [],
        |r| r.get(0),
    )?)
}

fn restore(
    paths: &Paths,
    permit: &Permit,
    manager: &dyn ServiceManager,
    probe: &dyn Probe,
) -> Result<(), ErrorRecord> {
    let plan = &permit.plan;
    let observed = manager.inspect(&plan.definition).map_err(|_| failure())?;
    if observed.loaded {
        manager
            .request(plan.definition.clone(), Action::Stop)
            .map_err(|_| failure())?;
    }
    let owner = owner(paths)?;
    let mut connection = map(rw(paths))?;
    let (_, current_phase) = map(saved(&connection, &permit.operation, &permit.token))?;
    if current_phase != "starting"
        || hash(&read(&previous(permit), MAX_ARTIFACT).map_err(|_| failure())?) != plan.previous
    {
        return Err(failure());
    }
    map(phase(&mut connection, permit, "rollback", None))?;
    fs::rename(previous(permit), plan.home.join("bin/airship")).map_err(|_| failure())?;
    File::open(plan.home.join("bin"))
        .and_then(|f| f.sync_all())
        .map_err(|_| failure())?;
    drop(connection);
    drop(owner);
    start(manager, &plan.definition).map_err(|_| failure())?;
    probe.ready(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        decisions::DecisionLimits,
        install::{Registration, State, manager},
        storage::{Clock, SystemClock, Writer},
    };
    use std::{
        os::unix::fs::{DirBuilderExt, PermissionsExt},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };
    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct Fixture {
        root: PathBuf,
        paths: Paths,
        artifact: Artifact,
    }
    impl Fixture {
        fn new() -> Result<Self, Box<dyn std::error::Error>> {
            let root = std::env::temp_dir().join(format!("airship-upgrade-{}", random_hex(16)?));
            fs::DirBuilder::new().mode(0o700).create(&root)?;
            let uid = fs::metadata(&root)?.uid();
            let paths = Paths::resolve(&root.join("home"), uid)?;
            let writer = Writer::open(
                paths.clone(),
                "box-b".into(),
                Arc::new(SystemClock),
                DecisionLimits::default(),
            )?;
            drop(writer);
            fs::DirBuilder::new()
                .mode(0o700)
                .create(paths.home().join("bin"))?;
            fs::write(paths.home().join("bin/airship"), b"old-native-fixture")?;
            fs::set_permissions(
                paths.home().join("bin/airship"),
                fs::Permissions::from_mode(0o700),
            )?;
            let (backend, label) = if cfg!(target_os = "macos") {
                (Backend::Launchd, "party.airship.service")
            } else {
                (Backend::Systemd, "airship.service")
            };
            let definition = manager::definition(
                backend,
                label,
                &[
                    paths
                        .home()
                        .join("bin/airship")
                        .to_string_lossy()
                        .into_owned(),
                    "service".into(),
                    "run".into(),
                ],
                paths.home(),
            )?;
            let path = root.join("service-definition");
            fs::write(&path, &definition)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            let state = State {
                scheduler: true,
                outside: vec![Registration {
                    path,
                    digest: manager::digest(definition.as_bytes()),
                    label: label.into(),
                }],
                ..State::default()
            };
            let owner = paths.acquire_owner()?;
            let connection = rw(&paths)?;
            connection.execute(
                "INSERT INTO installation(singleton,content) VALUES(1,?1)",
                [serde_json::to_string(&state)?],
            )?;
            connection.execute("INSERT INTO units(id,name,host,spec,launch_id,session_id,pane,phase,revision,started,operation_id) VALUES('unit-fixture','fixture','box-b','{}','launch-fixture','session-fixture','%987','live',1,1,'op-unit')",[])?;
            connection.execute("INSERT INTO launch_roots(launch_id,unit_id,pid,native_start,boot_id,uid,gid,restrictions,created_at) VALUES('launch-fixture','unit-fixture',9876,'fixture-start','fixture-boot',1000,1000,'{}',1)",[])?;
            connection.execute("INSERT INTO unit_session_state(unit,payload) VALUES('unit-fixture',?1)",[json!({"runner_process":"fixture-runner-start","authentication_bootstrap":"fixture-context"}).to_string()])?;
            drop(connection);
            drop(owner);
            let bytes = b"new-native-fixture".to_vec();
            let artifact = Artifact {
                sha256: hash(&bytes),
                bytes,
                source: root.join("artifact"),
            };
            Ok(Self {
                root,
                paths,
                artifact,
            })
        }
        fn auth(&self) -> Authorization {
            Authorization {
                principal_key: "external:box-b:fixture".into(),
                asker_key: "fixture".into(),
                policy_revision: 0,
                inspect: InspectionScope::External,
            }
        }
        fn request(&self) -> storage::Result<Request> {
            let connection = ro(&self.paths)?;
            let generation =
                connection.query_row("SELECT generation FROM meta WHERE singleton=1", [], |r| {
                    r.get(0)
                })?;
            Ok(Request::Prepare {
                authorization: self.auth(),
                generation,
                key: RequestKey::generate(SystemClock.now())?,
                artifact: self.artifact.sha256.clone(),
                token: "a".repeat(64),
            })
        }
        fn prepare(&self) -> Result<Permit, Box<dyn std::error::Error>> {
            let owner = self.paths.acquire_owner()?;
            let mut connection = rw(&self.paths)?;
            let reply = apply(
                &mut connection,
                &self.paths,
                self.request()?,
                SystemClock.now(),
            )?;
            drop(connection);
            drop(owner);
            Ok(serde_json::from_value(reply)?)
        }
        fn unit(&self) -> storage::Result<Value> {
            let connection = ro(&self.paths)?;
            let unit: (String, String, String, String) = connection.query_row(
                "SELECT launch_id,session_id,pane,phase FROM units WHERE id='unit-fixture'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            let process:(u64,String,String)=connection.query_row("SELECT pid,native_start,boot_id FROM launch_roots WHERE launch_id='launch-fixture'",[],|r|Ok((crate::storage::unsigned(r,0)?,r.get(1)?,r.get(2)?)))?;
            let session: String = connection.query_row(
                "SELECT payload FROM unit_session_state WHERE unit='unit-fixture'",
                [],
                |r| r.get(0),
            )?;
            Ok(json!({"unit":unit,"process":process,"session":session}))
        }
        fn finish(&self, permit: &Permit, succeeded: bool) -> storage::Result<Value> {
            let owner = self.paths.acquire_owner()?;
            let mut connection = rw(&self.paths)?;
            let value = apply(
                &mut connection,
                &self.paths,
                Request::Finish {
                    authorization: self.auth(),
                    operation: permit.operation.clone(),
                    token: permit.token.clone(),
                    succeeded,
                },
                SystemClock.now(),
            );
            drop(connection);
            drop(owner);
            value
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    struct Manager {
        actions: Mutex<Vec<Action>>,
        definition: OwnedDefinition,
        active: AtomicBool,
        fail_start: AtomicBool,
        inject_blocker: Option<PathBuf>,
    }
    impl Manager {
        fn new(permit: &Permit) -> Self {
            Self {
                actions: Mutex::new(Vec::new()),
                definition: permit.plan.definition.clone(),
                active: AtomicBool::new(true),
                fail_start: AtomicBool::new(false),
                inject_blocker: None,
            }
        }
    }
    impl ServiceManager for Manager {
        fn preflight(&self) -> io::Result<()> {
            Ok(())
        }
        fn inspect(&self, definition: &OwnedDefinition) -> io::Result<manager::Inspection> {
            assert_eq!(definition.path, self.definition.path);
            assert!(!definition.label.contains("tmux"));
            Ok(manager::Inspection {
                loaded: self.active.load(Ordering::SeqCst),
                active: self.active.load(Ordering::SeqCst),
                definition_current: true,
                loaded_path: Some(definition.path.clone()),
                owner_uid: Some(definition.uid),
                ..manager::Inspection::default()
            })
        }
        fn request(&self, definition: OwnedDefinition, action: Action) -> io::Result<()> {
            assert_eq!(definition.path, self.definition.path);
            assert_eq!(definition.label, self.definition.label);
            self.actions
                .lock()
                .map_err(|_| io::Error::other("fixture lock"))?
                .push(action);
            match action {
                Action::Stop => {
                    self.active.store(false, Ordering::SeqCst);
                    if let Some(database) = &self.inject_blocker {
                        let connection = Connection::open(database).map_err(io::Error::other)?;
                        connection.execute("INSERT INTO move_records(id,role,state,revision,payload,terminal,updated_at) VALUES('mv-fixture','source','waiting',1,'{}',0,1)",[]).map_err(io::Error::other)?;
                    }
                }
                Action::Start => {
                    if self.fail_start.swap(false, Ordering::SeqCst) {
                        return Err(io::Error::other("fixture start failure"));
                    }
                    self.active.store(true, Ordering::SeqCst);
                }
                Action::Register => {}
                _ => return Err(io::Error::other("unexpected manager action")),
            }
            Ok(())
        }
    }
    struct ProbeFixture {
        version_ok: bool,
        fail_new_ready: bool,
        fail_all_ready: bool,
        new_hash: String,
    }
    impl Probe for ProbeFixture {
        fn version(&self, _: &Path, _: &Path) -> Result<String, ErrorRecord> {
            if self.version_ok {
                Ok("9.1.0".into())
            } else {
                Err(error("version_skew", "fixture incompatible version"))
            }
        }
        fn ready(&self, plan: &Plan) -> Result<(), ErrorRecord> {
            if self.fail_all_ready
                || (self.fail_new_ready
                    && read(&plan.home.join("bin/airship"), MAX_ARTIFACT)
                        .is_ok_and(|bytes| hash(&bytes) == self.new_hash))
            {
                Err(error("version_skew", "fixture handshake mismatch"))
            } else {
                Ok(())
            }
        }
    }
    fn probe(fixture: &Fixture) -> ProbeFixture {
        ProbeFixture {
            version_ok: true,
            fail_new_ready: false,
            fail_all_ready: false,
            new_hash: fixture.artifact.sha256.clone(),
        }
    }

    #[test]
    fn upgrade_swaps_verified_bytes_and_preserves_native_unit_identity() -> TestResult {
        let fixture = Fixture::new()?;
        let before = fixture.unit()?;
        let permit = fixture.prepare()?;
        stage_local(fixture.paths.home(), &fixture.artifact)
            .map_err(|e| io::Error::other(e.message))?;
        let manager = Manager::new(&permit);
        let result = execute(&permit, false, &manager, &probe(&fixture))
            .map_err(|e| io::Error::other(e.message))?;
        assert_eq!(result["version"], "9.1.0");
        assert_eq!(
            fs::read(fixture.paths.home().join("bin/airship"))?,
            fixture.artifact.bytes
        );
        assert_eq!(fs::read(previous(&permit))?, b"old-native-fixture");
        assert_eq!(before, fixture.unit()?);
        let finished = fixture.finish(&permit, true)?;
        assert_eq!(finished["version"], "9.1.0");
        assert!(manager.active.load(Ordering::SeqCst));
        assert!(!pending(fixture.paths.home())?);
        let actions = manager.actions.lock().map_err(|_| "fixture lock")?;
        assert_eq!(actions.first(), Some(&Action::Stop));
        assert_eq!(actions.last(), Some(&Action::Start));
        Ok(())
    }

    #[test]
    fn failed_handshake_restores_previous_bytes_and_service() -> TestResult {
        let fixture = Fixture::new()?;
        let before = fixture.unit()?;
        let permit = fixture.prepare()?;
        stage_local(fixture.paths.home(), &fixture.artifact)
            .map_err(|e| io::Error::other(e.message))?;
        let manager = Manager::new(&permit);
        let mut probe = probe(&fixture);
        probe.fail_new_ready = true;
        let failure = execute(&permit, false, &manager, &probe)
            .err()
            .ok_or("expected rollback")?;
        assert_eq!(failure.details["rolled_back"], true);
        assert_eq!(
            fs::read(fixture.paths.home().join("bin/airship"))?,
            b"old-native-fixture"
        );
        assert_eq!(before, fixture.unit()?);
        assert!(manager.active.load(Ordering::SeqCst));
        assert_eq!(fixture.finish(&permit, false)?["rolled_back"], true);
        assert!(execute(&permit, false, &manager, &probe).is_err());
        Ok(())
    }

    #[test]
    fn failed_manager_start_restores_the_previous_service() -> TestResult {
        let fixture = Fixture::new()?;
        let permit = fixture.prepare()?;
        stage_local(fixture.paths.home(), &fixture.artifact)
            .map_err(|e| io::Error::other(e.message))?;
        let manager = Manager::new(&permit);
        manager.fail_start.store(true, Ordering::SeqCst);
        let failure = execute(&permit, false, &manager, &probe(&fixture))
            .err()
            .ok_or("expected failed start")?;
        assert_eq!(failure.details["rolled_back"], true);
        assert_eq!(
            fs::read(fixture.paths.home().join("bin/airship"))?,
            b"old-native-fixture"
        );
        assert!(manager.active.load(Ordering::SeqCst));
        fixture.finish(&permit, false)?;
        Ok(())
    }

    #[test]
    fn unconfirmed_rollback_keeps_the_operation_unknown_and_fenced() -> TestResult {
        let fixture = Fixture::new()?;
        let permit = fixture.prepare()?;
        stage_local(fixture.paths.home(), &fixture.artifact)
            .map_err(|e| io::Error::other(e.message))?;
        let manager = Manager::new(&permit);
        let mut probe = probe(&fixture);
        probe.fail_all_ready = true;
        let failure = execute(&permit, false, &manager, &probe)
            .err()
            .ok_or("expected unknown rollback")?;
        assert_eq!(failure.details["rolled_back"], false);
        assert_eq!(failure.details["outcome"], "unknown");
        assert!(pending(fixture.paths.home())?);
        assert_eq!(
            fs::read(fixture.paths.home().join("bin/airship"))?,
            b"old-native-fixture"
        );
        assert!(execute(&permit, false, &manager, &probe).is_err());
        Ok(())
    }

    #[test]
    fn checksum_and_version_failures_do_not_stop_the_service() -> TestResult {
        let fixture = Fixture::new()?;
        let permit = fixture.prepare()?;
        let path = stage_local(fixture.paths.home(), &fixture.artifact)
            .map_err(|e| io::Error::other(e.message))?;
        let manager = Manager::new(&permit);
        fs::write(&path, b"changed")?;
        assert!(execute(&permit, false, &manager, &probe(&fixture)).is_err());
        fs::write(&path, &fixture.artifact.bytes)?;
        let mut probe = probe(&fixture);
        probe.version_ok = false;
        assert_eq!(
            execute(&permit, false, &manager, &probe)
                .err()
                .map(|e| e.code),
            Some("version_skew".into())
        );
        assert!(
            manager
                .actions
                .lock()
                .map_err(|_| "fixture lock")?
                .is_empty()
        );
        fixture.finish(&permit, false)?;
        Ok(())
    }

    #[test]
    fn active_move_records_survive_recovery_upgrade_preparation() -> TestResult {
        let fixture = Fixture::new()?;
        let owner = fixture.paths.acquire_owner()?;
        let mut connection = rw(&fixture.paths)?;
        connection.execute("INSERT INTO move_records(id,role,state,revision,payload,terminal,updated_at) VALUES('mv-fixture','source','waiting',1,'{}',0,1)", [])?;
        let permit = apply(
            &mut connection,
            &fixture.paths,
            fixture.request()?,
            SystemClock.now(),
        )?;
        assert!(permit["operation"].is_string());
        let saved: (String, i64) = connection.query_row(
            "SELECT state,revision FROM move_records WHERE id='mv-fixture'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(saved, ("waiting".into(), 1));
        drop(connection);
        drop(owner);
        Ok(())
    }

    #[test]
    fn unknown_operations_refuse_upgrade_intent() -> TestResult {
        let fixture = Fixture::new()?;
        let owner = fixture.paths.acquire_owner()?;
        let mut connection = rw(&fixture.paths)?;
        connection.execute("DELETE FROM move_records", [])?;
        connection.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,kind,phase,outcome,revision,created_at,updated_at,policy_revision) SELECT generation,'op-unknown','key-unknown',1,'fixture','digest','send','failed','unknown',1,1,1,0 FROM meta",[])?;
        assert!(matches!(
            apply(
                &mut connection,
                &fixture.paths,
                fixture.request()?,
                SystemClock.now()
            ),
            Err(storage::Error::InvalidRequest(
                "upgrade_uncertain_operations"
            ))
        ));
        assert_eq!(
            connection.query_row(
                "SELECT count(*) FROM operations WHERE kind='host upgrade'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        drop(connection);
        drop(owner);
        Ok(())
    }

    #[test]
    fn move_started_during_shutdown_survives_swap_and_service_restart() -> TestResult {
        let fixture = Fixture::new()?;
        let before = fixture.unit()?;
        let permit = fixture.prepare()?;
        stage_local(fixture.paths.home(), &fixture.artifact)
            .map_err(|e| io::Error::other(e.message))?;
        let mut manager = Manager::new(&permit);
        manager.inject_blocker = Some(fixture.paths.database());
        let result = execute(&permit, false, &manager, &probe(&fixture))
            .map_err(|failure| io::Error::other(failure.message))?;
        assert_eq!(result["version"], "9.1.0");
        assert_eq!(
            fs::read(fixture.paths.home().join("bin/airship"))?,
            fixture.artifact.bytes
        );
        assert_eq!(fs::read(previous(&permit))?, b"old-native-fixture");
        assert_eq!(before, fixture.unit()?);
        let connection = ro(&fixture.paths)?;
        let retained: (String, i64, bool) = connection.query_row(
            "SELECT state,revision,terminal FROM move_records WHERE id='mv-fixture'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        assert_eq!(retained, ("waiting".into(), 1, false));
        drop(connection);
        assert_eq!(fixture.finish(&permit, true)?["version"], "9.1.0");
        assert!(manager.active.load(Ordering::SeqCst));
        assert!(!pending(fixture.paths.home())?);
        Ok(())
    }

    #[test]
    fn permit_substitution_and_replay_never_reach_the_manager() -> TestResult {
        let fixture = Fixture::new()?;
        let permit = fixture.prepare()?;
        stage_local(fixture.paths.home(), &fixture.artifact)
            .map_err(|e| io::Error::other(e.message))?;
        let manager = Manager::new(&permit);
        let mut changed = permit.clone();
        changed.plan.artifact = "b".repeat(64);
        assert!(execute(&changed, false, &manager, &probe(&fixture)).is_err());
        let mut changed = permit.clone();
        changed.token = "b".repeat(64);
        assert!(execute(&changed, false, &manager, &probe(&fixture)).is_err());
        assert!(
            manager
                .actions
                .lock()
                .map_err(|_| "fixture lock")?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn forged_home_and_legacy_selector_never_reach_the_manager() -> TestResult {
        let fixture = Fixture::new()?;
        let permit = fixture.prepare()?;
        let manager = Manager::new(&permit);
        let mut forged = permit.clone();
        forged.plan.home = fixture.root.join("unenrolled");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&forged.plan.home)?;
        assert!(execute(&forged, false, &manager, &probe(&fixture)).is_err());
        assert!(!forged.plan.home.join("run").exists());
        let uid = fs::metadata(fixture.paths.home())?.uid();
        let mut selector =
            crate::migrate::selector::load(fixture.paths.home(), uid)?.ok_or("selector missing")?;
        selector.engine = "legacy".into();
        crate::migrate::selector::save(fixture.paths.home(), &selector)?;
        assert!(execute(&permit, false, &manager, &probe(&fixture)).is_err());
        assert!(
            manager
                .actions
                .lock()
                .map_err(|_| "fixture lock")?
                .is_empty()
        );
        Ok(())
    }

    struct ReplyRunner(Vec<u8>);
    impl Runner for ReplyRunner {
        fn run(&self, _: &SshRoute, _: &str, _: &[u8]) -> Result<Vec<u8>, ErrorRecord> {
            Ok(self.0.clone())
        }
    }
    #[test]
    fn legacy_installation_remedy_is_offline_migration() -> TestResult {
        let route = SshRoute {
            executable: "/fixture/ssh".into(),
            alias: "box-b".into(),
            options: Vec::new(),
            binary: String::new(),
        };
        let target = Target {
            platform: super::super::Platform::LinuxIntel,
            home: "/fixture/worker".into(),
        };
        let legacy = airship_protocol::public::Envelope::success(
            "version",
            "box-b",
            json!({"version":"1.0.0","python":"3","zipapp":true}),
        );
        let response = format!("{}\n{}", "a".repeat(64), serde_json::to_string(&legacy)?);
        let failure = installed(&ReplyRunner(response.into_bytes()), &route, &target)
            .err()
            .ok_or("expected migration refusal")?;
        assert_eq!(failure.code, "migration_required");
        assert_eq!(failure.hint.as_deref(), Some("airship migrate check"));
        assert!(
            installed(&ReplyRunner(b"absent\n".to_vec()), &route, &target)
                .map_err(|e| io::Error::other(e.message))?
                .is_none()
        );
        Ok(())
    }
}
