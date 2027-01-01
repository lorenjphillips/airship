mod prepare;
mod reconcile;
mod stop;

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
fn terminal_failure(value: tmux::Error) -> storage::Error {
    match value {
        tmux::Error::IdentityChanged => storage::Error::RevisionChanged,
        other => failure(other),
    }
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
    pub provider: Option<crate::runtimes::providers::Binding>,
}
#[derive(Serialize, Deserialize)]
pub(super) struct SavedStopMember {
    pub(super) root: LaunchRoot,
    pub(super) parent: u32,
    pub(super) group: u32,
    pub(super) session: u32,
}

#[derive(Clone)]
pub struct Launcher {
    pub writer: Arc<storage::Writer>,
    pub paths: Paths,
    pub server: ManagedServer,
    pub roots: Arc<RwLock<Vec<ManagedRoot>>>,
}
fn closed_pane_owner<'a>(
    snapshot: &'a Snapshot,
    unit: &Unit,
    panes: &[tmux::Pane],
    lookup: impl FnOnce(&Unit) -> storage::Result<Box<LaunchRecord>>,
) -> storage::Result<Option<(&'a Unit, LaunchRoot)>> {
    let mut named = panes.iter().filter(|pane| pane.session == unit.name);
    let Some(pane) = named.next() else {
        return Ok(None);
    };
    if named.next().is_some() || !pane.dead || pane.unit != unit.name {
        return Err(storage::Error::RevisionChanged);
    }
    let owns_pane = |saved: &Unit| {
        saved.id != unit.id
            && saved.name == unit.name
            && saved.closed.is_some()
            && saved.phase == "closed"
            && saved.pane.as_ref() == Some(&pane.id)
            && saved.launch_id == pane.launch
    };
    let saved = snapshot
        .units
        .iter()
        .find(|saved| owns_pane(saved))
        .ok_or(storage::Error::RevisionChanged)?;
    let record = lookup(saved)?;
    if record
        .unit
        .is_none_or(|current| current.id != saved.id || !owns_pane(&current))
    {
        return Err(storage::Error::RevisionChanged);
    }
    let root = record
        .launch
        .filter(|launch| launch.unit_id == saved.id && launch.id == pane.launch)
        .and_then(|launch| launch.root)
        .filter(|root| root.unit_id == saved.id && root.launch_id == pane.launch)
        .ok_or(storage::Error::RevisionChanged)?;
    Ok(Some((saved, root)))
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
        let mut roots = self.roots.write().map_err(|_| storage::Error::Closed)?;
        self.request(Request::Transition {
            unit: unit.id.clone(),
            operation: unit.operation_id.clone(),
            phase: phase.into(),
            diagnostic,
        })?;
        for root in roots.iter_mut().filter(|root| root.unit_id == unit.id) {
            root.launch_id.clear();
        }
        Ok(())
    }
    fn probe_unavailable(&self, unit: &Unit, detail: &str) -> storage::Result<()> {
        let diagnostic = Some(format!(
            "Terminal launch evidence unavailable: {detail}. The current launch is retained; input requires fresh verification."
        ));
        if unit.phase == "live" {
            self.request(Request::Transition {
                unit: unit.id.clone(),
                operation: unit.operation_id.clone(),
                phase: unit.phase.clone(),
                diagnostic,
            })?;
            Ok(())
        } else {
            self.mark(unit, "launch_unknown", diagnostic)
        }
    }
    fn recover(&self, unit: &Unit, root: &LaunchRoot) -> storage::Result<()> {
        self.request(Request::Recover {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            operation: unit.operation_id.clone(),
            revision: unit.revision,
            pane: unit.pane.clone().ok_or(storage::Error::RevisionChanged)?,
            root: root.clone(),
        })?;
        Ok(())
    }
    fn probe_failed(&self, unit: &Unit, error: tmux::Error) -> storage::Result<()> {
        match error {
            tmux::Error::IdentityChanged => self.mark(unit, "launch_unknown", Some(
                "Terminal launch evidence contradicts the recorded pane or process identity; input is fenced.".into()
            )),
            other => self.probe_unavailable(unit, &other.to_string()),
        }
    }
    pub fn verification_roots(&self) -> storage::Result<Vec<ManagedRoot>> {
        let mut roots = self.roots.write().map_err(|_| storage::Error::Closed)?;
        let Reply::VerificationRoots(current) = self.request(Request::VerificationRoots)? else {
            return Err(storage::Error::Closed);
        };
        *roots = current;
        Ok(roots.clone())
    }
    fn adoption(&self, unit: &Unit) -> storage::Result<Option<tmux::Adoption>> {
        match self.request(Request::Session(Box::new(
            super::session_ops::Request::Read(unit.id.clone()),
        )))? {
            Reply::Session(super::session_ops::Reply::State(state)) => Ok(state.adoption),
            _ => Err(storage::Error::Closed),
        }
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
    pub fn receipt(&self, unit: &Unit, launch: &Launch, release: bool) -> storage::Result<()> {
        let (rows, receipts) = self
            .server
            .audit_panes(&[&unit.name])
            .map_err(terminal_failure)?;
        if receipts.get(&unit.name) != Some(&unit.launch_id) {
            return Err(storage::Error::RevisionChanged);
        }
        let matches: Vec<_> = rows
            .iter()
            .filter(|pane| {
                pane.session == unit.name
                    && unit
                        .pane
                        .as_ref()
                        .map_or_else(|| !pane.window.starts_with("step-"), |id| id == &pane.id)
            })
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
        if launch.phase == "released" {
            let root = launch
                .root
                .as_ref()
                .ok_or(storage::Error::RevisionChanged)?;
            if pane.unit != unit.name || pane.launch != unit.launch_id {
                return Err(storage::Error::RevisionChanged);
            }
            self.server
                .verify_process(pane, &root.managed()?.process)
                .map_err(terminal_failure)?;
            self.recover(unit, root)?;
            self.verification_roots()?;
            return Ok(());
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
            .map_err(terminal_failure)?;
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
        {
            let mut roots = self.roots.write().map_err(|_| storage::Error::Closed)?;
            if launch.root.is_none() || unit.phase != "live" {
                self.request(Request::Receipt {
                    launch: unit.launch_id.clone(),
                    pane: pane.id.clone(),
                    root,
                })?;
            }
            roots.retain(|root| root.process != managed.process);
            roots.push(managed);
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
    fn stopped_pane_launch(&self, unit: &Unit) -> storage::Result<String> {
        let stamp = self.server.launch_receipt(&unit.name).map_err(failure)?;
        let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
            return Err(storage::Error::Closed);
        };
        if !snapshot
            .launches
            .iter()
            .any(|launch| launch.id == stamp && launch.unit_id == unit.id && launch.root.is_some())
        {
            return Err(storage::Error::RevisionChanged);
        }
        Ok(stamp)
    }
    fn retire_closed_session(&self, unit: &Unit) -> storage::Result<()> {
        let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
            return Err(storage::Error::Closed);
        };
        if !snapshot
            .units
            .iter()
            .any(|saved| saved.id != unit.id && saved.name == unit.name && saved.closed.is_some())
        {
            return Ok(());
        }
        let panes = self.server.read().panes().map_err(failure)?;
        let lookup = |saved: &Unit| match self.request(Request::Launch {
            unit: saved.id.clone(),
            launch: saved.launch_id.clone(),
        })? {
            Reply::Launch(record) => Ok(record),
            _ => Err(storage::Error::Closed),
        };
        let Some((saved, root)) = closed_pane_owner(&snapshot, unit, &panes, lookup)? else {
            for saved in snapshot.units.iter().filter(|saved| {
                saved.id != unit.id
                    && saved.name == unit.name
                    && saved.closed.is_some()
                    && saved.phase == "closed"
            }) {
                if let Some(pane) = saved
                    .pane
                    .as_ref()
                    .filter(|id| !panes.iter().any(|pane| &pane.id == *id))
                {
                    self.request(Request::RetirePane {
                        unit: saved.id.clone(),
                        launch: saved.launch_id.clone(),
                        pane: pane.clone(),
                    })?;
                }
            }
            return Ok(());
        };
        if super::move_hooks::reconciliation_held(&self.writer, &saved.id)? {
            return Err(storage::Error::InvalidRequest("unit_moving"));
        }
        let known = self.stop_evidence(saved)?;
        self.server
            .confirm_stopped_tree_recorded(&root.managed()?.process, &known, |members| {
                self.record_stop(saved, members)
            })
            .map_err(failure)?;
        self.server
            .close_stopped(
                saved
                    .pane
                    .as_deref()
                    .ok_or(storage::Error::RevisionChanged)?,
                &saved.name,
                &saved.launch_id,
            )
            .map_err(failure)?;
        self.request(Request::RetirePane {
            unit: saved.id.clone(),
            launch: saved.launch_id.clone(),
            pane: saved.pane.clone().ok_or(storage::Error::RevisionChanged)?,
        })?;
        Ok(())
    }
    pub fn spawn(&self, unit: &Unit, launch: &Launch, prepared: Prepared) -> storage::Result<()> {
        if let Some(binding) = prepared.provider.clone() {
            match self.writer.submit_blocking(storage::DbRequest::Providers(
                crate::runtimes::providers::Request::RecordLaunch {
                    unit: unit.id.clone(),
                    launch: unit.launch_id.clone(),
                    step: None,
                    execution: unit.launch_id.clone(),
                    binding,
                },
            ))? {
                storage::DbReply::Providers(Ok(crate::runtimes::providers::Reply::Saved)) => (),
                _ => return Err(storage::Error::Refused),
            }
        }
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
        let spawned = if let (Some(_), Some(pane)) = (&launch.previous, unit.pane.as_deref()) {
            let previous = self.stopped_pane_launch(unit)?;
            self.server.respawn_stopped(
                pane,
                &unit.name,
                &previous,
                &unit.launch_id,
                &prepared.argv,
                record,
            )
        } else {
            self.retire_closed_session(unit)?;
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
}

#[cfg(test)]
mod tests;
