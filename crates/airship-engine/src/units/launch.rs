use super::*;
use crate::{
    host::{
        process::{NativeProcessInspector, ProcessInspector},
        tmux::{self, ManagedServer},
    },
    identity::{ManagedRoot, Restrictions},
    paths::Paths,
    runtimes::{LaunchPlan, Runtime},
};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
    sync::{Arc, RwLock},
};

fn failure(value: impl std::fmt::Display) -> storage::Error {
    storage::Error::Io(io::Error::other(value.to_string()))
}
fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}
fn directory(path: &Path, uid: u32) -> storage::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != uid
        || metadata.mode() & 0o077 != 0
    {
        return Err(storage::Error::InvalidRequest("launch_directory"));
    }
    Ok(())
}
fn durable(path: &Path, text: &[u8]) -> storage::Result<()> {
    let temporary = path.with_extension(format!("tmp-{}", crate::operations::random_hex(6)?));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(text)?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    fs::File::open(
        path.parent()
            .ok_or(storage::Error::InvalidRequest("launch_file"))?,
    )?
    .sync_all()?;
    Ok(())
}

pub struct Prepared {
    pub argv: Vec<String>,
}
impl Prepared {
    pub fn validate(
        paths: &Paths,
        name: &str,
        launch: &str,
        spec: &Spec,
        runtime: &dyn Runtime,
        resume: bool,
    ) -> Result<Option<String>, crate::runtimes::AdapterError> {
        let mut input = spec.launch.clone();
        input.unit_dir = paths
            .home()
            .join("units")
            .join(name)
            .join(launch)
            .display()
            .to_string();
        input.env.insert("AIRSHIP_LAUNCH".into(), launch.into());
        input.resume_id = resume.then(|| spec.launch.session_id.clone()).flatten();
        if resume {
            runtime.resume(&input)
        } else {
            runtime.launch(&input)
        }
        .map(|plan| plan.session_id)
    }
    pub fn build(
        paths: &Paths,
        name: &str,
        launch: &str,
        spec: &Spec,
        runtime: &dyn Runtime,
        resume: bool,
    ) -> storage::Result<Self> {
        if !valid_name(name)
            || launch.len() != 32
            || !launch.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(storage::Error::InvalidRequest("launch"));
        }
        paths.validate()?;
        let uid = fs::metadata(paths.home())?.uid();
        let units = paths.home().join("units");
        directory(&units, uid)?;
        let unit = units.join(name);
        directory(&unit, uid)?;
        let root = unit.join(launch);
        directory(&root, uid)?;
        let mut launch_spec = spec.launch.clone();
        launch_spec.unit_dir = root.display().to_string();
        launch_spec
            .env
            .insert("AIRSHIP_LAUNCH".into(), launch.into());
        launch_spec.resume_id = resume.then(|| spec.launch.session_id.clone()).flatten();
        let plan = if resume {
            runtime.resume(&launch_spec)
        } else {
            runtime.launch(&launch_spec)
        }
        .map_err(failure)?;
        Self::stage(&root, &spec.cwd, launch, plan)
    }
    fn stage(root: &Path, cwd: &str, launch: &str, plan: LaunchPlan) -> storage::Result<Self> {
        if plan.argv.is_empty()
            || !plan.secret_env.is_empty()
            || plan
                .stdin
                .as_ref()
                .is_some_and(|path| path != "/dev/null" && !plan.files.contains_key(path))
        {
            return Err(storage::Error::InvalidRequest("launch_plan"));
        }
        let mut total = 0;
        for (name, body) in &plan.files {
            total += body.len();
            let path = Path::new(name);
            let relative = path
                .strip_prefix(root)
                .map_err(|_| storage::Error::InvalidRequest("launch_file"))?;
            if total > 16 * 1024 * 1024
                || relative.as_os_str().is_empty()
                || relative
                    .components()
                    .any(|component| !matches!(component, std::path::Component::Normal(_)))
            {
                return Err(storage::Error::InvalidRequest("launch_file"));
            }
            let mut parent = root.to_owned();
            if let Some(ancestors) = relative.parent() {
                for component in ancestors.components() {
                    parent.push(component);
                    directory(&parent, fs::metadata(root)?.uid())?;
                }
            }
            durable(path, body.as_bytes())?;
        }
        let gate = root.join("release");
        nix::unistd::mkfifo(
            &gate,
            nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
        )
        .map_err(io::Error::from)?;
        fs::File::open(root)?.sync_all()?;
        let mut script = format!(
            "IFS= read -r token < {} || exit 125\n[ \"$token\" = {} ] || exit 125\ncd {} || exit 125\nexec /usr/bin/env -i",
            quote(&gate.display().to_string()),
            quote(launch),
            quote(cwd)
        );
        for (key, value) in plan.env {
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                || key.as_bytes()[0].is_ascii_digit()
            {
                return Err(storage::Error::InvalidRequest("launch_environment"));
            }
            script.push(' ');
            script.push_str(&quote(&format!("{key}={value}")));
        }
        for arg in plan.argv {
            script.push(' ');
            script.push_str(&quote(&arg));
        }
        if let Some(stdin) = plan.stdin {
            script.push_str(" < ");
            script.push_str(&quote(&stdin));
        }
        script.push('\n');
        durable(&root.join("launch.sh"), script.as_bytes())?;
        Ok(Self {
            argv: vec![
                "/bin/sh".into(),
                root.join("launch.sh").display().to_string(),
            ],
        })
    }
}

#[derive(Clone)]
pub struct Launcher {
    pub writer: Arc<storage::Writer>,
    pub paths: Paths,
    pub server: ManagedServer,
    pub roots: Arc<RwLock<Vec<ManagedRoot>>>,
}
impl Launcher {
    fn request(&self, request: Request) -> storage::Result<Reply> {
        match self
            .writer
            .submit_blocking(storage::DbRequest::Units(request))?
        {
            storage::DbReply::Units(reply) => Ok(reply),
            _ => Err(storage::Error::Closed),
        }
    }
    fn mark(&self, unit: &Unit, phase: &str, diagnostic: Option<String>) -> storage::Result<()> {
        self.request(Request::Transition {
            unit: unit.id.clone(),
            operation: unit.operation_id.clone(),
            phase: phase.into(),
            diagnostic,
        })
        .map(|_| ())
    }
    fn release(&self, unit: &Unit) -> storage::Result<()> {
        self.paths.validate()?;
        let gate = self
            .paths
            .home()
            .join("units")
            .join(&unit.name)
            .join(&unit.launch_id)
            .join("release");
        let metadata = fs::symlink_metadata(&gate)?;
        if metadata.file_type().is_symlink() {
            return Err(storage::Error::InvalidRequest("launch_gate"));
        }
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut file = loop {
            match OpenOptions::new()
                .write(true)
                .custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits())
                .open(&gate)
            {
                Ok(file) => break file,
                Err(error)
                    if error.raw_os_error() == Some(nix::errno::Errno::ENXIO as i32)
                        && std::time::Instant::now() < until =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10))
                }
                Err(error) => return Err(error.into()),
            }
        };
        file.write_all(format!("{}\n", unit.launch_id).as_bytes())?;
        Ok(())
    }
    fn receipt(&self, unit: &Unit, launch: &Launch, release: bool) -> storage::Result<()> {
        if self.server.launch_receipt(&unit.name).map_err(failure)? != unit.launch_id {
            return Err(storage::Error::RevisionChanged);
        }
        let rows = self.server.read().panes().map_err(failure)?;
        let matches: Vec<_> = rows
            .iter()
            .filter(|pane| pane.session == unit.name)
            .collect();
        if matches.len() != 1 {
            return Err(storage::Error::RevisionChanged);
        }
        let pane = matches[0];
        if unit.pane.as_ref().is_some_and(|id| id != &pane.id) {
            return Err(storage::Error::RevisionChanged);
        }
        if pane.dead {
            return Err(storage::Error::RevisionChanged);
        }
        let process = NativeProcessInspector.inspect(pane.pid)?;
        if let Some(root) = &launch.root {
            if root.managed()?.process != process.identity {
                return Err(storage::Error::RevisionChanged);
            }
        } else if !release {
            return Err(storage::Error::RevisionChanged);
        }
        self.server
            .own(
                &pane.id,
                &unit.name,
                &unit.launch_id,
                process.identity.clone(),
            )
            .map_err(failure)?;
        let managed = ManagedRoot {
            process: process.identity,
            unit_id: unit.id.clone(),
            launch_id: unit.launch_id.clone(),
            restrictions: Restrictions {
                capabilities: Some(unit.spec.capabilities.clone()),
                oneshot: unit.spec.oneshot,
                read_only: false,
            },
            known_descendants: Vec::new(),
        };
        let root = LaunchRoot::from_managed(&managed, process.gid, unit.started);
        if launch.root.is_none() || unit.phase != "live" {
            self.request(Request::Receipt {
                launch: unit.launch_id.clone(),
                pane: pane.id.clone(),
                root,
            })?;
        }
        {
            let mut roots = self.roots.write().map_err(|_| storage::Error::Closed)?;
            if !roots.iter().any(|root| root.launch_id == managed.launch_id) {
                roots.push(managed);
            }
        }
        if release {
            self.release(unit)?;
        }
        if release || unit.phase != "live" {
            self.request(Request::Released {
                launch: unit.launch_id.clone(),
            })?;
        }
        Ok(())
    }
    pub fn spawn(&self, unit: &Unit, launch: &Launch, prepared: Prepared) -> storage::Result<()> {
        let record = |identity| {
            let managed = ManagedRoot {
                process: identity,
                unit_id: unit.id.clone(),
                launch_id: unit.launch_id.clone(),
                restrictions: Restrictions::default(),
                known_descendants: Vec::new(),
            };
            self.request(Request::Client {
                launch: unit.launch_id.clone(),
                root: LaunchRoot::from_managed(&managed, 0, unit.started),
            })
            .map(|_| ())
            .map_err(|_| tmux::Error::Invalid("launch client persistence failed"))
        };
        let spawned = if let Some(previous) = &launch.previous {
            self.server.respawn_stopped(
                unit.pane
                    .as_deref()
                    .ok_or(storage::Error::InvalidRequest("pane"))?,
                &unit.name,
                previous,
                &unit.launch_id,
                &prepared.argv,
                record,
            )
        } else {
            self.server
                .new_session_recorded(&unit.name, &unit.launch_id, &prepared.argv, record)
        };
        let receipt = self.receipt(unit, launch, true);
        if receipt.is_err() {
            self.mark(
                unit,
                "launch_unknown",
                Some(format!(
                    "Launch outcome is unknown; inspect the unit before restart. {}",
                    spawned
                        .err()
                        .map(|error| error.to_string())
                        .unwrap_or_default()
                )),
            )?;
        }
        receipt
    }
    pub fn stop(&self, unit: &Unit) -> storage::Result<()> {
        let pane_id = unit
            .pane
            .as_deref()
            .ok_or(storage::Error::RevisionChanged)?;
        if self.server.launch_receipt(&unit.name).map_err(failure)? != unit.launch_id {
            return Err(storage::Error::RevisionChanged);
        }
        let row = self
            .server
            .read()
            .panes()
            .map_err(failure)?
            .into_iter()
            .find(|pane| {
                pane.id == pane_id
                    && pane.session == unit.name
                    && pane.launch == unit.launch_id
                    && pane.unit == unit.name
            })
            .ok_or(storage::Error::RevisionChanged)?;
        if !row.dead {
            let roots = self.roots.read().map_err(|_| storage::Error::Closed)?;
            let root = roots
                .iter()
                .find(|root| root.launch_id == unit.launch_id && root.unit_id == unit.id)
                .ok_or(storage::Error::RevisionChanged)?
                .clone();
            drop(roots);
            let owned = self
                .server
                .own(pane_id, &unit.name, &unit.launch_id, root.process)
                .map_err(failure)?;
            self.server.stop(&owned).map_err(failure)?;
        }
        self.mark(unit, "stopped", None)
    }
    pub fn close(&self, unit: &Unit) -> storage::Result<()> {
        self.stop(unit)?;
        self.server
            .close_stopped(
                unit.pane
                    .as_deref()
                    .ok_or(storage::Error::RevisionChanged)?,
                &unit.name,
                &unit.launch_id,
            )
            .map_err(failure)?;
        self.mark(unit, "closed", None)
    }
    pub fn reconcile(&self) -> storage::Result<()> {
        let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
            return Err(storage::Error::Closed);
        };
        for unit in snapshot.units.iter().filter(|unit| unit.closed.is_none()) {
            let Some(launch) = snapshot
                .launches
                .iter()
                .find(|launch| launch.id == unit.launch_id)
            else {
                return Err(storage::Error::SchemaMismatch);
            };
            if unit.phase == "stopped" {
                continue;
            }
            let result = (|| {
                let stamp = self.server.launch_receipt(&unit.name).map_err(failure)?;
                if stamp != unit.launch_id {
                    return Err(storage::Error::RevisionChanged);
                }
                let panes = self.server.read().panes().map_err(failure)?;
                let pane = panes
                    .iter()
                    .find(|pane| pane.session == unit.name)
                    .ok_or(storage::Error::RevisionChanged)?;
                if pane.dead
                    && unit.pane.as_ref() == Some(&pane.id)
                    && pane.launch == unit.launch_id
                    && pane.unit == unit.name
                {
                    return self.mark(unit, "stopped", None);
                }
                self.receipt(unit, launch, launch.phase != "released")?;
                if unit.phase != "live" && unit.operation_id == launch.operation_id {
                    let command = if launch.previous.is_some() {
                        "restart"
                    } else {
                        "start"
                    };
                    let result = if command == "start" {
                        let Reply::Snapshot(current) = self.request(Request::Read)? else {
                            return Err(storage::Error::Closed);
                        };
                        super::start_result(
                            current
                                .units
                                .iter()
                                .find(|saved| saved.id == unit.id)
                                .ok_or(storage::Error::NotFound)?,
                        )
                    } else {
                        serde_json::json!({"unit":format!("{}:{}",unit.host,unit.name),"session_id":unit.session_id,"resumed":true})
                    };
                    self.request(Request::Complete {
                        unit: unit.id.clone(),
                        operation: unit.operation_id.clone(),
                        command: command.into(),
                        result,
                    })?;
                }
                Ok(())
            })();
            if result.is_err() {
                self.mark(unit,"launch_unknown",Some("Launch evidence is incomplete; inspect the unit before restart. No spawn was retried.".into()))?;
            }
        }
        Ok(())
    }
}
