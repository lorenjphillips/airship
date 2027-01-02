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
    #[serde(default)]
    pub tmux: Option<crate::host::tmux::Teardown>,
    home: Directory,
    directories: Vec<Directory>,
    pub removed: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
    #[serde(default)]
    pub preserved_work: Vec<PathBuf>,
}
impl Plan {
    pub fn finish(&self) -> storage::Result<()> {
        self.home.verify()?;
        for directory in &self.directories {
            directory.verify()?;
        }
        if self.preserved_work.contains(&self.home.path) {
            return Ok(());
        }
        if self.keep_data {
            for directory in &self.directories {
                if self.preserved_work.contains(&directory.path) {
                    continue;
                }
                self.home.verify()?;
                directory.verify()?;
                fs::remove_dir_all(&directory.path)?;
            }
        } else if self.preserved_work.is_empty() {
            fs::remove_dir_all(&self.home.path)?;
        } else {
            for entry in fs::read_dir(&self.home.path)? {
                let path = entry?.path();
                if self.preserved_work.contains(&path) {
                    continue;
                }
                self.home.verify()?;
                let metadata = fs::symlink_metadata(&path)?;
                if metadata.is_dir() && !metadata.file_type().is_symlink() {
                    fs::remove_dir_all(path)?;
                } else {
                    fs::remove_file(path)?;
                }
            }
            if fs::read_dir(&self.home.path)?.next().is_none() {
                fs::remove_dir(&self.home.path)?;
            }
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
    pub tmux: Option<crate::host::tmux::Teardown>,
}

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS uninstall_maintenance(singleton INTEGER PRIMARY KEY CHECK(singleton=1),plan TEXT NOT NULL,phase TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS uninstall_effects(path TEXT PRIMARY KEY,digest TEXT NOT NULL,phase TEXT NOT NULL);
";

pub fn pending(home: &Path) -> storage::Result<bool> {
    Ok(maintenance_phase(home)?.is_some())
}

pub fn completed(home: &Path) -> storage::Result<bool> {
    Ok(maintenance_phase(home)?.as_deref() == Some("completed"))
}

fn maintenance_phase(home: &Path) -> storage::Result<Option<String>> {
    let database = home.join("state/control.sqlite3");
    if !database.exists() {
        return Ok(None);
    }
    let connection = crate::storage::open_connection(
        database,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let exists: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='uninstall_maintenance')", [], |r| r.get(0))?;
    if !exists {
        return Ok(None);
    }
    Ok(connection
        .query_row(
            "SELECT phase FROM uninstall_maintenance WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()?)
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
    let preserved_work = preserved_work(connection, paths.home())?;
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
        tmux: request.tmux,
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
        preserved_work,
    };
    let data = json!({"dry_run":request.dry_run,"keep_data":request.keep_data,"files_outside_home":plan.removed,"kept":plan.kept,"preserved_work":plan.preserved_work,"preservation_reason":"repository cleanliness and reachability are not proven; work and refs retained","maintenance":!request.dry_run,"completed":false});
    if request.dry_run {
        return Ok(Ok((data, None)));
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute("INSERT INTO uninstall_maintenance VALUES(1,?1,'intent') ON CONFLICT(singleton) DO UPDATE SET plan=excluded.plan,phase='intent'", [serde_json::to_string(&plan)?])?;
    for registration in &effects {
        transaction.execute("INSERT INTO uninstall_effects VALUES(?1,?2,'intent') ON CONFLICT(path) DO UPDATE SET digest=excluded.digest,phase='intent'", params![registration.path.to_string_lossy(),registration.digest])?;
    }
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'install.uninstall_intent','installation',1,'public',?2,?3)", params![crate::operations::random_hex(16)?,data.to_string(),crate::storage::db(now)?])?;
    transaction.commit()?;
    Ok(Ok((data, Some(plan))))
}

pub fn complete(paths: &Paths, manager: &dyn manager::ServiceManager) -> storage::Result<Value> {
    let owner = paths.acquire_owner()?;
    owner.validate()?;
    let connection =
        crate::storage::open_connection(paths.database(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let (bytes, phase): (String, String) = connection.query_row(
        "SELECT plan,phase FROM uninstall_maintenance WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if !["intent", "ready"].contains(&phase.as_str()) {
        return Err(storage::Error::RevisionChanged);
    }
    let plan: Plan = serde_json::from_str(&bytes)?;
    plan.home.verify()?;
    for directory in &plan.directories {
        directory.verify()?;
    }
    let state = super::state(paths.home())?.unwrap_or_default();
    let effects = state
        .outside
        .iter()
        .filter(|r| plan.removed.contains(&r.path))
        .collect::<Vec<_>>();
    if effects.iter().any(|r| r.label != "terminfo") {
        manager.preflight()?;
    }
    if let Some(tmux) = &plan.tmux {
        tmux.verify_empty()
            .map_err(|_| storage::Error::RevisionChanged)?;
    }
    for registration in effects.iter().filter(|r| r.label.contains("tmux")) {
        let definition = manager::OwnedDefinition {
            path: registration.path.clone(),
            digest: registration.digest.clone(),
            label: registration.label.clone(),
            uid: plan.home.uid,
            backend: if cfg!(target_os = "macos") {
                manager::Backend::Launchd
            } else {
                manager::Backend::Systemd
            },
        };
        definition.validate()?;
        let observed = manager.inspect(&definition)?;
        verify_registration(&definition, &observed, plan.tmux.as_ref())?;
        if observed.loaded || observed.enabled {
            manager.request(definition, manager::Action::Quiesce)?;
        }
    }
    if let Some(tmux) = &plan.tmux {
        tmux.finish().map_err(|_| storage::Error::RevisionChanged)?;
    }
    let mut effects = effects;
    effects.sort_by_key(|r| r.label.contains("tmux"));
    for registration in effects {
        owner.validate()?;
        publish::parents(&registration.path, false)?;
        if let Some(bytes) = publish::source(&registration.path, plan.home.uid)? {
            if manager::digest(&bytes) != registration.digest {
                return Err(storage::Error::RevisionChanged);
            }
            if registration.label != "terminfo" {
                let definition = manager::OwnedDefinition {
                    path: registration.path.clone(),
                    digest: registration.digest.clone(),
                    label: registration.label.clone(),
                    uid: plan.home.uid,
                    backend: if cfg!(target_os = "macos") {
                        manager::Backend::Launchd
                    } else {
                        manager::Backend::Systemd
                    },
                };
                let observed = manager.inspect(&definition)?;
                verify_registration(&definition, &observed, plan.tmux.as_ref())?;
                if observed.loaded || observed.enabled {
                    manager.request(definition.clone(), manager::Action::Unregister)?;
                    if definition.backend == manager::Backend::Systemd && observed.active {
                        manager.request(definition.clone(), manager::Action::Stop)?;
                    }
                }
                let completed = manager.inspect(&definition)?;
                if completed.active || completed.enabled {
                    return Err(storage::Error::RevisionChanged);
                }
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
    connection.execute(
        "UPDATE uninstall_maintenance SET phase='ready' WHERE singleton=1",
        [],
    )?;
    connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    owner.validate()?;
    if plan.keep_data {
        plan.finish()?;
        connection.execute(
            "UPDATE uninstall_maintenance SET phase='completed' WHERE singleton=1",
            [],
        )?;
        connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")?;
        drop(connection);
    } else {
        drop(connection);
        plan.finish()?;
    }
    Ok(
        json!({"completed":true,"keep_data":plan.keep_data,"files_outside_home":plan.removed,"kept":plan.kept,"preserved_work":plan.preserved_work,"preservation_reason":"repository cleanliness and reachability are not proven; work and refs retained"}),
    )
}

fn preserved_work(connection: &Connection, home: &Path) -> storage::Result<Vec<PathBuf>> {
    let mut preserved_work = Vec::new();
    for name in ["worktrees", "moves"] {
        let path = home.join(name);
        if let Some(directory) = Directory::capture(path.clone())? {
            directory.verify()?;
            if fs::read_dir(&path)?.next().is_some() {
                preserved_work.push(path);
            }
        }
    }
    let document =
        Document::load(home).map_err(|_| storage::Error::InvalidRequest("uninstall config"))?;
    let host: String = connection.query_row(
        "SELECT host_identity FROM meta WHERE singleton=1",
        [],
        |r| r.get(0),
    )?;
    let mut candidates = Vec::new();
    if let Some(root) = document.raw["hosts"][&host]["worktree_root"].as_str() {
        candidates.push(PathBuf::from(root));
    }
    let rows = connection
        .prepare("SELECT json_extract(spec,'$.cwd') FROM units UNION SELECT cwd FROM unit_history")?
        .query_map([], |r| r.get::<_, Option<String>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    candidates.extend(rows.into_iter().flatten().map(PathBuf::from));
    for path in candidates {
        let path = match path.canonicalize() {
            Ok(path) => path,
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => continue,
            Err(failure) => return Err(failure.into()),
        };
        if let Ok(relative) = path.strip_prefix(home) {
            let protected = relative
                .components()
                .next()
                .map(|part| home.join(part.as_os_str()))
                .unwrap_or_else(|| home.to_path_buf());
            if protected.exists() && !preserved_work.contains(&protected) {
                preserved_work.push(protected);
            }
        } else if path.exists() && !preserved_work.contains(&path) {
            preserved_work.push(path);
        }
    }
    Ok(preserved_work)
}

fn verify_registration(
    definition: &manager::OwnedDefinition,
    observed: &manager::Inspection,
    tmux: Option<&crate::host::tmux::Teardown>,
) -> storage::Result<()> {
    if observed.loaded
        && (!observed.definition_current
            || observed.loaded_path.as_ref() != Some(&definition.path)
            || observed.owner_uid != Some(definition.uid))
    {
        return Err(storage::Error::RevisionChanged);
    }
    if definition.label.contains("tmux")
        && observed.pid.is_some()
        && observed.pid != tmux.map(|record| record.server_pid())
    {
        return Err(storage::Error::RevisionChanged);
    }
    Ok(())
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
    let mut connection = crate::storage::open_connection(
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
        json!({"dry_run":true,"keep_data":keep_data,"files_outside_home":super::state(home)?.map(|s| s.outside).unwrap_or_default(),"stop_units":live,"preserved_work":preserved_work(&connection,home)?,"preservation_reason":"repository cleanliness and reachability are not proven; work and refs retained"}),
    ))
}
