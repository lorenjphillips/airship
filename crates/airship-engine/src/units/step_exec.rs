use super::{
    Launcher, Reply, Request, Unit,
    steps::{self, Step},
};
use crate::{
    host::{
        process::{NativeProcessInspector, ProcessInspector},
        tmux::{self, StopMember},
    },
    identity::{ManagedRoot, Restrictions},
    runtimes::LaunchPlan,
    storage::{self, LaunchRoot},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Member {
    pub root: LaunchRoot,
    pub parent: u32,
    pub group: u32,
    pub session: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Execution {
    pub id: String,
    pub directory: PathBuf,
    pub window: String,
    pub pane: Option<String>,
    pub client: Option<LaunchRoot>,
    pub root: Option<LaunchRoot>,
    pub members: Vec<Member>,
    pub stopped: bool,
    pub dispatching: bool,
}
fn failure(value: impl std::fmt::Display) -> storage::Error {
    storage::Error::Io(io::Error::other(value.to_string()))
}
fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}
fn call(launcher: &Launcher, request: steps::Request) -> storage::Result<Option<Step>> {
    match launcher
        .writer
        .submit_blocking(storage::DbRequest::Units(Request::Runner(Box::new(
            request,
        ))))? {
        storage::DbReply::Units(Reply::Runner(step)) => Ok(step),
        _ => Err(storage::Error::Closed),
    }
}
pub fn current(launcher: &Launcher, unit: &str) -> storage::Result<Option<Step>> {
    call(launcher, steps::Request::Current { unit: unit.into() })
}
fn save(launcher: &Launcher, step: &Step, execution: Execution) -> storage::Result<Step> {
    call(
        launcher,
        steps::Request::Execution {
            unit: step.unit_id.clone(),
            launch: step.launch_id.clone(),
            key: step.key.clone(),
            revision: step.revision,
            execution: Box::new(execution),
        },
    )?
    .ok_or(storage::Error::Closed)
}
fn root(unit: &Unit, process: crate::host::process::ProcessSnapshot) -> LaunchRoot {
    LaunchRoot::from_managed(
        &ManagedRoot {
            process: process.identity,
            unit_id: unit.id.clone(),
            launch_id: unit.launch_id.clone(),
            restrictions: Restrictions {
                capabilities: Some(unit.spec.capabilities.clone()),
                oneshot: unit.spec.oneshot,
                read_only: false,
            },
            known_descendants: Vec::new(),
        },
        process.gid,
        unit.started,
    )
}
fn durable(path: &Path, bytes: &[u8]) -> storage::Result<()> {
    let temporary = path.with_extension(format!("tmp-{}", super::new_launch_id()?));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    fs::File::open(
        path.parent()
            .ok_or(storage::Error::InvalidRequest("step_path"))?,
    )?
    .sync_all()?;
    Ok(())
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
        return Err(storage::Error::InvalidRequest("step_directory"));
    }
    Ok(())
}
pub fn stage(
    launcher: &Launcher,
    unit: &Unit,
    step: &Step,
    mut plan: LaunchPlan,
) -> storage::Result<Step> {
    if step
        .execution
        .as_ref()
        .is_some_and(|execution| !execution.stopped)
    {
        return Ok(step.clone());
    }
    if step.unit_id != unit.id
        || step.launch_id != unit.launch_id
        || step.phase != "running"
        || plan.argv.is_empty()
    {
        return Err(storage::Error::Refused);
    }
    launcher.paths.validate()?;
    let id = super::new_launch_id()?;
    if let Some(binding) = crate::runtimes::providers::wrap_launch(&mut plan, Some(&step.key))? {
        match launcher
            .writer
            .submit_blocking(storage::DbRequest::Providers(
                crate::runtimes::providers::Request::RecordLaunch {
                    unit: unit.id.clone(),
                    launch: unit.launch_id.clone(),
                    step: Some(step.key.clone()),
                    execution: id.clone(),
                    binding,
                },
            ))? {
            storage::DbReply::Providers(Ok(crate::runtimes::providers::Reply::Saved)) => (),
            _ => return Err(storage::Error::Refused),
        }
    }
    let base = launcher
        .paths
        .home()
        .join("units")
        .join(&unit.name)
        .join(&unit.launch_id);
    let uid = fs::metadata(launcher.paths.home())?.uid();
    directory(&base, uid)?;
    let directory_path = base.join(format!("step-{id}"));
    directory(&directory_path, uid)?;
    let mut total = 0;
    for (path, body) in &plan.files {
        total += body.len();
        let path = Path::new(path);
        let relative = path
            .strip_prefix(&base)
            .map_err(|_| storage::Error::InvalidRequest("step_file"))?;
        if total > 16 * 1024 * 1024
            || relative
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return Err(storage::Error::InvalidRequest("step_file"));
        }
        let mut parent = base.clone();
        if let Some(ancestors) = relative.parent() {
            for component in ancestors.components() {
                parent.push(component);
                directory(&parent, uid)?;
            }
        }
        durable(path, body.as_bytes())?;
    }
    if plan
        .stdin
        .as_ref()
        .is_some_and(|path| path != "/dev/null" && !plan.files.contains_key(path))
    {
        return Err(storage::Error::InvalidRequest("step_stdin"));
    }
    let mut command = String::from("/usr/bin/env -i TMUX=\"$TMUX\" TMUX_PANE=\"$TMUX_PANE\"");
    for (key, value) in plan.env {
        if key == "TMUX" || key == "TMUX_PANE" {
            continue;
        }
        if key.is_empty()
            || key.as_bytes()[0].is_ascii_digit()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(storage::Error::InvalidRequest("step_environment"));
        }
        command.push(' ');
        command.push_str(&quote(&format!("{key}={value}")));
    }
    for arg in plan.argv {
        command.push(' ');
        command.push_str(&quote(&arg));
    }
    let script = format!(
        "umask 077\nwhile [ ! -f {} ]; do /bin/sleep 0.05; done\ncd {} || exit 125\n{} < {} > {} 2> {}\nstatus=$?\nprintf '%s\\n' \"$status\" > {}\nwhile :; do /bin/sleep 1; done\n",
        quote(&directory_path.join("release").display().to_string()),
        quote(&unit.spec.cwd),
        command,
        quote(plan.stdin.as_deref().unwrap_or("/dev/null")),
        quote(&directory_path.join("stdout").display().to_string()),
        quote(&directory_path.join("stderr").display().to_string()),
        quote(&directory_path.join("exit").display().to_string())
    );
    durable(&directory_path.join("run.sh"), script.as_bytes())?;
    save(
        launcher,
        step,
        Execution {
            id: id.clone(),
            window: format!("step-{id}"),
            directory: directory_path,
            pane: None,
            client: None,
            root: None,
            members: Vec::new(),
            stopped: false,
            dispatching: false,
        },
    )
}
pub fn spawn(launcher: &Launcher, unit: &Unit, step: &Step) -> storage::Result<Step> {
    let execution = step.execution.as_ref().ok_or(storage::Error::NotFound)?;
    if execution.dispatching || execution.client.is_some() || execution.root.is_some() {
        return reconcile(launcher, unit, step);
    }
    let parent = launcher
        .verification_roots()?
        .into_iter()
        .find(|root| root.unit_id == unit.id && root.launch_id == unit.launch_id)
        .ok_or(storage::Error::Refused)?;
    let owned = launcher
        .server
        .own(
            unit.pane.as_deref().ok_or(storage::Error::Refused)?,
            &unit.name,
            &unit.launch_id,
            parent.process,
        )
        .map_err(failure)?;
    let argv = vec![
        "/bin/bash".into(),
        execution.directory.join("run.sh").display().to_string(),
    ];
    let mut claimed = execution.clone();
    claimed.dispatching = true;
    let step = save(launcher, step, claimed)?;
    let execution = step.execution.as_ref().ok_or(storage::Error::NotFound)?;
    let outcome =
        launcher
            .server
            .new_step_window_recorded(&owned, &execution.window, &argv, |identity| {
                let mut execution = execution.clone();
                let client = NativeProcessInspector.inspect(identity.pid)?;
                if client.identity != identity {
                    return Err(tmux::Error::IdentityChanged);
                }
                execution.client = Some(root(unit, client));
                save(launcher, &step, execution)
                    .map(|_| ())
                    .map_err(|_| tmux::Error::Invalid("step client persistence failed"))
            });
    let saved = call(
        launcher,
        steps::Request::Read {
            unit: unit.id.clone(),
            key: step.key.clone(),
        },
    )?
    .ok_or(storage::Error::NotFound)?;
    match reconcile(launcher, unit, &saved) {
        Ok(step) => Ok(step),
        Err(error) => {
            let _ = outcome;
            Err(error)
        }
    }
}
pub fn reconcile(launcher: &Launcher, unit: &Unit, step: &Step) -> storage::Result<Step> {
    let mut execution = step.execution.clone().ok_or(storage::Error::NotFound)?;
    if execution.stopped {
        return Ok(step.clone());
    }
    let rows = launcher.server.read().panes().map_err(failure)?;
    let matches: Vec<_> = rows
        .iter()
        .filter(|pane| pane.session == unit.name && pane.window == execution.window)
        .collect();
    if matches.len() != 1 {
        return Err(storage::Error::RevisionChanged);
    }
    let pane = matches[0];
    if execution.pane.as_ref().is_some_and(|id| id != &pane.id) {
        return Err(storage::Error::RevisionChanged);
    }
    if execution.root.is_none() {
        if pane.dead {
            return Err(storage::Error::RevisionChanged);
        }
        let identity = NativeProcessInspector.inspect(pane.pid)?;
        launcher
            .server
            .own(
                &pane.id,
                &unit.name,
                &unit.launch_id,
                identity.identity.clone(),
            )
            .map_err(failure)?;
        execution.pane = Some(pane.id.clone());
        execution.root = Some(root(unit, identity));
        let saved = save(launcher, step, execution.clone())?;
        durable(
            &execution.directory.join("release"),
            execution.id.as_bytes(),
        )?;
        return Ok(saved);
    }
    if !pane.dead {
        let identity = execution
            .root
            .as_ref()
            .ok_or(storage::Error::Refused)?
            .managed()?
            .process;
        launcher
            .server
            .own(&pane.id, &unit.name, &unit.launch_id, identity)
            .map_err(failure)?;
        if !execution.directory.join("release").exists() {
            durable(
                &execution.directory.join("release"),
                execution.id.as_bytes(),
            )?;
        }
    }
    Ok(step.clone())
}
pub fn output(step: &Step) -> storage::Result<(String, Option<i32>)> {
    let execution = step.execution.as_ref().ok_or(storage::Error::NotFound)?;
    let mut bytes = Vec::new();
    match fs::File::open(execution.directory.join("stdout")) {
        Ok(file) => {
            file.take(8 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(storage::Error::StoreBusy);
    }
    let exit = match fs::read_to_string(execution.directory.join("exit")) {
        Ok(value) => Some(
            value
                .trim()
                .parse()
                .map_err(|_| storage::Error::InvalidRequest("step_exit"))?,
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    Ok((String::from_utf8_lossy(&bytes).into_owned(), exit))
}
pub fn verification_roots(
    launcher: &Launcher,
    units: &[Unit],
) -> storage::Result<Vec<ManagedRoot>> {
    let mut roots = Vec::new();
    for unit in units.iter().filter(|unit| {
        unit.closed.is_none()
            && matches!(
                unit.phase.as_str(),
                "live" | "stop_intent" | "restart_intent"
            )
    }) {
        if let Some(step) = current(launcher, &unit.id)?
            && step.launch_id == unit.launch_id
            && let Some(execution) = step.execution
            && !execution.stopped
            && let Some(root) = execution.root
        {
            let mut managed = root.managed()?;
            for member in execution.members {
                managed
                    .known_descendants
                    .push(member.root.managed()?.process);
            }
            roots.push(managed);
        }
    }
    Ok(roots)
}
pub fn stop(launcher: &Launcher, unit: &Unit) -> storage::Result<()> {
    let Some(mut step) = current(launcher, &unit.id)? else {
        return Ok(());
    };
    let Some(mut execution) = step.execution.clone() else {
        return Ok(());
    };
    if execution.stopped {
        return close_window(launcher, unit, &execution);
    }
    if !execution.dispatching {
        execution.stopped = true;
        save(launcher, &step, execution)?;
        return Ok(());
    }
    if execution.root.is_none() {
        step = reconcile(launcher, unit, &step)?;
        execution = step.execution.clone().ok_or(storage::Error::NotFound)?;
    }
    let process = execution
        .root
        .as_ref()
        .ok_or(storage::Error::Refused)?
        .managed()?
        .process;
    let known = execution
        .members
        .iter()
        .map(|member| {
            Ok(StopMember {
                process: member.root.managed()?.process,
                parent: member.parent,
                group: member.group,
                session: member.session,
            })
        })
        .collect::<storage::Result<Vec<_>>>()?;
    let mut record = |members: &[StopMember]| {
        execution.members = members
            .iter()
            .map(|member| Member {
                root: LaunchRoot::from_managed(
                    &ManagedRoot {
                        process: member.process.clone(),
                        unit_id: unit.id.clone(),
                        launch_id: unit.launch_id.clone(),
                        restrictions: Restrictions::default(),
                        known_descendants: Vec::new(),
                    },
                    0,
                    unit.started,
                ),
                parent: member.parent,
                group: member.group,
                session: member.session,
            })
            .collect();
        step = save(launcher, &step, execution.clone()).map_err(io::Error::other)?;
        Ok(())
    };
    launcher
        .server
        .confirm_stopped_tree_recorded(&process, &known, &mut record)
        .map_err(failure)?;
    execution.stopped = true;
    save(launcher, &step, execution.clone())?;
    close_window(launcher, unit, &execution)
}
fn close_window(launcher: &Launcher, unit: &Unit, execution: &Execution) -> storage::Result<()> {
    if let Some(pane) = &execution.pane {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let rows = launcher.server.read().panes().map_err(failure)?;
            let Some(row) = rows.iter().find(|row| &row.id == pane) else {
                break;
            };
            if row.dead {
                launcher
                    .server
                    .close_step_window(pane, &unit.name, &unit.launch_id, &execution.window)
                    .map_err(failure)?;
                break;
            }
            if std::time::Instant::now() >= until {
                return Err(storage::Error::RevisionChanged);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    Ok(())
}
