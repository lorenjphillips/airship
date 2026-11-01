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
impl Prepared {
    pub fn restore(paths: &Paths, name: &str, launch: &str) -> storage::Result<Self> {
        paths.validate()?;
        if !valid_name(name)
            || launch.len() != 32
            || !launch.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(storage::Error::InvalidRequest("launch"));
        }
        let root = paths.home().join("units").join(name).join(launch);
        for path in [
            paths.home().join("units"),
            paths.home().join("units").join(name),
            root.clone(),
        ] {
            let metadata = fs::symlink_metadata(path)?;
            if !metadata.is_dir()
                || metadata.file_type().is_symlink()
                || metadata.mode() & 0o077 != 0
            {
                return Err(storage::Error::InvalidRequest("launch_directory"));
            }
        }
        let provider =
            match crate::runtimes::roster::read_native_file(&root.join("provider-launch.json")) {
                Ok(bytes) => Some(serde_json::from_slice(&bytes)?),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
        Ok(Self {
            argv: vec![
                "/bin/bash".into(),
                root.join("launch.sh").display().to_string(),
            ],
            provider,
        })
    }
    pub fn validate(
        paths: &Paths,
        name: &str,
        launch: &str,
        spec: &Spec,
        runtime: &dyn Runtime,
        resume: bool,
    ) -> Result<Option<String>, crate::runtimes::AdapterError> {
        if spec.runner.is_some() {
            return Ok(spec.launch.session_id.clone());
        }
        if let Some(provider) = spec
            .launch
            .provider
            .as_ref()
            .and_then(|provider| provider.as_str().or_else(|| provider["id"].as_str()))
        {
            crate::runtimes::providers::ensure_key(paths, provider)?;
        }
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
    pub fn build_plain(
        paths: &Paths,
        name: &str,
        launch: &str,
        spec: &Spec,
    ) -> storage::Result<Self> {
        if !valid_name(name)
            || launch.len() != 32
            || !launch.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !super::plain::is_plain(spec)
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
        super::plain::prepare(paths, spec)?;
        Self::stage(
            paths,
            &root,
            &spec.cwd,
            launch,
            super::plain::plan(spec, &root, launch)?,
        )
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
        if super::plain::is_plain(spec) {
            super::plain::prepare(paths, spec)?;
            return Self::stage(
                paths,
                &root,
                &spec.cwd,
                launch,
                super::plain::plan(spec, &root, launch)?,
            );
        }
        super::worktree::prepare(paths, spec)?;
        if let Some(runner) = &spec.runner {
            let mut specification = runner.specification.clone();
            let prompt = unit.join("prompt.md");
            if !resume || !prompt.exists() {
                durable(
                    &prompt,
                    spec.launch.prompt.as_deref().unwrap_or_default().as_bytes(),
                )?;
            }
            specification["unit"] = serde_json::json!(name);
            specification["prompt_file"] = serde_json::json!(prompt);
            specification["cwd"] = serde_json::json!(spec.cwd);
            specification["mode"] = serde_json::json!(spec.permissions);
            specification["parent"] = serde_json::json!(spec.parent);
            durable(
                &unit.join("spec.json"),
                &serde_json::to_vec(&specification)?,
            )?;
            if let Some(failure) = &runner.failure {
                durable(&unit.join("result.json"), &serde_json::to_vec(failure)?)?;
            }
            let mut env = spec.launch.env.clone();
            for (key, value) in [
                ("AIRSHIP_SPEC", unit.join("spec.json").display().to_string()),
                ("AIRSHIP_UNIT_DIR", unit.display().to_string()),
                ("AIRSHIP_FRAMEWORK_DIR", runner.directory.clone()),
                ("AIRSHIP_LAUNCH", launch.into()),
                ("AIRSHIP_PARENT", spec.parent.clone().unwrap_or_default()),
                ("AIRSHIP_MODE", spec.permissions.clone()),
                ("AIRSHIP_RESUME", if resume { "1" } else { "0" }.into()),
            ] {
                env.insert(key.into(), value);
            }
            let argv = if let Some(shell) = &runner.login_shell {
                vec![
                    shell.clone(),
                    "-l".into(),
                    "-c".into(),
                    format!(
                        "exec {}",
                        runner
                            .argv
                            .iter()
                            .map(|arg| quote(arg))
                            .collect::<Vec<_>>()
                            .join(" ")
                    ),
                ]
            } else {
                runner.argv.clone()
            };
            return Self::stage(
                paths,
                &root,
                &spec.cwd,
                launch,
                LaunchPlan {
                    argv,
                    env,
                    files: BTreeMap::new(),
                    stdin: Some("/dev/null".into()),
                    session_id: spec.launch.session_id.clone(),
                    notes: Vec::new(),
                    secret_env: BTreeMap::new(),
                },
            );
        }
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
        Self::stage(paths, &root, &spec.cwd, launch, plan)
    }
    fn stage(
        paths: &Paths,
        root: &Path,
        cwd: &str,
        launch: &str,
        mut plan: LaunchPlan,
    ) -> storage::Result<Self> {
        let base = plan
            .env
            .get("PATH")
            .map(std::ffi::OsString::from)
            .unwrap_or_else(|| std::env::var_os("PATH").unwrap_or_default());
        let path = crate::config::command_path(paths.home(), &base)
            .map_err(|failure| io::Error::other(failure.message))?;
        plan.env
            .insert("PATH".into(), path.to_string_lossy().into_owned());
        let provider = crate::runtimes::providers::wrap_launch(&mut plan, None)?;
        if let Some(binding) = &provider {
            durable(
                &root.join("provider-launch.json"),
                &serde_json::to_vec(binding)?,
            )?;
        }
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
        match nix::unistd::mkfifo(
            &gate,
            nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
        ) {
            Ok(()) => {}
            Err(nix::errno::Errno::EEXIST) => {
                use std::os::unix::fs::FileTypeExt;
                let metadata = fs::symlink_metadata(&gate)?;
                if !metadata.file_type().is_fifo()
                    || metadata.uid() != fs::metadata(root)?.uid()
                    || metadata.mode() & 0o077 != 0
                {
                    return Err(storage::Error::InvalidRequest("launch_gate"));
                }
            }
            Err(error) => return Err(io::Error::from(error).into()),
        }
        fs::File::open(root)?.sync_all()?;
        let mut script = format!(
            "exec 3<> {} || exit 125\nIFS= read -r -t 30 token <&3 || exit 125\nexec 3>&-\n[ \"$token\" = {} ] || exit 125\ncd {} || exit 125\nif [ -n \"${{TMUX:-}}\" ]; then set -- \"TMUX=$TMUX\" \"TMUX_PANE=${{TMUX_PANE:-}}\"; else set --; fi\nexec /usr/bin/env -i \"$@\" TERM=\"${{TERM:-xterm-256color}}\"",
            quote(&gate.display().to_string()),
            quote(launch),
            quote(cwd)
        );
        for (key, value) in plan.env {
            if key == "TMUX" || key == "TMUX_PANE" {
                continue;
            }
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
            provider,
            argv: vec![
                "/bin/bash".into(),
                root.join("launch.sh").display().to_string(),
            ],
        })
    }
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
) -> storage::Result<Option<(&'a Unit, &'a LaunchRoot)>> {
    let mut named = panes.iter().filter(|pane| pane.session == unit.name);
    let Some(pane) = named.next() else {
        return Ok(None);
    };
    if named.next().is_some() || !pane.dead || pane.unit != unit.name {
        return Err(storage::Error::RevisionChanged);
    }
    let saved = snapshot
        .units
        .iter()
        .find(|saved| {
            saved.id != unit.id
                && saved.name == unit.name
                && saved.closed.is_some()
                && saved.phase == "closed"
                && saved.pane.as_ref() == Some(&pane.id)
                && saved.launch_id == pane.launch
        })
        .ok_or(storage::Error::RevisionChanged)?;
    let root = snapshot
        .launches
        .iter()
        .find(|launch| launch.unit_id == saved.id && launch.id == pane.launch)
        .and_then(|launch| launch.root.as_ref())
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
    pub fn move_input(&self, unit: &Unit, move_id: &str, text: &str) -> storage::Result<()> {
        super::move_hooks::input_authorized(&self.writer, &unit.id, &unit.launch_id, move_id)?;
        let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
            return Err(storage::Error::Closed);
        };
        let root = snapshot
            .launches
            .iter()
            .find(|launch| launch.id == unit.launch_id)
            .and_then(|launch| launch.root.as_ref())
            .ok_or(storage::Error::RevisionChanged)?
            .managed()?;
        let server = match self.adoption(unit)? {
            Some(adoption) => self.server.for_adoption(adoption).map_err(failure)?,
            None => self.server.clone(),
        };
        let pane = server
            .own(
                unit.pane
                    .as_deref()
                    .ok_or(storage::Error::RevisionChanged)?,
                &unit.name,
                &unit.launch_id,
                root.process,
            )
            .map_err(failure)?;
        server
            .send_literal(&pane, text, || Ok(()))
            .map_err(failure)?;
        server.send_key(&pane, "Enter", || Ok(())).map_err(failure)
    }
    pub fn receipt(&self, unit: &Unit, launch: &Launch, release: bool) -> storage::Result<()> {
        if self
            .server
            .launch_receipt(&unit.name)
            .map_err(terminal_failure)?
            != unit.launch_id
        {
            return Err(storage::Error::RevisionChanged);
        }
        let rows = self.server.read().panes().map_err(terminal_failure)?;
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
        let Some((saved, root)) = closed_pane_owner(&snapshot, unit, &panes)? else {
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
    fn stop_evidence(&self, unit: &Unit) -> storage::Result<Vec<tmux::StopMember>> {
        let Reply::StopEvidence(evidence) = self.request(Request::ReadStopEvidence {
            launch: unit.launch_id.clone(),
        })?
        else {
            return Err(storage::Error::Closed);
        };
        let members: Vec<SavedStopMember> = serde_json::from_value(evidence)?;
        if members.len() > 8192 {
            return Err(storage::Error::InvalidRequest("stop_evidence"));
        }
        members
            .into_iter()
            .map(|saved| {
                if saved.root.unit_id != unit.id || saved.root.launch_id != unit.launch_id {
                    return Err(storage::Error::RevisionChanged);
                }
                Ok(tmux::StopMember {
                    process: saved.root.managed()?.process,
                    parent: saved.parent,
                    group: saved.group,
                    session: saved.session,
                })
            })
            .collect()
    }
    fn record_stop(&self, unit: &Unit, members: &[tmux::StopMember]) -> io::Result<()> {
        let saved: Vec<_> = members
            .iter()
            .map(|member| SavedStopMember {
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
        let evidence = serde_json::to_value(saved).map_err(io::Error::other)?;
        let mut roots = self
            .roots
            .write()
            .map_err(|_| io::Error::other("launch roots unavailable"))?;
        self.request(Request::StopEvidence {
            launch: unit.launch_id.clone(),
            evidence,
        })
        .map_err(io::Error::other)?;
        for root in roots.iter_mut().filter(|root| root.unit_id == unit.id) {
            for member in members {
                if member.process != root.process
                    && !root.known_descendants.contains(&member.process)
                {
                    root.known_descendants.push(member.process.clone());
                }
            }
        }
        Ok(())
    }

    fn unattempted(&self, unit: &Unit) -> storage::Result<bool> {
        let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
            return Err(storage::Error::Closed);
        };
        Ok(matches!(
            unit.phase.as_str(),
            "stopped" | "stop_intent" | "restart_intent"
        ) && snapshot
            .launches
            .iter()
            .any(|launch| launch.id == unit.launch_id && launch.phase == "not_attempted"))
    }
    fn finish_unattempted_stop(&self, unit: &Unit) -> storage::Result<()> {
        if matches!(unit.phase.as_str(), "stop_intent" | "restart_intent") {
            self.mark(unit, "stopped", None)
        } else {
            Ok(())
        }
    }
    pub fn stop(&self, unit: &Unit) -> storage::Result<()> {
        if let Some(adoption) = self.adoption(unit)? {
            let server = self
                .server
                .for_adoption(adoption.clone())
                .map_err(failure)?;
            let owned = server
                .own(
                    &adoption.pane,
                    &unit.name,
                    &unit.launch_id,
                    adoption.runtime,
                )
                .map_err(failure)?;
            let known = self.stop_evidence(unit)?;
            server
                .stop_recorded(&owned, &known, |members| self.record_stop(unit, members))
                .map_err(failure)?;
            return self.mark(unit, "stopped", None);
        }
        super::step_exec::stop(self, unit)?;
        if self.unattempted(unit)? {
            return self.finish_unattempted_stop(unit);
        }
        let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
            return Err(storage::Error::Closed);
        };
        let launch = snapshot
            .launches
            .iter()
            .find(|launch| launch.id == unit.launch_id)
            .ok_or(storage::Error::NotFound)?;
        if launch.phase == "intent" && launch.client.is_none() && launch.root.is_none() {
            self.request(Request::NotAttempted {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                revision: unit.revision,
                client: None,
            })?;
            return self.finish_unattempted_stop(unit);
        }
        if self.prove_not_attempted(unit, launch)? {
            return self.finish_unattempted_stop(unit);
        }
        if unit.pane.is_none() && launch.client.is_some() {
            self.receipt(unit, launch, false)?;
            let Reply::Snapshot(current) = self.request(Request::Read)? else {
                return Err(storage::Error::Closed);
            };
            return self.stop(
                current
                    .units
                    .iter()
                    .find(|saved| saved.id == unit.id)
                    .ok_or(storage::Error::NotFound)?,
            );
        }
        let outcome = (|| {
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
            let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
                return Err(storage::Error::Closed);
            };
            let root = snapshot
                .launches
                .iter()
                .find(|launch| launch.id == unit.launch_id)
                .and_then(|launch| launch.root.as_ref())
                .ok_or(storage::Error::RevisionChanged)?
                .managed()?;
            let known = self.stop_evidence(unit)?;
            if row.dead {
                self.server
                    .confirm_stopped_tree_recorded(&root.process, &known, |members| {
                        self.record_stop(unit, members)
                    })
                    .map_err(|error| {
                        storage::Error::Io(io::Error::new(io::ErrorKind::TimedOut, error))
                    })?;
            } else {
                let owned = self
                    .server
                    .own_stopping(pane_id, &unit.name, &unit.launch_id, root.process)
                    .map_err(failure)?;
                self.server
                    .stop_recorded(&owned, &known, |members| self.record_stop(unit, members))
                    .map_err(|error| {
                        storage::Error::Io(io::Error::new(io::ErrorKind::TimedOut, error))
                    })?;
            }
            self.mark(unit, "stopped", None)
        })();
        if let Err(error) = &outcome {
            self.mark(
                unit,
                "launch_unknown",
                Some(format!(
                    "Stop evidence is incomplete; the reservation remains held. {}",
                    match error {
                        storage::Error::Io(cause) => cause.to_string(),
                        _ => error.to_string(),
                    }
                )),
            )?;
        }
        outcome
    }
    pub fn close(&self, unit: &Unit) -> storage::Result<()> {
        if let Some(adoption) = self.adoption(unit)? {
            if unit.phase != "stopped" {
                self.stop(unit)?;
            }
            self.server
                .for_adoption(adoption)
                .map_err(failure)?
                .release_adoption(&unit.name, &unit.launch_id)
                .map_err(failure)?;
            return self.mark(unit, "closed", None);
        }
        super::step_exec::stop(self, unit)?;
        if self.unattempted(unit)? {
            return self.mark(unit, "closed", None);
        }
        let panes = self.server.read().panes().map_err(failure)?;
        let sessions = self.server.read().sessions().map_err(failure)?;
        if !panes
            .iter()
            .any(|pane| pane.session == unit.name || pane.launch == unit.launch_id)
            && !sessions.iter().any(|session| session.name == unit.name)
        {
            let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
                return Err(storage::Error::Closed);
            };
            let launch = snapshot
                .launches
                .iter()
                .find(|launch| launch.id == unit.launch_id)
                .ok_or(storage::Error::RevisionChanged)?;
            let Some(root) = launch.root.as_ref() else {
                if launch.phase == "not_attempted" {
                    return self.mark(unit, "closed", None);
                }
                self.stop(unit)?;
                let Reply::Snapshot(current) = self.request(Request::Read)? else {
                    return Err(storage::Error::Closed);
                };
                return self.close(
                    current
                        .units
                        .iter()
                        .find(|saved| saved.id == unit.id)
                        .ok_or(storage::Error::NotFound)?,
                );
            };
            let root = root.managed()?;
            let known = self.stop_evidence(unit)?;
            if self
                .server
                .confirm_stopped_tree_recorded(&root.process, &known, |members| {
                    self.record_stop(unit, members)
                })
                .is_err()
            {
                self.mark(
                    unit,
                    "launch_unknown",
                    Some(
                        "Close tree termination is unconfirmed; the reservation remains held."
                            .into(),
                    ),
                )?;
                return Err(storage::Error::InvalidRequest("stop_unconfirmed"));
            }
            return self.mark(unit, "closed", None);
        }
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
        super::plain::cleanup(&self.paths, &unit.spec)?;
        self.mark(unit, "closed", None)
    }
    fn prove_not_attempted(&self, unit: &Unit, launch: &Launch) -> storage::Result<bool> {
        if launch.root.is_some() || launch.phase != "client" {
            return Ok(false);
        }
        let Some(client) = &launch.client else {
            return Ok(false);
        };
        let identity = client.managed()?.process;
        let absent = || -> storage::Result<bool> {
            let panes = self.server.read().panes().map_err(failure)?;
            let sessions = self.server.read().sessions().map_err(failure)?;
            let inherited = if let Some(id) = &unit.pane {
                let previous = self.stopped_pane_launch(unit)?;
                if previous == unit.launch_id
                    || !panes.iter().any(|pane| {
                        &pane.id == id
                            && pane.session == unit.name
                            && pane.unit == unit.name
                            && pane.launch == previous
                            && pane.dead
                    })
                {
                    return Ok(false);
                }
                Some(id)
            } else {
                None
            };
            if panes.iter().any(|pane| {
                pane.launch == unit.launch_id
                    || pane.session == unit.name && inherited != Some(&pane.id)
            }) || sessions
                .iter()
                .any(|session| session.name == unit.name && inherited.is_none())
            {
                return Ok(false);
            }
            for session in sessions {
                if self.server.launch_receipt(&session.name).map_err(failure)? == unit.launch_id {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        if !absent()? {
            return Ok(false);
        }
        let dead = match NativeProcessInspector.inspect(identity.pid) {
            Ok(current) => current.identity != identity,
            Err(error) => {
                if error.kind() == io::ErrorKind::NotFound {
                    true
                } else {
                    #[cfg(target_os = "macos")]
                    {
                        !libproc::processes::pids_by_type(libproc::processes::ProcFilter::All)?
                            .contains(&identity.pid)
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        false
                    }
                }
            }
        };
        if !dead || !absent()? {
            return Ok(false);
        }
        self.request(Request::NotAttempted {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            revision: unit.revision,
            client: Some(client.clone()),
        })?;
        Ok(true)
    }
    pub fn reconcile(&self) -> storage::Result<()> {
        self.reconcile_with_process_check(ManagedServer::verify_process)
    }
    pub fn reconcile_with_process_check(
        &self,
        verify: impl Fn(
            &ManagedServer,
            &tmux::Pane,
            &crate::host::process::ProcessIdentity,
        ) -> tmux::Result<()>,
    ) -> storage::Result<()> {
        let Reply::Snapshot(snapshot) = self.request(Request::Read)? else {
            return Err(storage::Error::Closed);
        };
        let mut live_panes = None;
        let mut live_receipts = None;
        for unit in snapshot.units.iter().filter(|unit| unit.closed.is_none()) {
            if super::move_hooks::reconciliation_held(&self.writer, &unit.id)? {
                continue;
            }
            let Some(launch) = snapshot
                .launches
                .iter()
                .find(|launch| launch.id == unit.launch_id)
            else {
                return Err(storage::Error::SchemaMismatch);
            };
            if matches!(
                unit.phase.as_str(),
                "stopped" | "stop_intent" | "restart_intent"
            ) {
                continue;
            }
            if snapshot.jobs.iter().any(|job| {
                job.operation == unit.operation_id
                    && !["dispatching", "unknown", "finished"].contains(&job.phase.as_str())
            }) {
                continue;
            }
            if let Some(adoption) = self.adoption(unit)? {
                let server = self
                    .server
                    .for_adoption(adoption.clone())
                    .map_err(terminal_failure)?;
                let panes = match server.read().panes() {
                    Ok(panes) => panes,
                    Err(error) => {
                        self.probe_failed(unit, error)?;
                        continue;
                    }
                };
                let Some(pane) = panes.iter().find(|pane| pane.id == adoption.pane) else {
                    self.mark(unit, "closed", Some("adopted pane is gone".into()))?;
                    continue;
                };
                if pane.unit != unit.name || pane.launch != unit.launch_id {
                    self.probe_failed(unit, tmux::Error::IdentityChanged)?;
                    continue;
                }
                if pane.dead {
                    self.mark(unit, "closed", Some("adopted pane is gone".into()))?;
                    continue;
                }
                match verify(&server, pane, &adoption.runtime) {
                    Ok(()) => {
                        if unit.phase != "live" || unit.diagnostic.is_some() {
                            self.recover(
                                unit,
                                launch
                                    .root
                                    .as_ref()
                                    .ok_or(storage::Error::RevisionChanged)?,
                            )?;
                        }
                    }
                    Err(error) => self.probe_failed(unit, error)?,
                }
                continue;
            }
            if self.prove_not_attempted(unit, launch).unwrap_or(false) {
                continue;
            }
            if matches!(unit.phase.as_str(), "live" | "launch_unknown")
                && launch.phase == "released"
                && let Some(root) = launch.root.as_ref()
            {
                let panes = match &live_panes {
                    Some(panes) => panes,
                    None => live_panes.insert(
                        self.server
                            .read()
                            .panes()
                            .map_err(|failure| failure.to_string()),
                    ),
                };
                let panes = match panes {
                    Ok(panes) => panes,
                    Err(detail) => {
                        self.probe_unavailable(unit, detail)?;
                        continue;
                    }
                };
                let receipts = match &live_receipts {
                    Some(receipts) => receipts,
                    None => {
                        let names: Vec<_> = snapshot
                            .units
                            .iter()
                            .filter(|unit| {
                                unit.closed.is_none()
                                    && matches!(unit.phase.as_str(), "live" | "launch_unknown")
                                    && panes.iter().any(|pane| pane.session == unit.name)
                            })
                            .map(|unit| unit.name.as_str())
                            .collect();
                        live_receipts.insert(
                            self.server
                                .launch_receipts(&names)
                                .map_err(|failure| failure.to_string()),
                        )
                    }
                };
                let receipts = match receipts {
                    Ok(receipts) => receipts,
                    Err(detail) => {
                        self.probe_unavailable(unit, detail)?;
                        continue;
                    }
                };
                let pane = panes
                    .iter()
                    .find(|pane| Some(&pane.id) == unit.pane.as_ref());
                if receipts.get(&unit.name) != Some(&unit.launch_id)
                    || pane.is_none_or(|pane| {
                        pane.session != unit.name
                            || pane.unit != unit.name
                            || pane.launch != unit.launch_id
                    })
                {
                    self.probe_failed(unit, tmux::Error::IdentityChanged)?;
                    continue;
                }
                let pane = pane.ok_or(storage::Error::RevisionChanged)?;
                if pane.dead {
                    self.stop(unit)?;
                    continue;
                }
                match verify(&self.server, pane, &root.managed()?.process) {
                    Ok(()) => {
                        if unit.phase != "live" || unit.diagnostic.is_some() {
                            self.recover(unit, root)?;
                        }
                        if let Some(step) = super::step_exec::current(self, &unit.id)?
                            && step.execution.as_ref().is_some_and(|execution| {
                                execution.dispatching && !execution.stopped
                            })
                        {
                            let _ = super::step_exec::reconcile(self, unit, &step);
                        }
                    }
                    Err(error) => self.probe_failed(unit, error)?,
                }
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
                    return self.stop(unit);
                }
                self.receipt(unit, launch, launch.phase != "released")?;
                if let Some(step) = super::step_exec::current(self, &unit.id)?
                    && step
                        .execution
                        .as_ref()
                        .is_some_and(|execution| execution.dispatching && !execution.stopped)
                {
                    let _ = super::step_exec::reconcile(self, unit, &step);
                }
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
            if let Err(error) = result {
                if let storage::Error::Io(cause) = error {
                    self.probe_unavailable(unit, &cause.to_string())?;
                } else {
                    self.mark(unit,"launch_unknown",Some(format!("Launch evidence contradicts the recorded launch or process identity; no spawn was retried. {error}")))?;
                }
            }
        }
        self.verification_roots()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fresh_unit_can_retire_only_the_exact_closed_terminal_owner()
    -> Result<(), Box<dyn std::error::Error>> {
        let saved: Unit = serde_json::from_value(json!({
            "id":"old-unit","name":"sample","host":"fixture-host",
            "launch_id":"old-launch","session_id":"old-session","pane":"%1",
            "phase":"closed","revision":2,"started":0,"closed":1,"operation_id":"old-operation",
            "spec":{"role":"fixture","runtime":"synthetic","cwd":"/fixture",
                "permissions":"ask","framework":"fixture","tags":{},"capabilities":[],"oneshot":false,
                "launch":{"unit":"sample","cwd":"/fixture","unit_dir":"/fixture/unit",
                    "mode":"tui","permission":"ask","allow":[],"extra_dirs":[],"env":{}}}
        }))?;
        let mut current = saved.clone();
        current.id = "new-unit".into();
        current.launch_id = "new-launch".into();
        current.closed = None;
        current.phase = "launch_intent".into();
        current.pane = None;
        let root: LaunchRoot = serde_json::from_value(json!({
            "unit_id":"old-unit","launch_id":"old-launch","pid":42,
            "native_start":"ticks:1","boot_id":"fixture-boot","uid":1000,"gid":1000,
            "oneshot":false,"read_only":false,"created_at":0
        }))?;
        let mut snapshot = Snapshot {
            units: vec![saved],
            launches: vec![Launch {
                id: "old-launch".into(),
                unit_id: "old-unit".into(),
                operation_id: "old-operation".into(),
                previous: None,
                applied_spec: None,
                phase: "released".into(),
                client: None,
                root: Some(root),
            }],
            jobs: vec![],
            history: vec![],
        };
        let pane = tmux::Pane {
            id: "%1".into(),
            pid: 42,
            command: "fixture".into(),
            dead: true,
            exit_status: Some(0),
            session: "sample".into(),
            window: "sample".into(),
            unit: "sample".into(),
            launch: "old-launch".into(),
            activity_at: None,
            width: 80,
            height: 24,
        };
        assert_eq!(
            closed_pane_owner(&snapshot, &current, std::slice::from_ref(&pane))?
                .map(|(unit, _)| unit.id.as_str()),
            Some("old-unit")
        );
        assert!(closed_pane_owner(&snapshot, &current, &[])?.is_none());
        let mut live = pane.clone();
        live.dead = false;
        assert!(closed_pane_owner(&snapshot, &current, &[live]).is_err());
        let mut foreign = pane.clone();
        foreign.launch = "foreign-launch".into();
        assert!(closed_pane_owner(&snapshot, &current, &[foreign]).is_err());
        assert!(closed_pane_owner(&snapshot, &current, &[pane.clone(), pane.clone()]).is_err());
        snapshot.units[0].closed = None;
        assert!(closed_pane_owner(&snapshot, &current, std::slice::from_ref(&pane)).is_err());
        snapshot.units[0].closed = Some(1);
        snapshot.launches[0].root = None;
        assert!(closed_pane_owner(&snapshot, &current, &[pane]).is_err());
        Ok(())
    }
}
