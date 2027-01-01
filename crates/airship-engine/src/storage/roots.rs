use super::*;
use crate::identity::{NativeStartIdentity, PeerEvidence, ProcessInspector};
use crate::units::store::START_MATCH;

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

fn start_key(start: &NativeStartIdentity) -> String {
    match start {
        NativeStartIdentity::LinuxTicks(ticks) => format!("ticks:{ticks}"),
        NativeStartIdentity::MacOs {
            seconds,
            microseconds,
        } => format!("time:{seconds}:{microseconds}"),
    }
}

impl LaunchRoot {
    pub fn from_managed(root: &crate::identity::ManagedRoot, gid: u32, created_at: u64) -> Self {
        Self {
            launch_id: root.launch_id.clone(),
            unit_id: root.unit_id.clone(),
            pid: root.process.pid,
            native_start: start_key(&root.process.start),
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

fn checked_reader(
    home: &std::path::Path,
    uid: u32,
) -> Result<Option<(Connection, Option<std::fs::File>)>> {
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
    exists.then(|| identity_reader(home, &database)).transpose()
}

#[cfg(test)]
pub(crate) fn read_launch_roots(home: &std::path::Path, uid: u32) -> Result<Vec<LaunchRoot>> {
    let Some((connection, _idle)) = checked_reader(home, uid)? else {
        return Ok(Vec::new());
    };
    load_launch_roots(&connection)
}

pub fn read_peer_roots(
    home: &std::path::Path,
    uid: u32,
    keys: &ProcessKeys,
) -> Result<Vec<LaunchRoot>> {
    let Some((connection, _idle)) = checked_reader(home, uid)? else {
        return Ok(Vec::new());
    };
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='launch_roots')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(Vec::new());
    }
    let transaction = connection.unchecked_transaction()?;
    let mut roots = Vec::new();
    let mut bytes = 0;
    for (pid, boot, start) in &keys.0 {
        let filter = if start.is_some() {
            START_MATCH
        } else {
            "?3 IS NULL LIMIT 1"
        };
        let mut statement = transaction.prepare_cached(&format!(
            "SELECT launch_id,unit_id,pid,native_start,boot_id,uid,gid,restrictions,created_at
             FROM launch_roots WHERE pid=?1 AND boot_id=?2 AND {filter}"
        ))?;
        let mut rows = statement.query(params![pid, boot, start])?;
        while let Some(row) = rows.next()? {
            if roots.len() >= 10000 {
                return Err(Error::StoreBusy);
            }
            roots.push(launch_root(row, 0, &mut bytes)?);
        }
    }
    Ok(roots)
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
    let connection = Connection::open_with_flags(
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
    let mut statement = connection.prepare_cached(
        "SELECT launch_id,unit_id,pid,native_start,boot_id,uid,gid,restrictions,created_at
         FROM launch_roots WHERE launch_id=?1 AND unit_id=?2",
    )?;
    let mut rows = statement.query([launch, unit])?;
    rows.next()?
        .map(|row| launch_root(row, 0, &mut 0))
        .transpose()
}

#[cfg(test)]
pub(crate) fn load_launch_roots(connection: &Connection) -> Result<Vec<LaunchRoot>> {
    select_roots(connection, "")
}

pub(crate) fn verification_launches(connection: &Connection) -> Result<Vec<LaunchRoot>> {
    select_roots(
        connection,
        "WHERE launch_id IN (SELECT launch_id FROM verification_launches)",
    )
}

fn select_roots(connection: &Connection, filter: &str) -> Result<Vec<LaunchRoot>> {
    let mut statement = connection.prepare(&format!("SELECT launch_id,unit_id,pid,native_start,boot_id,uid,gid,restrictions,created_at FROM launch_roots {filter} ORDER BY launch_id LIMIT 10001"))?;
    let mut rows = statement.query([])?;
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
    let Some((mut connection, _idle)) = checked_reader(home, uid)? else {
        return Ok(Vec::new());
    };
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

#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProcessKeys(pub(super) Vec<(u32, String, Option<String>)>);

impl ProcessKeys {
    pub fn new(evidence: &PeerEvidence, inspector: &impl ProcessInspector) -> Self {
        let mut keys = Vec::new();
        for process in &evidence.ancestry {
            let id = &process.identity;
            keys.push((id.pid, id.boot_id.clone(), Some(start_key(&id.start))));
        }
        for boundary in evidence.other_accounts.iter().chain(&evidence.boundary) {
            let id = &boundary.identity;
            let start = inspector
                .inspect_metadata(id.pid)
                .ok()
                .map(|p| start_key(&p.identity.start));
            keys.push((id.pid, id.boot_id.clone(), start));
        }
        Self(keys)
    }

    pub(super) fn bytes(&self) -> usize {
        self.0
            .iter()
            .map(|(_, boot, start)| 64 + boot.len() + start.as_ref().map_or(0, String::len))
            .sum()
    }

    pub(super) fn closed_launch(&self, connection: &Connection) -> Result<bool> {
        for (pid, boot, start) in &self.0 {
            let filter = if start.is_some() {
                START_MATCH
            } else {
                "?3 IS NULL"
            };
            let mut query = connection.prepare_cached(&format!(
                "SELECT EXISTS(
                   SELECT 1 FROM launch_roots p CROSS JOIN units u ON u.id=p.unit_id
                   WHERE p.pid=?1 AND p.boot_id=?2 AND {filter} AND u.closed IS NOT NULL
                   UNION ALL
                   SELECT 1 FROM unit_stop_processes p CROSS JOIN (SELECT launch_id,unit_id FROM launch_roots) r ON r.launch_id=p.launch
                   CROSS JOIN units u ON u.id=r.unit_id
                   WHERE p.pid=?1 AND p.boot_id=?2 AND {filter} AND u.closed IS NOT NULL
                )"
            ))?;
            if query.query_row(params![pid, boot, start], |row| row.get(0))? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
