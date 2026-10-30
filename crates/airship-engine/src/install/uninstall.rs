use super::{manager, publish, *};
use crate::{operations::InspectionScope, paths::OwnerLock};
use rusqlite::{TransactionBehavior, params};
use std::os::unix::fs::MetadataExt;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Directory {
    path: PathBuf,
    device: u64,
    inode: u64,
    uid: u32,
}
impl Directory {
    fn capture(path: PathBuf) -> storage::Result<Option<Self>> {
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => Ok(Some(Self {
                path,
                device: m.dev(),
                inode: m.ino(),
                uid: m.uid(),
            })),
            Ok(_) => Err(storage::Error::InvalidRequest("uninstall_directory")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    fn verify(&self) -> storage::Result<()> {
        let m = fs::symlink_metadata(&self.path)?;
        if !m.is_dir()
            || m.file_type().is_symlink()
            || (m.dev(), m.ino(), m.uid()) != (self.device, self.inode, self.uid)
        {
            return Err(storage::Error::RevisionChanged);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    pub keep_data: bool,
    home: Directory,
    directories: Vec<Directory>,
    pub removed: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
}
impl Plan {
    pub fn finish(&self) -> storage::Result<()> {
        self.home.verify()?;
        for directory in &self.directories {
            directory.verify()?;
        }
        if self.keep_data {
            for directory in &self.directories {
                self.home.verify()?;
                directory.verify()?;
                fs::remove_dir_all(&directory.path)?;
            }
        } else {
            fs::remove_dir_all(&self.home.path)?;
        }
        if let Some(parent) = self.home.path.parent() {
            fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    }
}

pub struct Request {
    pub authorization: Authorization,
    pub keep_data: bool,
    pub dry_run: bool,
}

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS uninstall_maintenance(singleton INTEGER PRIMARY KEY CHECK(singleton=1),plan TEXT NOT NULL,phase TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS uninstall_effects(path TEXT PRIMARY KEY,digest TEXT NOT NULL,phase TEXT NOT NULL);
";

pub fn pending(home: &Path) -> storage::Result<bool> {
    let database = home.join("state/control.sqlite3");
    if !database.exists() {
        return Ok(false);
    }
    let connection = Connection::open_with_flags(
        database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let exists: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='uninstall_maintenance')", [], |r| r.get(0))?;
    if !exists {
        return Ok(false);
    }
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM uninstall_maintenance WHERE phase IN ('intent','ready'))",
        [],
        |r| r.get(0),
    )?)
}

pub(crate) fn apply(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    request: Request,
    now: u64,
) -> storage::Result<Result<(Value, Option<Plan>), ErrorRecord>> {
    owner.validate()?;
    if !matches!(request.authorization.inspect, InspectionScope::External) {
        return Err(storage::Error::Refused);
    }
    let revision: u64 = connection.query_row(
        "SELECT policy_revision FROM meta WHERE singleton=1",
        [],
        |r| crate::storage::unsigned(r, 0),
    )?;
    if revision != request.authorization.policy_revision {
        return Err(storage::Error::RevisionChanged);
    }
    let running: Vec<String> = connection
        .prepare(
            "SELECT name FROM units WHERE closed IS NULL AND phase NOT IN ('stopped','closed')",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !running.is_empty() {
        let mut error = document::error(
            "units_running",
            "stop and archive units with --stop-units before uninstalling",
        );
        error.details = json!({"units":running});
        return Ok(Err(error));
    }
    let active = crate::moves::store::apply(connection, crate::moves::Request::Active, now)?;
    if matches!(active, crate::moves::Reply::Active(true)) {
        return Ok(Err(document::error(
            "move_in_progress",
            "resolve active moves before uninstalling",
        )));
    }
    for name in ["worktrees", "moves"] {
        let path = paths.home().join(name);
        if path.exists() && fs::read_dir(path)?.next().is_some() {
            return Ok(Err(ErrorRecord::not_implemented(
                "uninstall preservation of retained worktrees and move artifacts",
            )));
        }
    }
    let saved: Option<String> = connection
        .query_row(
            "SELECT content FROM installation WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let state: State = saved
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or_default();
    let mut removed = Vec::new();
    let mut kept = Vec::new();
    let mut effects = Vec::new();
    for registration in &state.outside {
        publish::parents(&registration.path, false)?;
        let bytes = publish::source(&registration.path, fs::metadata(paths.home())?.uid())?;
        match bytes {
            None => {}
            Some(bytes) if manager::digest(&bytes) == registration.digest => {
                removed.push(registration.path.clone());
                effects.push(registration.clone());
            }
            Some(_) => kept.push(registration.path.clone()),
        }
    }
    let plan = Plan {
        keep_data: request.keep_data,
        home: Directory::capture(paths.home().to_path_buf())?
            .ok_or(storage::Error::RevisionChanged)?,
        directories: ["bin", "lib", "run"]
            .into_iter()
            .map(|name| Directory::capture(paths.home().join(name)))
            .collect::<storage::Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect(),
        removed,
        kept,
    };
    let data = json!({"dry_run":request.dry_run,"keep_data":request.keep_data,"files_outside_home":plan.removed,"kept":plan.kept,"maintenance":!request.dry_run});
    if request.dry_run {
        return Ok(Ok((data, None)));
    }
    if effects.iter().any(|r| r.label != "terminfo") {
        manager::refuse_test_services()?;
        return Ok(Err(ErrorRecord::not_implemented(
            "registered service uninstall maintenance handoff",
        )));
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute("INSERT INTO uninstall_maintenance VALUES(1,?1,'intent') ON CONFLICT(singleton) DO UPDATE SET plan=excluded.plan,phase='intent'", [serde_json::to_string(&plan)?])?;
    for registration in &effects {
        transaction.execute("INSERT INTO uninstall_effects VALUES(?1,?2,'intent') ON CONFLICT(path) DO UPDATE SET digest=excluded.digest,phase='intent'", params![registration.path.to_string_lossy(),registration.digest])?;
    }
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'install.uninstall_intent','installation',1,'public',?2,?3)", params![crate::operations::random_hex(16)?,data.to_string(),crate::storage::db(now)?])?;
    transaction.commit()?;
    for registration in effects {
        owner.validate()?;
        publish::parents(&registration.path, false)?;
        if let Some(bytes) = publish::source(&registration.path, plan.home.uid)? {
            if manager::digest(&bytes) != registration.digest {
                return Err(storage::Error::RevisionChanged);
            }
            fs::remove_file(&registration.path)?;
            if let Some(parent) = registration.path.parent() {
                fs::File::open(parent)?.sync_all()?;
            }
        }
        connection.execute(
            "UPDATE uninstall_effects SET phase='applied' WHERE path=?1",
            [registration.path.to_string_lossy().as_ref()],
        )?;
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute(
        "UPDATE uninstall_maintenance SET phase='ready' WHERE singleton=1",
        [],
    )?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'install.uninstall_ready','installation',1,'public','{}',?2)", params![crate::operations::random_hex(16)?,crate::storage::db(now)?])?;
    transaction.commit()?;
    Ok(Ok((data, Some(plan))))
}

pub fn preview(
    home: &Path,
    keep_data: bool,
    stop_units: bool,
) -> storage::Result<Result<Value, ErrorRecord>> {
    let database = home.join("state/control.sqlite3");
    if !database.exists() {
        return Ok(Ok(
            json!({"dry_run":true,"keep_data":keep_data,"files_outside_home":[],"stop_units":[]}),
        ));
    }
    let mut connection = Connection::open_with_flags(
        database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let live = connection
        .prepare(
            "SELECT name FROM units WHERE closed IS NULL AND phase NOT IN ('stopped','closed')",
        )?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !live.is_empty() && !stop_units {
        return Ok(Err(document::error(
            "units_running",
            "uninstall requires --stop-units while units exist",
        )));
    }
    if matches!(
        crate::moves::store::apply(&mut connection, crate::moves::Request::Active, 0)?,
        crate::moves::Reply::Active(true)
    ) {
        return Ok(Err(document::error(
            "move_in_progress",
            "resolve active moves before uninstalling",
        )));
    }
    Ok(Ok(
        json!({"dry_run":true,"keep_data":keep_data,"files_outside_home":super::state(home)?.map(|s| s.outside).unwrap_or_default(),"stop_units":live}),
    ))
}
