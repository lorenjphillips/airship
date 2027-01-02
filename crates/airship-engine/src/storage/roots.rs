use super::*;
use std::path::Path;

const LAUNCH_ROOT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchRoot {
    pub launch_id: String,
    pub unit_id: String,
    pub pid: u32,
    pub native_start: String,
    pub boot_id: String,
    pub uid: u32,
    pub gid: u32,
    pub capabilities: Option<std::collections::BTreeSet<String>>,
    pub oneshot: bool,
    pub read_only: bool,
    pub created_at: u64,
}

impl LaunchRoot {
    pub fn from_managed(root: &crate::identity::ManagedRoot, gid: u32, created_at: u64) -> Self {
        use crate::identity::NativeStartIdentity;
        let native_start = match root.process.start {
            NativeStartIdentity::LinuxTicks(ticks) => format!("ticks:{ticks}"),
            NativeStartIdentity::MacOs {
                seconds,
                microseconds,
            } => format!("time:{seconds}:{microseconds}"),
        };
        Self {
            launch_id: root.launch_id.clone(),
            unit_id: root.unit_id.clone(),
            pid: root.process.pid,
            native_start,
            boot_id: root.process.boot_id.clone(),
            uid: root.process.uid,
            gid,
            capabilities: root.restrictions.capabilities.clone(),
            oneshot: root.restrictions.oneshot,
            read_only: root.restrictions.read_only,
            created_at,
        }
    }

    pub fn managed(&self) -> Result<crate::identity::ManagedRoot> {
        use crate::identity::{ManagedRoot, NativeStartIdentity, ProcessIdentity, Restrictions};
        let parts: Vec<_> = self.native_start.split(':').collect();
        let invalid = || Error::InvalidRequest("native_start");
        let start = match parts.as_slice() {
            ["ticks", ticks] => {
                NativeStartIdentity::LinuxTicks(ticks.parse().map_err(|_| invalid())?)
            }
            ["time", seconds, microseconds] => {
                let microseconds: u64 = microseconds.parse().map_err(|_| invalid())?;
                if microseconds >= 1_000_000 {
                    return Err(invalid());
                }
                NativeStartIdentity::MacOs {
                    seconds: seconds.parse().map_err(|_| invalid())?,
                    microseconds,
                }
            }
            _ => return Err(invalid()),
        };
        Ok(ManagedRoot {
            process: ProcessIdentity {
                pid: self.pid,
                start,
                boot_id: self.boot_id.clone(),
                uid: self.uid,
            },
            unit_id: self.unit_id.clone(),
            launch_id: self.launch_id.clone(),
            restrictions: Restrictions {
                capabilities: self.capabilities.clone(),
                oneshot: self.oneshot,
                read_only: self.read_only,
            },
            known_descendants: Vec::new(),
        })
    }
}

pub(super) fn register_launch_root(
    connection: &mut Connection,
    mut root: LaunchRoot,
    now: u64,
) -> Result<()> {
    for value in [&root.launch_id, &root.unit_id] {
        if value.is_empty()
            || value.len() > 128
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            return Err(Error::InvalidRequest("launch_root"));
        }
    }
    if root.pid == 0
        || root.pid > i32::MAX as u32
        || root.boot_id.is_empty()
        || root.boot_id.len() > 128
        || root
            .capabilities
            .as_ref()
            .is_some_and(|caps| caps.len() > 64 || caps.iter().any(|cap| cap.len() > 128))
    {
        return Err(Error::InvalidRequest("launch_root"));
    }
    root.managed()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (count, bytes): (u64, u64) = transaction.query_row("SELECT count(*),coalesce(sum(length(launch_id)+length(unit_id)+length(native_start)+length(boot_id)+length(restrictions)+128),0) FROM launch_roots", [], |row| {
        Ok((unsigned(row, 0)?, unsigned(row, 1)?))
    })?;
    if count >= 10000
        || bytes.saturating_add(serde_json::to_vec(&root)?.len() as u64) > LAUNCH_ROOT_BYTES as u64
    {
        return Err(Error::StoreBusy);
    }
    root.created_at = update_floor(&transaction, now)?;
    transaction.execute(
        "INSERT INTO launch_roots VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            root.launch_id,
            root.unit_id,
            root.pid,
            root.native_start,
            root.boot_id,
            root.uid,
            root.gid,
            serde_json::to_string(&(root.capabilities, root.oneshot, root.read_only))?,
            db(root.created_at)?
        ],
    )?;
    transaction.commit()?;
    Ok(())
}

pub(crate) const PID_LAUNCHES: &str = "SELECT launch_id AS candidate FROM launch_roots WHERE pid IN (SELECT value FROM json_each(?1))
    UNION SELECT launch_id FROM launch_roots WHERE launch_id IS NULL OR typeof(pid)<>'integer' OR pid NOT BETWEEN 0 AND 4294967295";

pub(super) fn existing_database(home: &Path, uid: u32) -> Result<Option<std::path::PathBuf>> {
    use std::os::unix::fs::MetadataExt;
    for path in [home.to_owned(), home.join("state"), home.join("run")] {
        match std::fs::symlink_metadata(&path) {
            Ok(metadata)
                if metadata.is_dir()
                    && !metadata.file_type().is_symlink()
                    && metadata.uid() == uid => {}
            Ok(_) => return Err(crate::paths::Error::InvalidPath.into()),
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {}
            Err(failure) => return Err(failure.into()),
        }
    }
    let database = home.join("state/control.sqlite3");
    let mut exists = false;
    for path in [
        database.clone(),
        home.join("state/control.sqlite3-wal"),
        home.join("state/control.sqlite3-shm"),
    ] {
        match std::fs::symlink_metadata(&path) {
            Ok(metadata)
                if metadata.is_file()
                    && !metadata.file_type().is_symlink()
                    && metadata.uid() == uid
                    && metadata.nlink() == 1 =>
            {
                exists |= path == database;
            }
            Ok(_) => return Err(crate::paths::Error::InvalidPath.into()),
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {}
            Err(failure) => return Err(failure.into()),
        }
    }
    Ok(exists.then_some(database))
}

pub fn read_launch_roots(home: &Path, uid: u32, pids: &[u32]) -> Result<Vec<LaunchRoot>> {
    let Some(database) = existing_database(home, uid)? else {
        return Ok(Vec::new());
    };
    let (connection, _idle) = identity_reader(home, &database)?;
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='launch_roots')",
        [],
        |row| row.get(0),
    )?;
    if exists {
        candidate_roots(&connection, PID_LAUNCHES, &serde_json::to_string(pids)?)
    } else {
        Ok(Vec::new())
    }
}

pub(super) fn identity_reader(
    home: &std::path::Path,
    database: &std::path::Path,
) -> Result<(Connection, Option<std::fs::File>)> {
    let directory = std::fs::File::open(home)?;
    let idle = match directory.try_lock_shared() {
        Ok(()) => Some(directory),
        Err(std::fs::TryLockError::WouldBlock) => None,
        Err(std::fs::TryLockError::Error(failure)) => return Err(failure.into()),
    };
    let mut uri = String::from("file:");
    for byte in database.as_os_str().as_encoded_bytes() {
        use std::fmt::Write;
        write!(&mut uri, "%{byte:02X}").map_err(|_| Error::InvalidRequest("home"))?;
    }
    let checkpointed = match std::fs::metadata(home.join("state/control.sqlite3-wal")) {
        Ok(metadata) => metadata.len() == 0,
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => true,
        Err(failure) => return Err(failure.into()),
    };
    uri.push_str(if idle.is_some() && checkpointed {
        "?mode=ro&immutable=1"
    } else {
        "?mode=ro&readonly_shm=1"
    });
    let connection = open_connection(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )?;
    connection.busy_timeout(Duration::ZERO)?;
    Ok((connection, idle))
}

pub(crate) fn launch_root(
    row: &rusqlite::Row<'_>,
    start: usize,
    bytes: &mut usize,
) -> Result<LaunchRoot> {
    let restrictions: String = row.get(start + 7)?;
    let (capabilities, oneshot, read_only) = serde_json::from_str(&restrictions)?;
    let root = LaunchRoot {
        launch_id: row.get(start)?,
        unit_id: row.get(start + 1)?,
        pid: row.get(start + 2)?,
        native_start: row.get(start + 3)?,
        boot_id: row.get(start + 4)?,
        uid: row.get(start + 5)?,
        gid: row.get(start + 6)?,
        capabilities,
        oneshot,
        read_only,
        created_at: unsigned(row, start + 8)?,
    };
    *bytes += serde_json::to_vec(&root)?.len();
    if *bytes > LAUNCH_ROOT_BYTES {
        return Err(Error::StoreBusy);
    }
    root.managed()?;
    Ok(root)
}

pub(crate) fn load_launch_root(
    connection: &Connection,
    unit: &str,
    launch: &str,
) -> Result<Option<LaunchRoot>> {
    let source = "launch_roots WHERE launch_id=?1 AND unit_id=?2";
    Ok(select_roots(connection, source, [launch, unit])?.pop())
}

#[cfg(test)]
pub(crate) fn load_launch_roots(connection: &Connection) -> Result<Vec<LaunchRoot>> {
    select_roots(connection, "launch_roots", [])
}

pub(crate) fn candidate_roots(
    connection: &Connection,
    launches: &str,
    value: &str,
) -> Result<Vec<LaunchRoot>> {
    let source = format!("({launches}) CROSS JOIN launch_roots ON launch_id IS candidate");
    select_roots(connection, &source, [value])
}

fn select_roots(
    connection: &Connection,
    source: &str,
    args: impl rusqlite::Params,
) -> Result<Vec<LaunchRoot>> {
    let mut statement = connection.prepare_cached(&format!("SELECT launch_id,unit_id,pid,native_start,boot_id,uid,gid,restrictions,created_at FROM {source} ORDER BY launch_id LIMIT 10001"))?;
    let mut rows = statement.query(args)?;
    let mut roots = Vec::new();
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        if roots.len() >= 10000 {
            return Err(Error::StoreBusy);
        }
        roots.push(launch_root(row, 0, &mut bytes)?);
    }
    Ok(roots)
}

pub fn read_helper_roots(
    home: &std::path::Path,
    uid: u32,
) -> Result<Vec<crate::identity::HelperRoot>> {
    read_launch_roots(home, uid, &[])?;
    let database = home.join("state/control.sqlite3");
    if !database.exists() {
        return Ok(Vec::new());
    }
    let (mut connection, _idle) = identity_reader(home, &database)?;
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='framework_jobs')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(Vec::new());
    }
    match crate::framework::jobs::apply(
        &mut connection,
        crate::framework::jobs::Request::Roots,
        SystemClock.now(),
    )? {
        crate::framework::jobs::Reply::Roots(roots) => Ok(std::sync::Arc::unwrap_or_clone(roots)),
        _ => Err(Error::Closed),
    }
}
