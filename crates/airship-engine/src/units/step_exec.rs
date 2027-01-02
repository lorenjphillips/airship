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
    runtimes::{LaunchPlan, RunnerLaunch},
    storage::{self, LaunchRoot},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    #[serde(default)]
    pub proven: bool,
    pub root: LaunchRoot,
    pub parent: u32,
    pub group: u32,
    pub session: u32,
}
impl Member {
    pub(crate) fn load(unit: &Unit, members: &[Self]) -> storage::Result<Vec<StopMember>> {
        if members.len() > 8192 {
            return Err(storage::Error::InvalidRequest("stop_evidence"));
        }
        members
            .iter()
            .map(|saved| {
                if saved.root.unit_id != unit.id || saved.root.launch_id != unit.launch_id {
                    return Err(storage::Error::RevisionChanged);
                }
                Ok(StopMember {
                    proven: saved.proven,
                    process: saved.root.managed()?.process,
                    parent: saved.parent,
                    group: saved.group,
                    session: saved.session,
                })
            })
            .collect()
    }
    pub(super) fn save(unit: &Unit, members: &[StopMember]) -> Vec<Self> {
        members
            .iter()
            .map(|member| Self {
                proven: member.proven,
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
            .collect()
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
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
    #[serde(default)]
    pub exit: Option<i32>,
}
impl Execution {
    pub fn pending(&self) -> bool {
        !self.stopped && !self.dispatching
    }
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
        storage::DbReply::Units(Reply::Runner(step)) => Ok(step.map(|step| *step)),
        _ => Err(storage::Error::Closed),
    }
}
pub fn current(launcher: &Launcher, unit: &str) -> storage::Result<Option<Step>> {
    call(launcher, steps::Request::Current { unit: unit.into() })
}
fn save(
    launcher: &Launcher,
    step: &Step,
    execution: Execution,
    evidence_only: bool,
) -> storage::Result<Step> {
    call(
        launcher,
        steps::Request::Execution {
            unit: step.unit_id.clone(),
            launch: step.launch_id.clone(),
            key: step.key.clone(),
            revision: step.revision,
            evidence_only,
            runner: step.runner.clone(),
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
    mut step: Step,
    mut plan: LaunchPlan,
    runner: Option<RunnerLaunch>,
) -> storage::Result<Step> {
    if step
        .execution
        .as_ref()
        .is_some_and(|execution| !execution.stopped)
    {
        return Ok(step);
    }
    if step.unit_id != unit.id
        || step.launch_id != unit.launch_id
        || step.phase != "running"
        || plan.argv.is_empty()
    {
        return Err(storage::Error::Refused);
    }
    launcher.paths.validate()?;
    let path = crate::config::command_path(
        launcher.paths.home(),
        &std::env::var_os("PATH").unwrap_or_default(),
    )
    .map_err(|failure| io::Error::other(failure.message))?;
    plan.env
        .insert("PATH".into(), path.to_string_lossy().into_owned());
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
    step.runner = runner;
    save(
        launcher,
        &step,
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
            exit: None,
        },
        false,
    )
}
pub fn spawn(launcher: &Launcher, unit: &Unit, step: &Step) -> storage::Result<Step> {
    let execution = step.execution.as_ref().ok_or(storage::Error::NotFound)?;
    if execution.dispatching || execution.client.is_some() || execution.root.is_some() {
        return settle(launcher, unit, step, false);
    }
    let parent = launcher
        .verification_roots(super::RootQuery::Launch(unit.launch_id.clone()))?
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
    let step = save(launcher, step, claimed, false)?;
    let execution = step.execution.as_ref().ok_or(storage::Error::NotFound)?;
    let opened =
        launcher
            .server
            .new_step_window_recorded(&owned, &execution.window, &argv, |identity| {
                let mut execution = execution.clone();
                let client = NativeProcessInspector.inspect(identity.pid)?;
                if client.identity != identity {
                    return Err(tmux::Error::IdentityChanged);
                }
                execution.client = Some(root(unit, client));
                save(launcher, &step, execution, false)
                    .map(|_| ())
                    .map_err(|_| tmux::Error::Invalid("step client persistence failed"))
            });
    settle(launcher, unit, &step, false).map_err(|settled| match opened {
        Ok(()) => settled,
        Err(_) => storage::Error::InvalidRequest("step_window"),
    })
}
fn settle(launcher: &Launcher, unit: &Unit, step: &Step, stopping: bool) -> storage::Result<Step> {
    retry_conflict(
        || {
            call(
                launcher,
                steps::Request::Read {
                    unit: unit.id.clone(),
                    key: step.key.clone(),
                },
            )?
            .ok_or(storage::Error::NotFound)
        },
        |saved| observe(launcher, unit, saved, stopping),
    )
}
fn opened(launcher: &Launcher, unit: &Unit, step: &Step) -> storage::Result<Step> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match settle(launcher, unit, step, true) {
            Err(storage::Error::RevisionChanged) if std::time::Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            settled => return settled,
        }
    }
}
fn retry_conflict(
    mut read: impl FnMut() -> storage::Result<Step>,
    mut attempt: impl FnMut(&Step) -> storage::Result<Step>,
) -> storage::Result<Step> {
    let mut saved = read()?;
    for _ in 0..5 {
        match attempt(&saved) {
            Err(storage::Error::RevisionChanged) => {
                let latest = read()?;
                if latest.revision == saved.revision {
                    return Err(storage::Error::RevisionChanged);
                }
                saved = latest;
            }
            settled => return settled,
        }
    }
    attempt(&saved)
}
pub(super) fn needs_reconciling(step: &Step) -> bool {
    step.execution.as_ref().is_some_and(|execution| {
        execution.dispatching
            && !execution.stopped
            && (execution.root.is_none() || !execution.directory.join("release").exists())
    })
}
pub fn reconcile(launcher: &Launcher, unit: &Unit, step: &Step) -> storage::Result<Step> {
    observe(launcher, unit, step, false)
}
fn observe(launcher: &Launcher, unit: &Unit, step: &Step, stopping: bool) -> storage::Result<Step> {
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
        let saved = save(launcher, step, execution.clone(), stopping)?;
        if stopping {
            return Ok(saved);
        }
        durable(
            &execution.directory.join("release"),
            execution.id.as_bytes(),
        )?;
        return Ok(saved);
    }
    if !stopping && !pane.dead {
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
            let saved = save(launcher, step, execution.clone(), false)?;
            durable(
                &execution.directory.join("release"),
                execution.id.as_bytes(),
            )?;
            return Ok(saved);
        }
    }
    Ok(step.clone())
}
pub fn exit(step: &Step) -> storage::Result<Option<i32>> {
    let execution = step.execution.as_ref().ok_or(storage::Error::NotFound)?;
    match fs::read_to_string(execution.directory.join("exit")) {
        Ok(value) if value.trim().is_empty() => Ok(None),
        Ok(value) => {
            Ok(Some(value.trim().parse().map_err(|_| {
                storage::Error::InvalidRequest("step_exit")
            })?))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}
pub fn ended(step: &Step) -> bool {
    step.execution
        .as_ref()
        .is_some_and(|execution| execution.exit.is_some())
        && matches!(exit(step), Ok(Some(_)))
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
    Ok((String::from_utf8_lossy(&bytes).into_owned(), exit(step)?))
}
pub fn written(step: &Step) -> u64 {
    let Some(execution) = &step.execution else {
        return 0;
    };
    ["stdout", "stderr"]
        .iter()
        .filter_map(|name| fs::metadata(execution.directory.join(name)).ok())
        .map(|metadata| metadata.len())
        .sum()
}
#[derive(Default)]
pub struct Tail {
    execution: String,
    offset: u64,
    partial: Vec<u8>,
    oversized: bool,
}
impl Tail {
    pub const CHUNK: u64 = 1024 * 1024;
    pub const LINE: usize = 8 * 1024 * 1024;

    pub fn lines(&mut self, step: &Step, finished: bool) -> storage::Result<(Vec<String>, bool)> {
        let execution = step.execution.as_ref().ok_or(storage::Error::NotFound)?;
        if self.execution != execution.id {
            *self = Self {
                execution: execution.id.clone(),
                ..Self::default()
            };
        }
        self.advance(&execution.directory.join("stdout"), finished)
    }
    fn advance(&mut self, path: &Path, finished: bool) -> storage::Result<(Vec<String>, bool)> {
        let mut bytes = Vec::new();
        match fs::File::open(path) {
            Ok(mut file) => {
                file.seek(SeekFrom::Start(self.offset))?;
                file.take(Self::CHUNK).read_to_end(&mut bytes)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        self.offset += bytes.len() as u64;
        let more = bytes.len() as u64 == Self::CHUNK;
        let mut lines = Vec::new();
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            if !self.oversized {
                self.partial.extend_from_slice(part);
            }
            if part.ends_with(b"\n") {
                if !std::mem::take(&mut self.oversized) {
                    lines.push(Self::line(&self.partial));
                }
                self.partial.clear();
            } else if self.partial.len() > Self::LINE {
                self.oversized = true;
                self.partial = Vec::new();
            }
        }
        if finished && !more && !self.partial.is_empty() {
            lines.push(Self::line(&std::mem::take(&mut self.partial)));
        }
        Ok((lines, more))
    }
    fn line(bytes: &[u8]) -> String {
        let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        String::from_utf8_lossy(bytes.strip_suffix(b"\r").unwrap_or(bytes)).into_owned()
    }
}
pub fn stop(launcher: &Launcher, unit: &Unit) -> storage::Result<()> {
    finish(launcher, unit, None::<&NativeProcessInspector>)
}
pub(super) fn finish(
    launcher: &Launcher,
    unit: &Unit,
    passive: Option<&impl tmux::ProcessTable>,
) -> storage::Result<()> {
    let Some(mut step) = current(launcher, &unit.id)? else {
        return Ok(());
    };
    let Some(mut execution) = step.execution.clone() else {
        return Ok(());
    };
    if execution.stopped {
        if passive.is_some() {
            return Ok(());
        }
        return close_window(launcher, unit, &execution);
    }
    if !execution.dispatching || execution.client.is_none() && execution.root.is_none() {
        execution.stopped = true;
        save(launcher, &step, execution, true)?;
        return Ok(());
    }
    if execution.root.is_none() && passive.is_none() {
        step = opened(launcher, unit, &step)?;
        execution = step.execution.clone().ok_or(storage::Error::NotFound)?;
        if execution.stopped {
            return close_window(launcher, unit, &execution);
        }
    }
    if execution.members.is_empty() {
        execution.exit = exit(&step).ok().flatten();
    }
    let process = execution
        .root
        .as_ref()
        .ok_or(storage::Error::Refused)?
        .managed()?
        .process;
    let known = Member::load(unit, &execution.members)?;
    let mut record = |members: &[StopMember]| {
        execution.members = Member::save(unit, members);
        step = save(launcher, &step, execution.clone(), true).map_err(io::Error::other)?;
        Ok(())
    };
    if let Some(table) = passive {
        if !tmux::tree_absent(table, &process, &known, record)? {
            return Err(storage::Error::InvalidRequest("stop_unconfirmed"));
        }
    } else {
        launcher
            .server
            .confirm_stopped_tree_recorded(&process, &known, &mut record)
            .map_err(|error| launcher.tree_failure(unit, error))?;
    }
    execution.stopped = true;
    save(launcher, &step, execution.clone(), true)?;
    if passive.is_some() {
        return Ok(());
    }
    close_window(launcher, unit, &execution)
}
fn close_window(launcher: &Launcher, unit: &Unit, execution: &Execution) -> storage::Result<()> {
    if let Some(pane) = &execution.pane {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let rows = launcher.server.read().panes().map_err(failure)?;
            let Some(row) = rows
                .iter()
                .find(|row| &row.id == pane && row.window == execution.window)
            else {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn step(revision: u64, directory: &Path) -> Step {
        Step {
            revision,
            policy_revision: 0,
            unit_id: "u-fixture".into(),
            launch_id: "launch".into(),
            key: "agent".into(),
            session_id: String::new(),
            runtime: "synthetic".into(),
            provider: None,
            phase: "running".into(),
            result: None,
            runner: None,
            execution: Some(Execution {
                id: "one".into(),
                directory: directory.into(),
                window: "step-one".into(),
                pane: None,
                client: None,
                root: None,
                members: Vec::new(),
                stopped: false,
                dispatching: true,
                exit: None,
            }),
        }
    }

    #[test]
    fn settle_retries_only_when_the_saved_step_moved() {
        for (moves, attempts) in [(0_u64, 1), (1, 2), (3, 4), (9, 6)] {
            let revision = std::cell::Cell::new(0_u64);
            let mut tried = 0;
            let settled = retry_conflict(
                || Ok(step(revision.get(), Path::new("/fixture"))),
                |saved| {
                    tried += 1;
                    if saved.revision < moves {
                        revision.set(revision.get() + 1);
                        Err(storage::Error::RevisionChanged)
                    } else if moves == 0 {
                        Err(storage::Error::RevisionChanged)
                    } else {
                        Ok(saved.clone())
                    }
                },
            );
            assert_eq!(tried, attempts, "{moves}");
            assert_eq!(settled.is_ok(), (1..=5).contains(&moves), "{moves}");
        }
    }

    #[test]
    fn exit_waits_for_a_complete_code_and_output_is_measured()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("as-exit-{}", crate::units::new_launch_id()?));
        fs::create_dir(&root)?;
        let step = step(1, &root);
        let result = (|| {
            assert_eq!((exit(&step)?, written(&step)), (None, 0));
            fs::write(root.join("exit"), "")?;
            fs::write(root.join("stdout"), "four")?;
            fs::write(root.join("stderr"), "two")?;
            assert_eq!((exit(&step)?, written(&step)), (None, 7));
            fs::write(root.join("exit"), "3\n")?;
            assert_eq!(exit(&step)?, Some(3));
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn tail_reads_each_line_once_with_bounded_memory() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("as-tail-{}", crate::units::new_launch_id()?));
        fs::create_dir(&root)?;
        let path = root.join("stdout");
        let result = (|| {
            let mut tail = Tail::default();
            assert_eq!(tail.advance(&path, false)?, (vec![], false));
            let mut file = fs::File::create(&path)?;
            file.write_all(b"first\r\nsec")?;
            assert_eq!(tail.advance(&path, false)?, (vec!["first".into()], false));
            file.write_all(b"ond\n")?;
            assert_eq!(tail.advance(&path, false)?, (vec!["second".into()], false));
            assert_eq!(tail.advance(&path, false)?, (vec![], false));
            let row = format!("{}\n", "r".repeat(1023));
            for _ in 0..9 * 1024 {
                file.write_all(row.as_bytes())?;
            }
            file.write_all(&vec![b'x'; Tail::LINE + 2 * Tail::CHUNK as usize])?;
            file.write_all(b"\nlast")?;
            let (mut rows, mut reads) = (0, 0);
            loop {
                let (lines, more) = tail.advance(&path, false)?;
                assert!(lines.iter().all(|line| line.len() == 1023));
                assert!(tail.partial.len() <= Tail::LINE + Tail::CHUNK as usize);
                rows += lines.len();
                reads += 1;
                if !more {
                    break;
                }
            }
            assert_eq!(rows, 9 * 1024);
            assert!(reads > 9);
            assert_eq!(tail.advance(&path, false)?, (vec![], false));
            assert_eq!(tail.advance(&path, true)?, (vec!["last".into()], false));
            assert_eq!(tail.offset, fs::metadata(&path)?.len());
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }
}
