pub(super) mod fault;
pub(super) mod policy;
use super::*;
use airship_engine::{
    observations::{self, Fence, Projection, Reply, Request},
    runtimes::{ReadInput, Reader},
    units::Unit,
};
use notify::Watcher;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(target_os = "macos")]
type NativeWatcher = notify::KqueueWatcher;
#[cfg(not(target_os = "macos"))]
type NativeWatcher = notify::RecommendedWatcher;

fn watch_root(path: &Path) -> Option<&Path> {
    if cfg!(target_os = "macos") {
        Some(path)
    } else {
        path.parent()
    }
}

pub struct Observers {
    readers: tokio::sync::Mutex<BTreeMap<String, Reader>>,
    next: std::sync::atomic::AtomicUsize,
    discovery: Arc<std::sync::Mutex<Option<Discovery>>>,
    files: std::sync::Mutex<FileWatches>,
    changed: Arc<tokio::sync::Notify>,
    idle: std::sync::atomic::AtomicBool,
    policy_presence: tokio::sync::Mutex<Option<(u64, bool)>>,
    terminal: Arc<std::sync::Mutex<TerminalEvidence>>,
    pub(super) retrying: Arc<std::sync::Mutex<BTreeSet<String>>>,
}

#[derive(Default)]
struct TerminalEvidence {
    panes: Option<PaneEvidence>,
    screens: BTreeMap<String, ScreenEvidence>,
}

struct PaneEvidence {
    checked: std::time::Instant,
    socket: airship_engine::host::tmux::Socket,
    rows: Arc<Vec<airship_engine::host::tmux::Pane>>,
    default_revision: Option<u64>,
}

impl PaneEvidence {
    fn default_binding(
        &self,
        socket: &airship_engine::host::tmux::Socket,
        revision: Option<u64>,
    ) -> bool {
        self.socket == *socket
            && self.default_revision.is_some()
            && self.default_revision == revision
    }
}

struct ScreenEvidence {
    pane: airship_engine::host::tmux::Pane,
    process: airship_engine::host::process::ProcessIdentity,
    frame: String,
    captured: u64,
}

impl ScreenEvidence {
    fn unchanged(
        &self,
        pane: &airship_engine::host::tmux::Pane,
        process: &airship_engine::host::process::ProcessIdentity,
        time: u64,
    ) -> bool {
        !pane.dead
            && self.pane == *pane
            && self.process == *process
            && pane.width > 0
            && pane.height > 0
            && time >= self.captured
            && pane
                .activity_at
                .is_some_and(|activity| activity < self.captured)
    }
}

impl Observers {
    pub(super) fn audited_panes(
        &self,
        socket: airship_engine::host::tmux::Socket,
        checked: std::time::Instant,
        rows: Arc<Vec<airship_engine::host::tmux::Pane>>,
        revision: u64,
    ) {
        if let Ok(mut terminal) = self.terminal.lock() {
            terminal.panes = Some(PaneEvidence {
                checked,
                socket,
                rows,
                default_revision: Some(revision),
            });
        }
    }
}

#[cfg(test)]
mod terminal_tests {
    use super::*;
    use airship_engine::host::{
        process::{NativeStartIdentity, ProcessIdentity},
        tmux::Pane,
    };

    #[test]
    fn native_binding_proof_requires_the_completed_revision_and_socket() {
        use airship_engine::host::tmux::Socket;
        let socket = Socket::Name("fixture".into());
        let mut panes = PaneEvidence {
            checked: std::time::Instant::now(),
            socket: socket.clone(),
            rows: Arc::new(vec![]),
            default_revision: Some(7),
        };
        assert!(panes.default_binding(&socket, Some(7)));
        assert!(!panes.default_binding(&socket, Some(8)));
        assert!(!panes.default_binding(&socket, None));
        assert!(!panes.default_binding(&Socket::Name("replacement".into()), Some(7)));
        panes.default_revision = None;
        assert!(!panes.default_binding(&socket, Some(7)));
    }

    #[test]
    fn screen_reuse_requires_quiet_native_identity_and_geometry() {
        let pane = Pane {
            id: "%1".into(),
            pid: 42,
            command: "fixture".into(),
            dead: false,
            exit_status: None,
            session: "fixture".into(),
            window: "fixture".into(),
            unit: "fixture".into(),
            launch: "launch".into(),
            activity_at: Some(1000),
            width: 80,
            height: 24,
        };
        let process = ProcessIdentity {
            boot_id: "fixture-boot".into(),
            pid: 42,
            uid: 1000,
            start: NativeStartIdentity::LinuxTicks(1),
        };
        let mut evidence = ScreenEvidence {
            pane: pane.clone(),
            process: process.clone(),
            frame: "fixture".into(),
            captured: 1000,
        };
        assert!(!evidence.unchanged(&pane, &process, 1001));
        evidence.captured = 1001;
        assert!(evidence.unchanged(&pane, &process, 1031));
        assert!(!evidence.unchanged(&pane, &process, 999));
        let mut changed = pane.clone();
        changed.activity_at = Some(1001);
        assert!(!evidence.unchanged(&changed, &process, 1002));
        changed = pane.clone();
        changed.width = 120;
        assert!(!evidence.unchanged(&changed, &process, 1002));
        changed = pane.clone();
        changed.dead = true;
        assert!(!evidence.unchanged(&changed, &process, 1002));
        changed = pane.clone();
        changed.launch = "replacement".into();
        assert!(!evidence.unchanged(&changed, &process, 1002));
        let mut reused = process.clone();
        reused.start = NativeStartIdentity::LinuxTicks(2);
        assert!(!evidence.unchanged(&pane, &reused, 1002));
    }
}
impl Default for Observers {
    fn default() -> Self {
        let changed = Arc::new(tokio::sync::Notify::new());
        Self {
            files: std::sync::Mutex::new(FileWatches::new(changed.clone())),
            changed,
            idle: std::sync::atomic::AtomicBool::new(false),
            policy_presence: Default::default(),
            terminal: Default::default(),
            retrying: Default::default(),
            readers: tokio::sync::Mutex::new(BTreeMap::new()),
            next: std::sync::atomic::AtomicUsize::new(0),
            discovery: Arc::new(std::sync::Mutex::new(None)),
        }
    }
}

#[derive(Default)]
struct FileChanges {
    paths: BTreeSet<PathBuf>,
    rescan: bool,
}

type FileStamp = (u64, u64, u64, i64, i64, i64, i64);

struct FileWatches {
    watcher: Option<NativeWatcher>,
    changes: Arc<std::sync::Mutex<FileChanges>>,
    roots: BTreeSet<PathBuf>,
    active: BTreeSet<String>,
    registration_dirty: bool,
    wanted: BTreeSet<PathBuf>,
    checked: BTreeMap<String, tokio::time::Instant>,
    transcripts: BTreeMap<String, PathBuf>,
    stamps: BTreeMap<String, FileStamp>,
    dirty: BTreeSet<String>,
    attention: BTreeSet<String>,
    fresh: bool,
}
impl FileWatches {
    fn observed_terminal(&mut self, launch: &str, checked: tokio::time::Instant) {
        if let Some(last) = self.checked.get_mut(launch) {
            *last = (*last).min(checked);
        }
    }

    fn new(changed: Arc<tokio::sync::Notify>) -> Self {
        let changes = Arc::new(std::sync::Mutex::new(FileChanges::default()));
        let received = changes.clone();
        let watcher = NativeWatcher::new(
            move |event: notify::Result<notify::Event>| {
                if let Ok(mut changes) = received.lock() {
                    match event {
                        Ok(event) => {
                            if event.need_rescan()
                                || matches!(
                                    event.kind,
                                    notify::EventKind::Remove(_)
                                        | notify::EventKind::Modify(
                                            notify::event::ModifyKind::Name(_)
                                        )
                                )
                                || changes.paths.len() + event.paths.len() > 1024
                            {
                                changes.paths.clear();
                                changes.rescan = true;
                            } else {
                                changes.paths.extend(event.paths);
                            }
                        }
                        Err(_) => changes.rescan = true,
                    }
                }
                changed.notify_one();
            },
            notify::Config::default(),
        )
        .ok();
        Self {
            watcher,
            changes,
            roots: BTreeSet::new(),
            active: BTreeSet::new(),
            registration_dirty: true,
            wanted: BTreeSet::new(),
            checked: BTreeMap::new(),
            transcripts: BTreeMap::new(),
            stamps: BTreeMap::new(),
            dirty: BTreeSet::new(),
            attention: BTreeSet::new(),
            fresh: false,
        }
    }

    fn set_transcript(&mut self, launch: String, path: PathBuf) -> bool {
        if self.transcripts.get(&launch) == Some(&path) {
            return false;
        }
        self.transcripts.insert(launch, path);
        self.registration_dirty = true;
        true
    }

    fn select(&mut self, units: &[&Unit], start: usize, pending: Option<&String>) -> Option<usize> {
        if self.active.len() != units.len()
            || units
                .iter()
                .any(|unit| !self.active.contains(&unit.launch_id))
        {
            self.active = units.iter().map(|unit| unit.launch_id.clone()).collect();
            self.checked
                .retain(|launch, _| self.active.contains(launch));
            let previous = self.transcripts.len();
            self.transcripts
                .retain(|launch, _| self.active.contains(launch));
            self.registration_dirty |= previous != self.transcripts.len();
            self.stamps.retain(|launch, _| self.active.contains(launch));
            self.dirty.retain(|launch| self.active.contains(launch));
            self.attention.retain(|launch| self.active.contains(launch));
        }
        let changes = std::mem::take(&mut *self.changes.lock().ok()?);
        if changes.rescan {
            self.checked.clear();
            self.dirty.extend(self.active.iter().cloned());
            if let Some(watcher) = self.watcher.as_mut() {
                for root in &self.roots {
                    let _ = watcher.unwatch(root);
                }
            }
            self.roots.clear();
        }
        let registration_changed = std::mem::take(&mut self.registration_dirty);
        if registration_changed {
            self.wanted = self
                .transcripts
                .values()
                .filter_map(|path| watch_root(path).map(Path::to_path_buf))
                .collect();
        }
        if (registration_changed || self.roots.len() != self.wanted.len())
            && let Some(watcher) = self.watcher.as_mut()
        {
            for root in self.roots.difference(&self.wanted) {
                let _ = watcher.unwatch(root);
            }
            self.roots.retain(|root| self.wanted.contains(root));
            for root in self
                .wanted
                .difference(&self.roots)
                .take(1024usize.saturating_sub(self.roots.len()))
                .cloned()
                .collect::<Vec<_>>()
            {
                if watcher
                    .watch(&root, notify::RecursiveMode::NonRecursive)
                    .is_ok()
                {
                    self.roots.insert(root);
                }
            }
        }
        let transcripts = &self.transcripts;
        for (launch, path) in transcripts {
            if changes
                .paths
                .iter()
                .any(|changed| path.starts_with(changed))
            {
                let unchanged = self
                    .stamps
                    .get(launch)
                    .zip(file_stamp(path).as_ref())
                    .is_some_and(|(before, after)| before == after);
                if !unchanged {
                    self.dirty.insert(launch.clone());
                }
            }
        }
        let order = || (0..units.len()).map(|offset| (start + offset) % units.len());
        let index = pending
            .and_then(|pending| units.iter().position(|unit| &unit.launch_id == pending))
            .or_else(|| order().find(|index| self.dirty.contains(&units[*index].launch_id)))
            .or_else(|| {
                order().find(|index| {
                    let unit = units[*index];
                    unit.phase == "live" && !self.checked.contains_key(&unit.launch_id)
                })
            })
            .or_else(|| {
                order().find(|index| {
                    let launch = &units[*index].launch_id;
                    self.attention.contains(launch)
                        && self
                            .checked
                            .get(launch)
                            .is_none_or(|last| last.elapsed() >= Duration::from_secs(1))
                })
            })
            .or_else(|| {
                order().find(|index| {
                    let unit = units[*index];
                    let transcript = transcripts.get(&unit.launch_id);
                    let watched = transcript
                        .and_then(|path| watch_root(path))
                        .is_some_and(|root| self.roots.contains(root));
                    self.checked.get(&unit.launch_id).is_none_or(|last| {
                        last.elapsed()
                            >= Duration::from_secs(
                                if watched && !self.attention.contains(&unit.launch_id) {
                                    30
                                } else {
                                    1
                                },
                            )
                    })
                })
            })?;
        self.fresh = self.dirty.remove(&units[index].launch_id)
            || self.attention.contains(&units[index].launch_id)
            || pending == Some(&units[index].launch_id);
        self.checked
            .insert(units[index].launch_id.clone(), tokio::time::Instant::now());
        if let Some(stamp) = self
            .transcripts
            .get(&units[index].launch_id)
            .and_then(|path| file_stamp(path))
        {
            self.fresh |= self.stamps.get(&units[index].launch_id) != Some(&stamp);
            self.stamps.insert(units[index].launch_id.clone(), stamp);
        } else {
            self.fresh = true;
            self.stamps.remove(&units[index].launch_id);
        }
        Some(index)
    }
}

async fn changed(service: &Service) {
    if let Some(context) = service.units.as_ref() {
        context.observers.changed.notified().await;
    } else {
        std::future::pending::<()>().await;
    }
}

pub(super) async fn run(service: Arc<Service>) {
    let mut stop = service.stop.subscribe();
    while !*stop.borrow() {
        match race(
            stop.changed(),
            race(
                tokio::time::sleep(Duration::from_millis(
                    if service.units.as_ref().is_some_and(|context| {
                        context
                            .observers
                            .idle
                            .load(std::sync::atomic::Ordering::Relaxed)
                    }) {
                        1000
                    } else {
                        250
                    },
                )),
                changed(&service),
            ),
        )
        .await
        {
            Left(_) => break,
            Right(_) => {
                if service
                    .maintenance
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    continue;
                }
                if let Err(failure) = poll(&service).await {
                    crate::redacted::record(crate::redacted::RuntimeFailure::Observation, &failure);
                }
            }
        }
    }
}

struct Discovery {
    launch: String,
    pane: String,
    session: Option<String>,
    revision: u64,
    processes: Vec<airship_engine::host::process::ProcessIdentity>,
    tree: observations::process::DescendantDiscovery,
    tree_ready: bool,
    opened: Vec<airship_engine::runtimes::OpenFile>,
    next: usize,
    verification: Option<Verification>,
}

enum Sample<T> {
    Current(T),
    Retry(Box<(Option<Reader>, Discovery, ErrorRecord)>),
}

impl Discovery {
    fn reconcile_processes(
        &mut self,
        processes: Vec<airship_engine::host::process::ProcessIdentity>,
    ) {
        let completed: Vec<_> = self.processes[..self.next]
            .iter()
            .filter(|process| processes.contains(process))
            .cloned()
            .collect();
        self.opened.retain(|file| completed.contains(&file.process));
        self.next = completed.len();
        self.processes = completed;
        for process in processes {
            if !self.processes.contains(&process) {
                self.processes.push(process);
            }
        }
    }
}

struct Verification {
    turn: airship_engine::runtimes::ReadTurn,
    path: String,
    stamp: (u64, u64, u64, i64, i64, i64, i64),
    opened: Vec<airship_engine::runtimes::OpenFile>,
    frame: String,
    activity_at: u64,
}

fn file_stamp(path: &Path) -> Option<(u64, u64, u64, i64, i64, i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(path).ok()?;
    Some((
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    ))
}

fn verify_open_rollout(
    path: &Path,
    opened: &[airship_engine::runtimes::OpenFile],
) -> Result<(), ErrorRecord> {
    let matching: Vec<_> = opened.iter().filter(|opened| opened.path == path).collect();
    if matching.is_empty()
        || matching.iter().any(|entry| {
            entry.path != matching[0].path
                || entry.device != matching[0].device
                || entry.inode != matching[0].inode
        })
        || !std::fs::metadata(&matching[0].path).is_ok_and(|metadata| {
            use std::os::unix::fs::MetadataExt;
            metadata.dev() == matching[0].device && metadata.ino() == matching[0].inode
        })
    {
        return Err(error(
            "runtime_observation_unavailable",
            "runtime open file evidence changed",
        ));
    }
    Ok(())
}

fn deferred(
    unit: &Unit,
    state: &Value,
    adapter: airship_engine::runtimes::ReadAdapter,
    frame: &str,
) -> airship_engine::runtimes::ReadTurn {
    let mut observation = serde_json::from_value::<airship_engine::runtimes::Observation>(
        state["observation"].clone(),
    )
    .unwrap_or_else(|_| airship_engine::runtimes::Observation {
        activity: "unknown".into(),
        reason: String::new(),
        since: None,
        blocked: None,
        draft: String::new(),
        turn_active: None,
        session_id: unit.session_id.clone(),
        transcript: None,
        ctx_tokens: None,
        last_message: String::new(),
        model_seen: None,
    });
    observation.ctx_tokens = None;
    observation.activity = "unknown".into();
    observation.reason = "observation discovery continuation".into();
    observation.turn_active = None;
    adapter.delivery_screen(frame, &mut observation, now() as i64);
    if let Some(blocked) = &observation.blocked {
        observation.activity = "needs_you".into();
        observation.reason = blocked.text.clone();
        observation.turn_active = Some(false);
    }
    airship_engine::runtimes::ReadTurn {
        first_input_ready: false,
        source_present: state["source_present"] == true,
        input_error: state["input_error"].as_str().map(str::to_owned),
        history_seen: state["history_seen"] == true,
        observation,
        events: vec![],
        retained: None,
        continuation: true,
        complete: false,
        reconciliation: false,
        reset: false,
        diagnostic: Some("observation discovery continuation".into()),
        window: None,
        tokens: None,
        offset: state["offset"].as_u64().unwrap_or(0),
    }
}

fn defer_discovery(
    discovery: &std::sync::Mutex<Option<Discovery>>,
    mut pending: Discovery,
    opened: Vec<airship_engine::runtimes::OpenFile>,
    unit: &Unit,
    state: &Value,
    adapter: airship_engine::runtimes::ReadAdapter,
    frame: &str,
) -> Result<airship_engine::runtimes::ReadTurn, ErrorRecord> {
    pending.opened = opened;
    pending.next = pending.processes.len();
    *discovery
        .lock()
        .map_err(|_| error("internal", "discovery state unavailable"))? = Some(pending);
    Ok(deferred(unit, state, adapter, frame))
}

pub(super) fn request_input_observation(service: &Service, unit: &Unit) -> Result<(), ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let mut files = context
        .observers
        .files
        .lock()
        .map_err(|_| error("internal", "file watcher state unavailable"))?;
    files.dirty.insert(unit.launch_id.clone());
    files.attention.insert(unit.launch_id.clone());
    drop(files);
    context.observers.changed.notify_one();
    Ok(())
}

pub async fn projection(service: &Service, unit: &Unit) -> Result<Projection, ErrorRecord> {
    match observations::request(&service.writer, Request::Read(unit.id.clone()))
        .await
        .map_err(storage_error)?
    {
        Reply::Projection(Some(mut projection))
            if projection.fence.launch == unit.launch_id
                && projection.fence.session == unit.session_id =>
        {
            projection.fence.unit_revision = unit.revision;
            projection.data["ctx_limit"] = json!(unit.spec.inputs.ctx_limit);
            projection.data["ctx_limit_source"] = json!(unit.spec.inputs.ctx_limit_source);
            Ok(projection)
        }
        Reply::Projection(_) => Ok(Projection {
            fence: Fence {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                session: unit.session_id.clone(),
                unit_revision: unit.revision,
                revision: 0,
            },
            runtime: unit.spec.runtime.clone(),
            data: json!({}),
        }),
        _ => Err(error("internal", "unexpected observation reply")),
    }
}

fn hook_activity(data: &Value) -> &'static str {
    match data["state"].as_str().unwrap_or_default() {
        "working" | "compacting" => "working",
        "waiting" if data["notify_type"] != "idle_prompt" => "needs_you",
        "ended" => "stopped",
        _ if data["complete"] == true
            && data["continuation"] != true
            && data["reconciliation"] != true =>
        {
            "idle"
        }
        _ => "unknown",
    }
}

fn hook_observation(data: &Value, session: &str, at: u64) -> Value {
    let activity = hook_activity(data);
    if activity == "unknown"
        && data["state"] == "idle"
        && data["first_input_ready"] == true
        && data["continuation"] != true
        && !data["degraded"].is_string()
        && data["observation"]["activity"] == "idle"
        && data["observation"]["session_id"] == session
        && data["observation"]["transcript"].is_null()
    {
        return data["observation"].clone();
    }
    json!({"activity":activity,"reason":"","session_id":session,"since":at,"turn_active":activity=="working","transcript":data["transcript"],"ctx_tokens":data["ctx_tokens"],"last_message":data["last_message"].as_str().unwrap_or_default(),"blocked":null,"draft":""})
}

pub async fn hook(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> DispatchResult {
    let Principal::Unit {
        unit_id, launch_id, ..
    } = caller.principal()
    else {
        return Ok((Value::Null, None));
    };
    let Some(context) = &service.units else {
        return Ok((Value::Null, None));
    };
    let _guard = context.gate.lock().await;
    let snapshot = units::snapshot(service).await?;
    let Some(unit) = snapshot.units.iter().find(|unit| {
        &unit.id == unit_id
            && &unit.launch_id == launch_id
            && unit.closed.is_none()
            && matches!(
                unit.phase.as_str(),
                "live" | "stop_intent" | "restart_intent"
            )
    }) else {
        return Ok((Value::Null, None));
    };
    let mut unit = unit.clone();
    let aliases = super::session_cmds::state(service, &unit.id).await?.aliases;
    if invocation
        .options
        .get("unit_hint")
        .and_then(Value::as_str)
        .is_some_and(|hint| {
            hint != unit.name
                && hint != unit.id
                && hint != format!("{}:{}", unit.host, unit.name)
                && !aliases
                    .iter()
                    .any(|alias| hint == alias || hint == format!("{}:{alias}", unit.host))
        })
        || invocation
            .options
            .get("launch_hint")
            .and_then(Value::as_str)
            .is_some_and(|hint| hint != unit.launch_id)
    {
        return Ok((Value::Null, None));
    }
    if unit.spec.runtime != text(invocation, "runtime") {
        return Ok((Value::Null, None));
    }
    let Some(adapter) = context.read_adapters.get(&unit.spec.runtime) else {
        return Ok((Value::Null, None));
    };
    let payload = invocation.options.get("stdin").unwrap_or(&Value::Null);
    let event = text(invocation, "event");
    let mut session_changed = false;
    if event == "SessionStart"
        && payload["source"] == "clear"
        && let Some(session) = payload["session_id"]
            .as_str()
            .filter(|session| Some(*session) != unit.session_id.as_deref())
        && adapter
            .hook(event, payload, session, now() as i64)
            .is_some()
        && invocation.options.get("dry_run") != Some(&Value::Bool(true))
    {
        caller
            .revalidate(
                &NativeProcessInspector,
                &scope(&service.host, service.uid, &service.current_roots().await?),
            )
            .map_err(|failure| error(failure.code(), failure.to_string()))?;
        let root = snapshot
            .launches
            .iter()
            .find(|launch| launch.id == unit.launch_id)
            .and_then(|launch| launch.root.as_ref())
            .ok_or_else(|| error("caller_unverified", "session root unavailable"))?;
        let adapter = *adapter;
        let config = adapter.config_home(&unit.spec.launch.env);
        let pane = unit
            .pane
            .clone()
            .ok_or_else(|| error("caller_unverified", "session pane unavailable"))?;
        let process = root.managed().map_err(storage_error)?.process;
        let session_owned = session.to_owned();
        let verified = tokio::task::spawn_blocking(move || {
            let processes = observations::process::descendants(&process).ok()?;
            adapter
                .clearing_session(
                    &config,
                    &processes,
                    &pane,
                    &session_owned,
                    &mut airship_engine::runtimes::ReadBudget::default(),
                )
                .then_some(())
        })
        .await
        .map_err(|_| error("internal", "session evidence failed"))?;
        if verified.is_none() {
            return Ok((Value::Null, None));
        }
        super::delivery::seal_clear(service, &unit, session).await?;
        bind_session(
            service,
            &unit,
            session,
            root.clone(),
            airship_engine::units::SessionEvidence::ClearingHook,
        )
        .await?;
        session_changed = true;
        context
            .observers
            .readers
            .lock()
            .await
            .remove(&unit.launch_id);
        unit = units::snapshot(service)
            .await?
            .units
            .into_iter()
            .find(|saved| saved.id == unit.id)
            .ok_or_else(|| error("unit_not_found", "unit missing after session binding"))?;
    }
    let Some(session) = unit.session_id.as_deref() else {
        return Ok((Value::Null, None));
    };
    let Some(patch) = adapter.hook(event, payload, session, now() as i64) else {
        return Ok((Value::Null, None));
    };
    if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
        return Ok((Value::Null, None));
    }
    let mut projection = projection(service, &unit).await?;
    if let Some(patch) = patch.as_object() {
        for (key, value) in patch {
            projection.data[key] = value.clone();
        }
    }
    if event != "StatusLine" {
        if projection.data["first_input_ready"] == true
            && !airship_engine::units::conversation::state(
                &service.writer,
                &unit.id,
                &unit.launch_id,
            )
            .await
            .map_err(storage_error)?
            .first_input()
        {
            projection.data["first_input_ready"] = json!(false);
        }
        projection.data["observation"] = hook_observation(&projection.data, session, now());
    }
    if event != "StatusLine" && projection.data["state"] != "ended" {
        let server = super::session_cmds::server(service, &unit).await?;
        if let Some(pane) = unit.pane.clone()
            && let Ok(frame) = server
                .read()
                .on_blocking_pool(move |server| server.capture_screen(&pane, true))
                .await
            && let Ok(mut observed) = serde_json::from_value::<airship_engine::runtimes::Observation>(
                projection.data["observation"].clone(),
            )
        {
            adapter.delivery_screen(&frame, &mut observed, now() as i64);
            if projection.data["first_input_ready"] == true
                && !adapter.first_input_ready(&frame, &observed)
            {
                projection.data["first_input_ready"] = json!(false);
                if observed.activity == "idle" {
                    observed.activity = "unknown".into();
                    observed.reason = "Waiting for verified input readiness".into();
                    observed.turn_active = None;
                }
            }
            if let Some(blocked) = &observed.blocked {
                observed.activity = "needs_you".into();
                observed.reason = blocked.text.clone();
                observed.turn_active = Some(false);
            }
            projection.data["observation"] =
                serde_json::to_value(observed).map_err(|e| error("internal", e.to_string()))?;
        } else if projection.data["first_input_ready"] == true {
            projection.data["first_input_ready"] = json!(false);
            projection.data["observation"]["activity"] = json!("unknown");
            projection.data["observation"]["reason"] = json!("Input screen unavailable");
        }
    }
    if event == "StopFailure" {
        projection.data["notification_event"] =
            serde_json::to_value(airship_engine::notifications::Event {
                kind: "stop_failure".into(),
                level: "normal".into(),
                unit: Some(unit.name.clone()),
                title: format!("{} failed to stop", unit.name),
                body: payload["message"]
                    .as_str()
                    .or_else(|| payload["error"].as_str())
                    .unwrap_or_default()
                    .chars()
                    .take(16384)
                    .collect(),
                key: format!("stopfail:{}:{}", unit.name, now()),
                data: json!({"launch":unit.launch_id}),
            })
            .map_err(|e| error("internal", e.to_string()))?;
    }
    caller
        .revalidate(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
        )
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    let screen_attention = projection.data["observation"]["blocked"].is_object()
        || projection.data["observation"]["turn_active"] == true
        || (event == "SessionStart" && projection.data["complete"] != true);
    observations::request(
        &service.writer,
        Request::Commit {
            projection: Box::new(projection),
            events: vec![],
            retain: None,
            reset: session_changed,
        },
    )
    .await
    .map_err(storage_error)?;
    if let Ok(mut files) = context.observers.files.lock() {
        if screen_attention {
            if files.attention.insert(unit.launch_id.clone()) {
                files.checked.remove(&unit.launch_id);
                context.observers.changed.notify_one();
            }
        } else {
            files.attention.remove(&unit.launch_id);
        }
    }
    let response = delivery::hook(service, &unit, event, payload).await?;
    if !response.is_null() {
        let mut projection = self::projection(service, &unit).await?;
        projection.data["state"] = json!("working");
        projection.data["complete"] = json!(false);
        projection.data["observation"]["activity"] = json!("working");
        projection.data["observation"]["turn_active"] = json!(true);
        observations::request(
            &service.writer,
            Request::Commit {
                projection: Box::new(projection),
                events: vec![],
                retain: None,
                reset: false,
            },
        )
        .await
        .map_err(storage_error)?;
    }
    Ok((response, None))
}

pub async fn poll(service: &Service) -> Result<(), ErrorRecord> {
    let Some(context) = &service.units else {
        return Ok(());
    };
    let _guard = context.gate.lock().await;
    let snapshot = units::shared_snapshot(service).await?;
    let live: Vec<_> = snapshot
        .units
        .iter()
        .filter(|unit| {
            unit.closed.is_none()
                && matches!(unit.phase.as_str(), "live" | "stopped" | "restart_intent")
        })
        .collect();
    let active: BTreeSet<_> = live.iter().map(|unit| unit.launch_id.as_str()).collect();
    let mut readers = context.observers.readers.lock().await;
    readers.retain(|launch, _| active.contains(launch.as_str()));
    context
        .observers
        .retrying
        .lock()
        .map_err(|_| error("internal", "inspection retry state unavailable"))?
        .retain(|launch| active.contains(launch.as_str()));
    if live.is_empty() {
        return Ok(());
    }
    let pending = context
        .observers
        .discovery
        .lock()
        .map_err(|_| error("internal", "discovery state unavailable"))?
        .as_ref()
        .map(|pending| pending.launch.clone());
    let pending = pending.filter(|launch| {
        context
            .observers
            .retrying
            .lock()
            .is_ok_and(|retrying| !retrying.contains(launch))
    });
    let start = context
        .observers
        .next
        .load(std::sync::atomic::Ordering::Relaxed)
        % live.len();
    let (selected, fresh) = {
        let mut files = context
            .observers
            .files
            .lock()
            .map_err(|_| error("internal", "file watcher state unavailable"))?;
        let selected = files.select(&live, start, pending.as_ref());
        (selected, files.fresh)
    };
    context
        .observers
        .idle
        .store(selected.is_none(), std::sync::atomic::Ordering::Relaxed);
    let Some(index) = selected else {
        return Ok(());
    };
    context
        .observers
        .next
        .store(index + 1, std::sync::atomic::Ordering::Relaxed);
    let mut unit = live[index].clone();
    if fault::hold(&service.home, &unit.id)? {
        return Ok(());
    }
    let mut conversation =
        airship_engine::units::conversation::state(&service.writer, &unit.id, &unit.launch_id)
            .await
            .map_err(storage_error)?;
    let transcript_bound = conversation.transcript_bound;
    let mut projection = projection(service, &unit).await?;
    let Some(adapter) = context.read_adapters.get(&unit.spec.runtime) else {
        return Ok(());
    };
    let adapter = *adapter;
    let replay = !readers.contains_key(&unit.launch_id);
    let mut reader = readers
        .remove(&unit.launch_id)
        .unwrap_or_else(|| adapter.reader(unit.session_id.as_deref()));
    if readers.len() >= 1024 {
        return Err(error("store_busy", "runtime observation bound reached"));
    }
    let root = snapshot
        .launches
        .iter()
        .find(|launch| launch.id == unit.launch_id)
        .and_then(|launch| launch.root.as_ref())
        .map(|root| root.managed())
        .transpose()
        .map_err(storage_error)?;
    let binding_root = snapshot
        .launches
        .iter()
        .find(|launch| launch.id == unit.launch_id)
        .and_then(|launch| launch.root.clone());
    let default_binding = context
        .observers
        .terminal
        .lock()
        .map_err(|_| error("internal", "terminal evidence unavailable"))?
        .panes
        .as_ref()
        .is_some_and(|panes| {
            panes.default_binding(
                context.launcher.server.socket(),
                service.writer.completed_revision(),
            )
        });
    let managed_server = if default_binding {
        context.launcher.server.clone()
    } else {
        super::session_cmds::server(service, &unit).await?
    };
    let server = managed_server.read();
    let socket = managed_server.socket().clone();
    let saved = unit.clone();
    let discovery = context.observers.discovery.clone();
    let terminal = context.observers.terminal.clone();
    {
        let mut terminal = terminal
            .lock()
            .map_err(|_| error("internal", "terminal evidence unavailable"))?;
        terminal
            .screens
            .retain(|launch, _| active.contains(launch.as_str()));
    }
    let mut previous = projection.data.clone();
    if let Some(identity) = saved
        .spec
        .launch
        .env
        .get("AIRSHIP_CONTEXT_OBSERVATION_RESET")
        .and_then(|value| serde_json::from_str::<Value>(value).ok())
    {
        previous["context_identity"] = identity;
    }
    for (key, value) in serde_json::to_value(&unit.spec.inputs)
        .map_err(|_| error("internal", "launch inputs serialization failed"))?
        .as_object()
        .into_iter()
        .flatten()
    {
        if !projection
            .data
            .get(key)
            .is_some_and(|value| !value.is_null())
        {
            projection.data[key] = value.clone();
        }
        previous[key] = projection.data[key].clone();
    }
    previous["started"] = json!(unit.started);
    previous["session_id"] = json!(unit.session_id);
    let fault_home = service.home.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<_, ErrorRecord> {
        let mut terminal = terminal
            .lock()
            .map_err(|_| error("internal", "terminal evidence unavailable"))?;
        let panes = match terminal.panes.as_ref().filter(|panes| {
            !fresh && panes.socket == socket && panes.checked.elapsed() < Duration::from_secs(5)
        }) {
            Some(panes) => panes.rows.clone(),
            None => {
                let checked = std::time::Instant::now();
                let panes = Arc::new(
                    server
                        .panes()
                        .map_err(|_| error("not_running", "runtime pane unavailable"))?,
                );
                terminal.panes = Some(PaneEvidence {
                    checked,
                    socket,
                    rows: panes.clone(),
                    default_revision: None,
                });
                panes
            }
        };
        let pane = panes
            .iter()
            .find(|pane| {
                Some(&pane.id) == saved.pane.as_ref()
                    && pane.launch == saved.launch_id
                    && pane.unit == saved.name
            })
            .ok_or_else(|| error("not_running", "runtime pane unavailable"))?;
        let running = !pane.dead
            && root
                .as_ref()
                .is_some_and(|root| managed_server.process_matches(pane, &root.process));
        let frame = match terminal.screens.get(&saved.launch_id).filter(|screen| {
            !fresh
                && running
                && root
                    .as_ref()
                    .is_some_and(|root| screen.unchanged(pane, &root.process, now()))
        }) {
            Some(screen) => screen.frame.clone(),
            None => {
                let frame = server
                    .capture_screen(&pane.id, true)
                    .map_err(|_| error("not_running", "runtime screen unavailable"))?;
                if let Some(root) = &root {
                    terminal.screens.insert(
                        saved.launch_id.clone(),
                        ScreenEvidence {
                            pane: pane.clone(),
                            process: root.process.clone(),
                            frame: frame.clone(),
                            captured: now(),
                        },
                    );
                }
                frame
            }
        };
        drop(terminal);
        let activity_at = pane.activity_at.unwrap_or(0);
        let mut budget = airship_engine::runtimes::ReadBudget::default();
        let config = adapter.config_home(&saved.spec.launch.env);
        let mut pending = discovery
            .lock()
            .map_err(|_| error("internal", "discovery state unavailable"))?
            .take()
            .filter(|pending| {
                pending.launch == saved.launch_id
                    && pending.pane == pane.id
                    && pending.session == saved.session_id
                    && pending.revision == saved.revision
            })
            .unwrap_or_else(|| Discovery {
                launch: saved.launch_id.clone(),
                pane: pane.id.clone(),
                session: saved.session_id.clone(),
                revision: saved.revision,
                processes: vec![],
                tree: observations::process::DescendantDiscovery::default(),
                tree_ready: false,
                opened: vec![],
                next: 0,
                verification: None,
            });
        if running && !pending.tree_ready {
            let process = &root
                .as_ref()
                .ok_or_else(|| error("not_running", "launch root unavailable"))?
                .process;
            match pending.tree.poll(process, &mut budget) {
                Ok(Some(processes)) => {
                    pending.reconcile_processes(processes);
                    pending.tree_ready = true;
                }
                Ok(None) => {
                    *discovery
                        .lock()
                        .map_err(|_| error("internal", "discovery state unavailable"))? =
                        Some(pending);
                    return Ok(Sample::Current((
                        reader,
                        deferred(&saved, &previous, adapter, &frame),
                        pane.exit_status,
                        pane.dead,
                        None,
                        activity_at,
                    )));
                }
                Err(_) => {
                    return Ok(Sample::Current((
                        reader,
                        deferred(&saved, &previous, adapter, &frame),
                        pane.exit_status,
                        pane.dead,
                        None,
                        activity_at,
                    )));
                }
            }
        }
        if !running {
            pending.reconcile_processes(Vec::new());
        }
        if running && fault::sample(&fault_home, &saved.id)? {
            if fault::publish(&fault_home, &saved.id)? {
                return Err(error(
                    "runtime_observation_unavailable",
                    "runtime inspection unavailable",
                ));
            }
            return Ok(Sample::Retry(Box::new((
                Some(reader),
                pending,
                error(
                    "runtime_observation_unavailable",
                    "runtime file observation unavailable",
                ),
            ))));
        }
        if adapter.requires_open_files() {
            while pending.next < pending.processes.len() {
                if !budget.available() {
                    *discovery
                        .lock()
                        .map_err(|_| error("internal", "discovery state unavailable"))? =
                        Some(pending);
                    return Ok(Sample::Current((
                        reader,
                        deferred(&saved, &previous, adapter, &frame),
                        pane.exit_status,
                        pane.dead,
                        None,
                        activity_at,
                    )));
                }
                let process = &pending.processes[pending.next];
                let paths =
                    match observations::process::open_files_with_budget(process, &mut budget) {
                        Ok(paths) => paths,
                        Err(_)
                            if !NativeProcessInspector
                                .inspect_metadata(process.pid)
                                .is_ok_and(|current| current.identity == *process) =>
                        {
                            if root.as_ref().is_some_and(|root| root.process == *process) {
                                return Err(error("not_running", "runtime launch root changed"));
                            }
                            let mut processes = pending.processes.clone();
                            processes.remove(pending.next);
                            pending.reconcile_processes(processes);
                            continue;
                        }
                        Err(_) => {
                            return Ok(Sample::Retry(Box::new((
                                Some(reader),
                                pending,
                                error(
                                    "runtime_observation_unavailable",
                                    "runtime file observation unavailable",
                                ),
                            ))));
                        }
                    };
                pending.opened.extend(
                    paths
                        .into_iter()
                        .filter(|opened| opened.path.starts_with(&config)),
                );
                pending.next += 1;
                if pending.opened.len() > 1024 {
                    return Err(error(
                        "store_busy",
                        "runtime file observation bound reached",
                    ));
                }
            }
            if !budget.available() && pending.verification.is_none() {
                *discovery
                    .lock()
                    .map_err(|_| error("internal", "discovery state unavailable"))? = Some(pending);
                return Ok(Sample::Current((
                    reader,
                    deferred(&saved, &previous, adapter, &frame),
                    pane.exit_status,
                    pane.dead,
                    None,
                    activity_at,
                )));
            }
        }
        let processes = pending.processes.clone();
        let opened = std::mem::take(&mut pending.opened);
        let verified_turn = pending
            .verification
            .take()
            .filter(|verification| {
                file_stamp(Path::new(&verification.path)) == Some(verification.stamp)
                    && verification.frame == frame
                    && verification.activity_at == activity_at
                    && !verification.opened.is_empty()
                    && verification.opened.iter().all(|file| opened.contains(file))
            })
            .map(|verification| verification.turn);
        let already_verified = verified_turn.is_some();
        if !already_verified && !budget.available() {
            return Ok(Sample::Current((
                reader,
                defer_discovery(
                    &discovery, pending, opened, &saved, &previous, adapter, &frame,
                )?,
                pane.exit_status,
                pane.dead,
                None,
                activity_at,
            )));
        }
        let turn = if let Some(turn) = verified_turn {
            turn
        } else {
            reader.poll_with_budget(
                &ReadInput {
                    config: &config,
                    cwd: Path::new(&saved.spec.cwd),
                    launch: &saved.launch_id,
                    pane: &pane.id,
                    pane_pid: pane.pid,
                    processes: &processes,
                    opened: &opened,
                    expected_session: saved.session_id.as_deref(),
                    frame: &frame,
                    running,
                    recent: now().saturating_sub(activity_at) < 20,
                    now: now() as i64,
                    state: &previous,
                },
                &mut budget,
            )
        };
        if adapter.requires_open_files() && turn.complete && !already_verified {
            let path = turn.observation.transcript.clone().ok_or_else(|| {
                error(
                    "runtime_observation_unavailable",
                    "runtime transcript unavailable",
                )
            })?;
            let stamp = file_stamp(Path::new(&path)).ok_or_else(|| {
                error(
                    "runtime_observation_unavailable",
                    "runtime transcript changed",
                )
            })?;
            let files = opened
                .iter()
                .filter(|opened| opened.path == Path::new(&path))
                .cloned()
                .collect();
            pending.next = 0;
            pending.tree_ready = false;
            pending.verification = Some(Verification {
                turn,
                path,
                stamp,
                opened: files,
                frame: frame.clone(),
                activity_at,
            });
            *discovery
                .lock()
                .map_err(|_| error("internal", "discovery state unavailable"))? = Some(pending);
            return Ok(Sample::Current((
                reader,
                deferred(&saved, &previous, adapter, &frame),
                pane.exit_status,
                pane.dead,
                None,
                activity_at,
            )));
        }
        if adapter.requires_open_files()
            && let Some(path) = turn.observation.transcript.as_deref()
        {
            verify_open_rollout(Path::new(path), &opened)?;
        }
        if running
            && !root
                .as_ref()
                .is_some_and(|root| managed_server.process_matches(pane, &root.process))
        {
            return Err(error("not_running", "runtime launch root changed"));
        }
        if running
            && !processes.iter().all(|process| {
                NativeProcessInspector
                    .inspect_metadata(process.pid)
                    .is_ok_and(|current| current.identity == *process)
            })
        {
            pending.next = 0;
            pending.tree_ready = false;
            pending.verification = None;
            return Ok(Sample::Retry(Box::new((
                None,
                pending,
                error(
                    "runtime_observation_unavailable",
                    "runtime observation changed",
                ),
            ))));
        }
        let binding = if !transcript_bound && running && turn.complete {
            turn.observation
                .transcript
                .as_deref()
                .zip(turn.observation.session_id.as_deref())
                .and_then(|(path, _)| {
                    use std::os::unix::fs::MetadataExt;
                    let metadata = std::fs::metadata(path).ok()?;
                    Some(airship_engine::units::SessionEvidence::StartingTranscript {
                        path: path.into(),
                        device: metadata.dev(),
                        inode: metadata.ino(),
                    })
                })
        } else {
            None
        };
        Ok(Sample::Current((
            reader,
            turn,
            pane.exit_status,
            pane.dead,
            binding,
            activity_at,
        )))
    })
    .await
    .map_err(|_| error("internal", "runtime observer failed"))
    .and_then(|result| result);
    let (reader, mut turn, exit, dead, binding, activity_at) = match result {
        Ok(Sample::Current(result)) => result,
        Ok(Sample::Retry(retry)) => {
            let (reader, pending, failure) = *retry;
            if let Some(reader) = reader {
                readers.insert(unit.launch_id.clone(), reader);
            }
            *context
                .observers
                .discovery
                .lock()
                .map_err(|_| error("internal", "discovery state unavailable"))? = Some(pending);
            context
                .observers
                .retrying
                .lock()
                .map_err(|_| error("internal", "inspection retry state unavailable"))?
                .insert(unit.launch_id.clone());
            {
                let mut files = context
                    .observers
                    .files
                    .lock()
                    .map_err(|_| error("internal", "file watcher state unavailable"))?;
                files
                    .checked
                    .insert(unit.launch_id.clone(), tokio::time::Instant::now());
                files.attention.insert(unit.launch_id.clone());
            }
            fault::sampled(&service.home, &unit.id, &failure)?;
            return Err(failure);
        }
        Err(failure) => {
            projection.data["first_input_ready"] = json!(false);
            projection.data["complete"] = json!(false);
            projection.data["diagnostic"] = json!("runtime observation unavailable");
            projection.data["input_unavailable"] = json!(true);
            if projection.data["observation"].is_object() {
                projection.data["observation"]["activity"] = json!("unknown");
                projection.data["observation"]["reason"] = json!("runtime observation unavailable");
            }
            observations::request(
                &service.writer,
                Request::Commit {
                    projection: Box::new(projection),
                    events: vec![],
                    retain: None,
                    reset: false,
                },
            )
            .await
            .map_err(storage_error)?;
            fault::sampled(&service.home, &unit.id, &failure)?;
            return Err(failure);
        }
    };
    let (settling, terminal_checked) = {
        let terminal = context
            .observers
            .terminal
            .lock()
            .map_err(|_| error("internal", "terminal evidence unavailable"))?;
        let settling = terminal.screens.get(&unit.launch_id).is_some_and(|screen| {
            screen
                .pane
                .activity_at
                .is_some_and(|activity| activity >= screen.captured)
        });
        (
            settling,
            terminal
                .panes
                .as_ref()
                .map(|panes| tokio::time::Instant::from_std(panes.checked)),
        )
    };
    {
        let mut files = context
            .observers
            .files
            .lock()
            .map_err(|_| error("internal", "file watcher state unavailable"))?;
        if let Some(checked) = terminal_checked {
            files.observed_terminal(&unit.launch_id, checked);
        }
        if !dead
            && (turn.observation.blocked.is_some()
                || turn.observation.turn_active == Some(true)
                || (conversation.first_input() && !turn.complete)
                || settling)
        {
            files.attention.insert(unit.launch_id.clone());
        } else {
            files.attention.remove(&unit.launch_id);
        }
        if let Some(path) = turn.observation.transcript.as_ref() {
            let path = PathBuf::from(path);
            if files.set_transcript(unit.launch_id.clone(), path) {
                files.checked.remove(&unit.launch_id);
                context.observers.changed.notify_one();
            }
        }
        if files
            .changes
            .lock()
            .is_ok_and(|changes| !changes.paths.is_empty())
        {
            context.observers.changed.notify_one();
        }
    }
    let mut message_end = turn.observation.last_message.len().min(16384);
    while !turn.observation.last_message.is_char_boundary(message_end) {
        message_end = message_end.saturating_sub(1);
    }
    turn.observation.last_message.truncate(message_end);
    if let Some(evidence) = binding
        && let Some(session) = turn.observation.session_id.as_deref()
        && let Some(root) = binding_root
    {
        bind_session(service, &unit, session, root, evidence).await?;
        unit = units::snapshot(service)
            .await?
            .units
            .into_iter()
            .find(|saved| saved.id == unit.id)
            .ok_or_else(|| error("unit_not_found", "unit missing after session binding"))?;
        projection = self::projection(service, &unit).await?;
        conversation =
            airship_engine::units::conversation::state(&service.writer, &unit.id, &unit.launch_id)
                .await
                .map_err(storage_error)?;
        turn.reset = true;
    }
    if turn.reset {
        projection.data["degraded"] = Value::Null;
    }
    if let Some(diagnostic) = turn.diagnostic.as_ref().filter(|diagnostic| {
        diagnostic.contains("oversized") || diagnostic.contains("bound reached")
    }) {
        projection.data["degraded"] = json!(diagnostic);
    }
    if let Some(diagnostic) = projection.data["degraded"].as_str() {
        turn.complete = false;
        turn.reconciliation = true;
        turn.diagnostic = Some(diagnostic.into());
    }
    turn.complete &= !turn.continuation && !turn.reconciliation;
    if !turn.complete {
        turn.observation.ctx_tokens = None;
    }
    if dead {
        turn.observation.activity = "stopped".into();
        turn.observation.turn_active = Some(false);
    }
    if conversation.transcript_bound && !turn.source_present && turn.input_error.is_none() {
        turn.input_error = Some("Established native source is unavailable".into());
    }
    if turn.input_error.is_none() && turn.source_present && !turn.complete && !turn.reset {
        turn.input_error = projection.data["input_error"].as_str().map(str::to_owned);
    }
    let first_input_ready = turn.first_input_ready
        && !dead
        && conversation.first_input()
        && (!conversation.transcript_bound
            || turn.complete && turn.observation.transcript.is_some())
        && unit.spec.runner.is_none()
        && projection.data["degraded"].is_null()
        && !turn.continuation
        && turn.input_error.is_none()
        && (conversation.transcript_bound
            || super::session_cmds::state(service, &unit.id)
                .await?
                .adoption
                .is_none());
    if turn.first_input_ready && !first_input_ready && !dead {
        let reason = if conversation.input_seen {
            "Input was already attempted; inspect the queue and operation before further input"
        } else if conversation.transcript_bound {
            "Established conversation transcript is unavailable; restore the same native conversation"
        } else {
            "Unused launch proof is unavailable; pending input is preserved and cannot be submitted safely"
        };
        turn.observation.activity = "unknown".into();
        turn.observation.reason = reason.into();
        turn.diagnostic = Some(reason.into());
    }
    let observation = serde_json::to_value(&turn.observation)
        .map_err(|_| error("internal", "observation serialization failed"))?;
    projection.data["pane_activity_at"] = json!(activity_at);
    projection.data["observation"] = observation;
    projection.data["complete"] = json!(turn.complete);
    projection.data["first_input_ready"] = json!(first_input_ready);
    projection.data["source_present"] = json!(turn.source_present);
    projection.data["input_error"] = json!(turn.input_error);
    projection.data["input_unavailable"] = json!(false);
    projection.data["history_seen"] = json!(turn.history_seen);
    projection.data["continuation"] = json!(turn.continuation);
    projection.data["reconciliation"] = json!(turn.reconciliation);
    projection.data["diagnostic"] = json!(turn.diagnostic);
    projection.data["offset"] = json!(turn.offset);
    projection.data["tokens"] = json!(turn.tokens);
    projection.data["exit"] = json!(exit);
    if dead && projection.data["finished"].is_null() {
        projection.data["finished"] = json!(now());
    }
    if let Some(window) = turn.window {
        projection.data["ctx_window"] = json!(window);
        projection.data["window_source"] = json!("observed");
    }
    let fallback = projection.clone();
    let committed = observations::request(
        &service.writer,
        Request::Commit {
            projection: Box::new(projection),
            events: turn.events,
            retain: turn.retained,
            reset: replay || turn.reset,
        },
    )
    .await;
    let followup = reader.needs_followup();
    readers.insert(unit.launch_id.clone(), reader);
    if let Err(failure) = committed {
        if let Ok(mut files) = context.observers.files.lock() {
            files.attention.insert(unit.launch_id.clone());
        }
        let mut projection = fallback;
        projection.data["first_input_ready"] = json!(false);
        projection.data["complete"] = json!(false);
        projection.data["reconciliation"] = json!(true);
        projection.data["diagnostic"] = json!("runtime observation commit unavailable");
        projection.data["input_unavailable"] = json!(true);
        observations::request(
            &service.writer,
            Request::Commit {
                projection: Box::new(projection),
                events: vec![],
                retain: None,
                reset: true,
            },
        )
        .await
        .map_err(storage_error)?;
        return Err(storage_error(failure));
    }
    drop(readers);
    if !turn.continuation && (!turn.source_present || !turn.reconciliation) {
        context
            .observers
            .retrying
            .lock()
            .map_err(|_| error("internal", "inspection retry state unavailable"))?
            .remove(&unit.launch_id);
    }
    if (followup || turn.continuation || turn.reconciliation)
        && let Ok(mut files) = context.observers.files.lock()
    {
        files.checked.remove(&unit.launch_id);
    }
    context.observers.changed.notify_one();
    policy::apply(service, &unit).await?;
    Ok(())
}

pub async fn public_unit(service: &Service, unit: &Unit) -> Result<Value, ErrorRecord> {
    let projection = projection(service, unit).await?;
    let mut value = observations::public_unit(unit, Some(&projection));
    super::lane_run::decorate(service, unit, &mut value)?;
    value["queue"] = delivery::public_queue(service, unit).await?;
    super::moves::decorate(service, unit, &mut value).await?;
    super::session_cmds::decorate(service, unit, &mut value).await?;
    if let Some(adapter) = service
        .units
        .as_ref()
        .and_then(|context| context.read_adapters.get(&unit.spec.runtime))
    {
        value["attachment_support"] = adapter.attachment_support();
    }
    if let Some(pending) = policy::pending(service, &unit.id).await?
        && !pending.applied
    {
        value["pending"] =
            json!({"model":pending.spec.model,"effort":pending.spec.effort,"apply":pending.apply});
    }
    Ok(value)
}

async fn bind_session(
    service: &Service,
    unit: &Unit,
    session: &str,
    root: airship_engine::storage::LaunchRoot,
    evidence: airship_engine::units::SessionEvidence,
) -> Result<(), ErrorRecord> {
    let managed = root.managed().map_err(storage_error)?;
    if !NativeProcessInspector
        .inspect(managed.process.pid)
        .is_ok_and(|current| current.identity == managed.process)
    {
        return Err(error("caller_unverified", "session root changed"));
    }
    airship_engine::units::request(
        &service.writer,
        airship_engine::units::Request::BindSession {
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            revision: unit.revision,
            expected: unit.session_id.clone(),
            session: session.into(),
            runtime: unit.spec.runtime.clone(),
            pane: unit
                .pane
                .clone()
                .ok_or_else(|| error("caller_unverified", "session pane unavailable"))?,
            root,
            evidence,
        },
    )
    .await
    .map_err(storage_error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units() -> Result<Vec<Unit>, Box<dyn std::error::Error>> {
        (0..20)
            .map(|index| {
                let launch = json!({"unit":"fixture","cwd":"/fixture","unit_dir":"/fixture",
                    "mode":"tui","model":null,"effort":null,"permission":"ask",
                    "allow":[],"brief":null,"prompt":null,"session_id":null,
                    "resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}});
                Ok(serde_json::from_value(json!({
                    "id":format!("unit-{index}"),"name":format!("unit-{index}"),
                    "host":"fixture","launch_id":format!("launch-{index}"),
                    "session_id":null,"pane":null,"phase":"live","diagnostic":null,
                    "revision":1,"started":1,"closed":null,"operation_id":"fixture",
                    "spec":{"role":"fixture","runtime":"stub","cwd":"/fixture",
                        "tier":null,"weight":null,"model":null,"effort":null,
                        "permissions":"ask","framework":"none","parent":null,
                        "tags":{},"capabilities":[],"oneshot":false,
                        "launch":launch}
                }))?)
            })
            .collect()
    }

    #[test]
    fn child_churn_preserves_completed_sibling_file_discovery() {
        use airship_engine::host::process::{NativeStartIdentity, ProcessIdentity};
        use airship_engine::runtimes::OpenFile;
        let process = |pid| ProcessIdentity {
            boot_id: "fixture".into(),
            pid,
            start: NativeStartIdentity::LinuxTicks(u64::from(pid)),
            uid: 1000,
        };
        let file = |process| OpenFile {
            process,
            path: "/fixture/session.jsonl".into(),
            device: 1,
            inode: 1,
        };
        let mut pending = Discovery {
            launch: "fixture".into(),
            pane: "%1".into(),
            session: None,
            revision: 1,
            processes: vec![process(1), process(2), process(3), process(4)],
            tree: observations::process::DescendantDiscovery::default(),
            tree_ready: true,
            opened: vec![file(process(1)), file(process(2)), file(process(3))],
            next: 3,
            verification: None,
        };
        for pid in 5..25 {
            pending.reconcile_processes(vec![process(1), process(pid), process(2), process(4)]);
            assert_eq!(pending.next, 2);
            assert_eq!(pending.processes[..2], [process(1), process(2)]);
            assert_eq!(pending.opened, vec![file(process(1)), file(process(2))]);
        }
    }

    #[test]
    fn startup_hook_cannot_publish_idle_before_complete_native_observation() {
        let mut data = json!({"state":"idle"});
        assert_eq!(hook_activity(&data), "unknown");
        data["complete"] = json!(false);
        assert_eq!(hook_activity(&data), "unknown");
        data["complete"] = json!(true);
        assert_eq!(hook_activity(&data), "idle");
        data["continuation"] = json!(true);
        assert_eq!(hook_activity(&data), "unknown");
        data["state"] = json!("working");
        assert_eq!(hook_activity(&data), "working");
        data["state"] = json!("waiting");
        assert_eq!(hook_activity(&data), "needs_you");
        data["state"] = json!("ended");
        assert_eq!(hook_activity(&data), "stopped");
    }

    #[test]
    fn startup_hook_preserves_verified_first_input_without_inventing_transcript() {
        let mut data = json!({"state":"idle","complete":false,"reconciliation":true,"first_input_ready":true,"transcript":"/fixture/expected.jsonl","observation":{"activity":"idle","reason":"Ready for first message","session_id":"fixture","transcript":null,"turn_active":false,"blocked":null,"draft":"","last_message":""}});
        assert_eq!(hook_observation(&data, "fixture", 1), data["observation"]);
        data["first_input_ready"] = json!(false);
        assert_eq!(hook_observation(&data, "fixture", 1)["activity"], "unknown");
        data["first_input_ready"] = json!(true);
        for state in ["working", "waiting", "ended"] {
            data["state"] = json!(state);
            assert_ne!(hook_observation(&data, "fixture", 1)["activity"], "idle");
        }
    }

    #[test]
    fn duplicate_file_notifications_do_not_repeat_observation_work()
    -> Result<(), Box<dyn std::error::Error>> {
        let units = units()?;
        let live = vec![&units[0]];
        let root = std::env::temp_dir().join(airship_engine::units::new_launch_id()?);
        std::fs::create_dir(&root)?;
        let path = root.join("session.jsonl");
        std::fs::write(&path, b"first")?;
        let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
        files.watcher = None;
        files.set_transcript(units[0].launch_id.clone(), path.clone());
        assert_eq!(files.select(&live, 0, None), Some(0));
        files
            .changes
            .lock()
            .map_err(|_| "changes lock")?
            .paths
            .insert(path.clone());
        assert_eq!(files.select(&live, 0, None), None);
        std::fs::write(&path, b"changed content")?;
        files
            .changes
            .lock()
            .map_err(|_| "changes lock")?
            .paths
            .insert(path);
        assert_eq!(files.select(&live, 0, None), Some(0));
        assert!(files.fresh);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn registration_reuses_paths_and_rearms_replacements_and_rescans()
    -> Result<(), Box<dyn std::error::Error>> {
        let units = units()?;
        let live = vec![&units[0]];
        let launch = &units[0].launch_id;
        let root = std::env::temp_dir().join(airship_engine::units::new_launch_id()?);
        std::fs::create_dir(&root)?;
        let first = root.join("first.jsonl");
        let second = root.join("second.jsonl");
        std::fs::write(&first, b"first")?;
        std::fs::write(&second, b"second")?;
        let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
        files.watcher.as_ref().ok_or("native watcher unavailable")?;
        files.set_transcript(launch.clone(), first.clone());
        assert_eq!(files.select(&live, 0, None), Some(0));
        assert!(
            files
                .roots
                .contains(watch_root(&first).ok_or("watch root")?)
        );
        let cached = files
            .wanted
            .first()
            .ok_or("registered path")?
            .as_os_str()
            .as_encoded_bytes()
            .as_ptr();
        files.select(&live, 0, None);
        assert_eq!(
            cached,
            files
                .wanted
                .first()
                .ok_or("registered path")?
                .as_os_str()
                .as_encoded_bytes()
                .as_ptr()
        );
        files.set_transcript(launch.clone(), second.clone());
        files.checked.remove(launch);
        assert_eq!(files.select(&live, 0, None), Some(0));
        assert!(
            files
                .wanted
                .contains(watch_root(&second).ok_or("watch root")?)
        );
        assert!(
            files
                .roots
                .contains(watch_root(&second).ok_or("watch root")?)
        );
        files.changes.lock().map_err(|_| "changes lock")?.rescan = true;
        assert_eq!(files.select(&live, 0, None), Some(0));
        assert!(
            files
                .roots
                .contains(watch_root(&second).ok_or("watch root")?)
        );
        assert_eq!(files.select(&[], 0, None), None);
        assert!(files.checked.is_empty());
        assert!(files.stamps.is_empty());
        assert!(files.transcripts.is_empty());
        assert!(files.active.is_empty());
        assert!(files.roots.is_empty());
        drop(files);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn directory_change_schedules_every_transcript() -> Result<(), Box<dyn std::error::Error>> {
        let units = units()?;
        let live: Vec<_> = units.iter().collect();
        let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
        files.watcher = None;
        for unit in &units {
            files.set_transcript(
                unit.launch_id.clone(),
                PathBuf::from(format!("/fixture/{}.jsonl", unit.id)),
            );
            files
                .checked
                .insert(unit.launch_id.clone(), tokio::time::Instant::now());
        }
        files
            .changes
            .lock()
            .map_err(|_| "changes lock")?
            .paths
            .insert("/fixture".into());
        let mut selected = BTreeSet::new();
        for index in 0..units.len() {
            selected.insert(
                files
                    .select(&live, index, None)
                    .ok_or("lost directory change")?,
            );
        }
        assert_eq!(selected.len(), units.len());
        assert_eq!(files.select(&live, 0, None), None);
        Ok(())
    }

    #[test]
    fn discovery_continuation_observes_current_screen() -> Result<(), Box<dyn std::error::Error>> {
        use airship_engine::runtimes::ReadAdapter;
        let unit = units()?.remove(0);
        let frame = "Quick safety check: Is this a project you created or one you trust?\n❯ No, exit\n  Yes, I trust this folder\nEnter to confirm · Esc to cancel";
        let turn = deferred(&unit, &json!({}), ReadAdapter::Claude, frame);
        assert_eq!(turn.observation.activity, "needs_you");
        assert_eq!(
            turn.observation
                .blocked
                .as_ref()
                .map(|block| block.kind.as_str()),
            Some("trust")
        );
        let state = json!({"observation":turn.observation});
        let cleared = deferred(&unit, &state, ReadAdapter::Claude, "❯ ");
        assert!(cleared.observation.blocked.is_none());
        assert_eq!(cleared.observation.activity, "unknown");
        Ok(())
    }

    #[test]
    fn shared_pane_snapshot_does_not_extend_fallback_deadline()
    -> Result<(), Box<dyn std::error::Error>> {
        let units = units()?;
        let live = vec![&units[0]];
        let launch = &units[0].launch_id;
        let path = PathBuf::from("/fixture/transcript.jsonl");
        let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
        files.watcher = None;
        files.set_transcript(launch.clone(), path.clone());
        files
            .roots
            .insert(watch_root(&path).ok_or("watch root missing")?.to_path_buf());
        let now = tokio::time::Instant::now();
        files
            .checked
            .insert(launch.clone(), now - Duration::from_secs(29));
        assert_eq!(files.select(&live, 0, None), None);
        files.observed_terminal(launch, now - Duration::from_secs(31));
        assert_eq!(files.select(&live, 0, None), Some(0));
        Ok(())
    }

    #[test]
    fn blocked_screen_is_polled_before_watched_transcript_deadline()
    -> Result<(), Box<dyn std::error::Error>> {
        let units = units()?;
        let live = vec![&units[0]];
        let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
        files.watcher = None;
        files.set_transcript(
            units[0].launch_id.clone(),
            "/fixture/transcript.jsonl".into(),
        );
        files.roots.insert(
            watch_root(Path::new("/fixture/transcript.jsonl"))
                .ok_or("watch root missing")?
                .to_path_buf(),
        );
        files.checked.insert(
            units[0].launch_id.clone(),
            tokio::time::Instant::now() - Duration::from_secs(2),
        );
        assert_eq!(files.select(&live, 0, None), None);
        files.attention.insert(units[0].launch_id.clone());
        assert_eq!(files.select(&live, 0, None), Some(0));
        assert_eq!(files.select(&live, 0, None), None);
        files.attention.clear();
        files.checked.insert(
            units[0].launch_id.clone(),
            tokio::time::Instant::now() - Duration::from_secs(2),
        );
        assert_eq!(files.select(&live, 0, None), None);
        Ok(())
    }

    #[test]
    fn due_input_attention_precedes_retained_unit_fallback()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut units = units()?;
        for unit in &mut units[..19] {
            unit.phase = "stopped".into();
        }
        let live: Vec<_> = units.iter().collect();
        let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
        files.watcher = None;
        for unit in &units {
            files.checked.insert(
                unit.launch_id.clone(),
                tokio::time::Instant::now() - Duration::from_secs(2),
            );
        }
        files.attention.insert(units[19].launch_id.clone());
        assert_eq!(files.select(&live, 0, None), Some(19));
        assert_eq!(files.select(&live, 0, None), Some(0));
        Ok(())
    }

    #[test]
    fn unobserved_live_launch_precedes_retained_unit_fallback()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut units = units()?;
        for unit in &mut units[..19] {
            unit.phase = "stopped".into();
        }
        let live: Vec<_> = units.iter().collect();
        let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
        files.watcher = None;
        assert_eq!(files.select(&live, 0, None), Some(19));
        assert_eq!(files.select(&live, 0, None), Some(0));
        Ok(())
    }

    #[test]
    fn discovery_continuation_precedes_other_due_units() -> Result<(), Box<dyn std::error::Error>> {
        let units = units()?;
        let live: Vec<_> = units.iter().collect();
        let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
        assert_eq!(files.select(&live, 0, Some(&units[19].launch_id)), Some(19));
        Ok(())
    }

    #[test]
    fn codex_discovery_resumes_after_verification_budget_expires()
    -> Result<(), Box<dyn std::error::Error>> {
        let unit = units()?.remove(0);
        let root = std::env::temp_dir().join(format!(
            "airship-discovery-{}",
            airship_engine::operations::random_hex(8)?
        ));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            use airship_engine::{
                host::process::{NativeStartIdentity, ProcessIdentity},
                runtimes::{OpenFile, ReadAdapter},
            };
            let root = root.canonicalize()?;
            let directory = root.join("sessions/2000/01/01");
            std::fs::create_dir_all(&directory)?;
            let session = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
            let path = directory.join(format!("rollout-2000-01-01T00-00-00-{session}.jsonl"));
            std::fs::write(
                &path,
                format!(
                    "{}\n",
                    json!({
                        "type":"session_meta", "payload":{"id":session,"cwd":root,"source":"cli"}
                    })
                ),
            )?;
            let process = ProcessIdentity {
                pid: 900001,
                uid: 501,
                boot_id: "fixture-boot".into(),
                start: NativeStartIdentity::LinuxTicks(123),
            };
            let identity = airship_engine::runtimes::codex::session::FileIdentity::at(&path)?;
            let opened = vec![OpenFile {
                process: process.clone(),
                path: path.clone(),
                device: identity.device,
                inode: identity.inode,
            }];
            let pending = Discovery {
                launch: unit.launch_id.clone(),
                pane: "%1".into(),
                session: None,
                revision: unit.revision,
                processes: vec![process],
                tree: observations::process::DescendantDiscovery::default(),
                tree_ready: true,
                opened: vec![],
                next: 1,
                verification: None,
            };
            let discovery = std::sync::Mutex::new(None);
            let turn = defer_discovery(
                &discovery,
                pending,
                opened,
                &unit,
                &json!({}),
                ReadAdapter::Codex,
                "❯ ",
            )
            .map_err(|failure| failure.message)?;
            assert!(turn.continuation && !turn.complete);
            let resumed = discovery
                .lock()
                .map_err(|_| "discovery lock")?
                .take()
                .ok_or("lost discovery continuation")?;
            assert_eq!(resumed.next, resumed.processes.len());
            assert!(resumed.verification.is_none());
            let turn = ReadAdapter::Codex.reader(None).poll(&ReadInput {
                config: &root,
                cwd: &root,
                launch: &resumed.launch,
                pane: &resumed.pane,
                pane_pid: 900001,
                processes: &resumed.processes,
                opened: &resumed.opened,
                expected_session: None,
                frame: "❯ ",
                running: true,
                recent: false,
                now: 946684800,
                state: &json!({}),
            });
            assert!(turn.complete);
            assert_eq!(turn.observation.activity, "idle");
            assert_eq!(turn.observation.session_id.as_deref(), Some(session));
            assert_eq!(turn.observation.transcript.as_deref(), path.to_str());
            Ok(())
        })();
        std::fs::remove_dir_all(&root)?;
        result
    }

    #[test]
    fn codex_open_rollout_accepts_shared_file_and_rejects_conflicting_identity()
    -> Result<(), Box<dyn std::error::Error>> {
        use airship_engine::{
            host::process::{NativeStartIdentity, ProcessIdentity},
            runtimes::{OpenFile, codex::session::FileIdentity},
        };
        let root = std::env::temp_dir().join(format!(
            "airship-open-rollout-{}",
            airship_engine::operations::random_hex(8)?
        ));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let path = root.join("rollout-time-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.jsonl");
            std::fs::write(&path, b"synthetic rollout\n")?;
            let identity = FileIdentity::at(&path)?;
            let first = OpenFile {
                process: ProcessIdentity {
                    pid: 900001,
                    uid: 501,
                    boot_id: "fixture-boot".into(),
                    start: NativeStartIdentity::LinuxTicks(123),
                },
                path: path.clone(),
                device: identity.device,
                inode: identity.inode,
            };
            let second = OpenFile {
                process: ProcessIdentity {
                    pid: 900002,
                    start: NativeStartIdentity::LinuxTicks(456),
                    ..first.process.clone()
                },
                ..first.clone()
            };
            verify_open_rollout(&path, &[first.clone(), second.clone()])
                .map_err(|failure| failure.message)?;
            assert!(verify_open_rollout(&path, &[]).is_err());
            for conflicting in [
                OpenFile {
                    device: second.device.wrapping_add(1),
                    ..second.clone()
                },
                OpenFile {
                    inode: second.inode.wrapping_add(1),
                    ..second.clone()
                },
            ] {
                assert!(verify_open_rollout(&path, &[first.clone(), conflicting]).is_err());
            }
            let other = root.join("rollout-time-11111111-2222-3333-4444-555555555555.jsonl");
            std::fs::write(&other, b"different rollout\n")?;
            assert!(verify_open_rollout(&other, &[first.clone(), second.clone()]).is_err());
            std::fs::rename(&path, root.join("previous.jsonl"))?;
            std::fs::write(&path, b"replaced rollout\n")?;
            assert!(verify_open_rollout(&path, &[first, second]).is_err());
            Ok(())
        })();
        std::fs::remove_dir_all(&root)?;
        result
    }
}
