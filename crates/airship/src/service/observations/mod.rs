mod binding;
pub(super) use binding::bind_session;
mod followers;
mod hooks;
pub(super) mod live;
pub use hooks::hook;
#[cfg(test)]
use hooks::hook_activity;
#[cfg(test)]
use hooks::hook_observation;
mod poll;
mod terminal;
pub use poll::poll;
use terminal::{PaneEvidence, Screen, TerminalEvidence};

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

fn bound_reached(diagnostic: &Value) -> bool {
    diagnostic
        .as_str()
        .is_some_and(|saved| saved.contains("bound reached"))
}
fn watch_root(path: &Path) -> Option<&Path> {
    if cfg!(target_os = "macos") {
        Some(path)
    } else {
        path.parent()
    }
}

pub struct Observers {
    pub(super) transcripts: tokio::sync::broadcast::Sender<String>,
    pub(super) transcript_refreshes: Arc<Semaphore>,
    pub(super) live: live::Live,
    readers: tokio::sync::Mutex<BTreeMap<String, Reader>>,
    next: std::sync::atomic::AtomicUsize,
    discovery: Arc<std::sync::Mutex<Option<Discovery>>>,
    files: std::sync::Mutex<FileWatches>,
    changed: Arc<tokio::sync::Notify>,
    idle: std::sync::atomic::AtomicBool,
    policy_presence: tokio::sync::Mutex<Option<(u64, bool)>>,
    terminal: Arc<std::sync::Mutex<TerminalEvidence>>,
    pub(super) retrying: Arc<std::sync::Mutex<BTreeSet<String>>>,
    pub(super) foreign_scan: Arc<tokio::sync::Mutex<Option<tokio::time::Instant>>>,
}

const TRANSCRIPT_FLOOR: Duration = Duration::from_millis(500);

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
mod terminal_tests;
impl Default for Observers {
    fn default() -> Self {
        let changed = Arc::new(tokio::sync::Notify::new());
        Self {
            transcripts: tokio::sync::broadcast::channel(64).0,
            transcript_refreshes: Arc::new(Semaphore::new(8)),
            live: Default::default(),
            files: std::sync::Mutex::new(FileWatches::new(changed.clone())),
            changed,
            idle: std::sync::atomic::AtomicBool::new(false),
            policy_presence: Default::default(),
            terminal: Default::default(),
            retrying: Default::default(),
            foreign_scan: Default::default(),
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
    followers: followers::Followers,
    changes: Arc<std::sync::Mutex<FileChanges>>,
    roots: BTreeSet<PathBuf>,
    active: BTreeSet<String>,
    registration_dirty: bool,
    wanted: BTreeSet<PathBuf>,
    checked: BTreeMap<String, tokio::time::Instant>,
    exited: BTreeMap<String, u64>,
    transcripts: BTreeMap<String, PathBuf>,
    stamps: BTreeMap<String, FileStamp>,
    dirty: BTreeSet<String>,
    attention: BTreeSet<String>,
    working: BTreeSet<String>,
    unseen: BTreeSet<String>,
    stalls: BTreeMap<String, u32>,
    retry: BTreeMap<String, tokio::time::Instant>,
    fresh: bool,
}

fn retry_delay(stalls: u32) -> Duration {
    Duration::from_millis(250 << stalls.saturating_sub(1).min(5))
}
fn followup_progress(
    reader: &Reader,
    before: Option<airship_engine::runtimes::ReadPosition>,
    continuing: bool,
    changed: bool,
) -> bool {
    if continuing && before.is_some() {
        reader.read_position() > before
    } else {
        changed
    }
}

impl FileWatches {
    fn session_bound(&mut self, launch: &str, replaced: bool) {
        self.unseen.insert(launch.to_owned());
        self.checked.remove(launch);
        if replaced && self.transcripts.remove(launch).is_some() {
            self.stamps.remove(launch);
            self.registration_dirty = true;
        }
    }

    fn urgent(&self, launch: &str) -> bool {
        self.attention.contains(launch) || self.unseen.contains(launch)
    }

    fn followup(&mut self, launch: &str, wanted: bool, progressed: bool) {
        if !wanted || progressed {
            self.stalls.remove(launch);
            self.retry.remove(launch);
            if wanted {
                self.checked.remove(launch);
            }
            return;
        }
        let stalls = self.stalls.entry(launch.to_owned()).or_insert(0);
        *stalls = stalls.saturating_add(1);
        self.retry.insert(
            launch.to_owned(),
            tokio::time::Instant::now() + retry_delay(*stalls),
        );
    }

    fn retry_soon(&self) -> bool {
        let horizon = tokio::time::Instant::now() + Duration::from_secs(1);
        !self.dirty.is_empty() || self.retry.values().any(|at| *at < horizon)
    }

    fn observed_terminal(&mut self, launch: &str, checked: tokio::time::Instant) {
        if let Some(last) = self.checked.get_mut(launch) {
            *last = (*last).min(checked);
        }
    }

    fn new(changed: Arc<tokio::sync::Notify>) -> Self {
        let changes = Arc::new(std::sync::Mutex::new(FileChanges::default()));
        let received = changes.clone();
        let followers = followers::Followers::default();
        let subscribed = followers.clone();
        let watcher = NativeWatcher::new(
            move |event: notify::Result<notify::Event>| {
                if let Ok(event) = &event {
                    subscribed.notify(&event.paths);
                }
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
            followers,
            changes,
            roots: BTreeSet::new(),
            active: BTreeSet::new(),
            registration_dirty: true,
            wanted: BTreeSet::new(),
            checked: BTreeMap::new(),
            exited: BTreeMap::new(),
            transcripts: BTreeMap::new(),
            stamps: BTreeMap::new(),
            dirty: BTreeSet::new(),
            attention: BTreeSet::new(),
            working: BTreeSet::new(),
            unseen: BTreeSet::new(),
            stalls: BTreeMap::new(),
            retry: BTreeMap::new(),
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
            self.exited.retain(|launch, _| self.active.contains(launch));
            let previous = self.transcripts.len();
            self.transcripts
                .retain(|launch, _| self.active.contains(launch));
            self.registration_dirty |= previous != self.transcripts.len();
            self.stamps.retain(|launch, _| self.active.contains(launch));
            self.dirty.retain(|launch| self.active.contains(launch));
            self.attention.retain(|launch| self.active.contains(launch));
            self.working.retain(|launch| self.active.contains(launch));
            self.unseen.retain(|launch| self.active.contains(launch));
            self.stalls.retain(|launch, _| self.active.contains(launch));
            self.retry.retain(|launch, _| self.active.contains(launch));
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
        let mut registered = BTreeSet::new();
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
                    registered.insert(root.clone());
                    self.roots.insert(root);
                }
            }
        }
        let transcripts = &self.transcripts;
        for (launch, path) in transcripts {
            if watch_root(path).is_some_and(|root| registered.contains(root))
                || changes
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
        let current = tokio::time::Instant::now();
        let order = || (0..units.len()).map(|offset| (start + offset) % units.len());
        let index = pending
            .and_then(|pending| units.iter().position(|unit| &unit.launch_id == pending))
            .or_else(|| {
                order().find(|index| {
                    let launch = &units[*index].launch_id;
                    self.dirty.contains(launch)
                        && (!self.working.contains(launch)
                            || self
                                .checked
                                .get(launch)
                                .is_none_or(|last| last.elapsed() >= TRANSCRIPT_FLOOR))
                })
            })
            .or_else(|| {
                order().find(|index| {
                    let unit = units[*index];
                    unit.phase == "live" && !self.checked.contains_key(&unit.launch_id)
                })
            })
            .or_else(|| {
                order().find(|index| {
                    self.retry
                        .get(&units[*index].launch_id)
                        .is_some_and(|at| *at <= current)
                })
            })
            .or_else(|| {
                order().find(|index| {
                    let launch = &units[*index].launch_id;
                    self.urgent(launch)
                        && self
                            .checked
                            .get(launch)
                            .is_none_or(|last| last.elapsed() >= Duration::from_secs(1))
                })
            })
            .or_else(|| {
                order().find(|index| {
                    let unit = units[*index];
                    if self.exited.get(&unit.launch_id) == Some(&unit.revision) {
                        return false;
                    }
                    let transcript = transcripts.get(&unit.launch_id);
                    let watched = transcript
                        .and_then(|path| watch_root(path))
                        .is_some_and(|root| self.roots.contains(root));
                    self.checked.get(&unit.launch_id).is_none_or(|last| {
                        last.elapsed()
                            >= Duration::from_secs(if watched && !self.urgent(&unit.launch_id) {
                                30
                            } else {
                                1
                            })
                    })
                })
            })?;
        self.retry.remove(&units[index].launch_id);
        self.exited.remove(&units[index].launch_id);
        self.fresh = self.dirty.remove(&units[index].launch_id)
            || self.urgent(&units[index].launch_id)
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
    let mut delay = retry::Delay::new(Duration::from_secs(2), Duration::from_secs(8));
    let mut retry_after = None;
    while !*stop.borrow() {
        let idle = service.units.as_ref().is_some_and(|context| {
            context
                .observers
                .idle
                .load(std::sync::atomic::Ordering::Relaxed)
        });
        let normal = Duration::from_millis(if idle { 1000 } else { 250 });
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            _ = tokio::time::sleep(retry_after.unwrap_or(normal)) => {}
            _ = changed(&service), if retry_after.is_none() => {}
        }
        if service
            .maintenance
            .load(std::sync::atomic::Ordering::Acquire)
        {
            continue;
        }
        let result = poll(&service).await;
        retry_after = if result
            .as_ref()
            .is_err_and(|failure| failure.code == "store_busy")
        {
            Some(delay.next())
        } else {
            delay.reset();
            None
        };
        if let Err(failure) = result {
            crate::redacted::record(crate::redacted::RuntimeFailure::Observation, &failure);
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
    Verifying(Reader),
    Retry(Box<(Reader, Discovery, ErrorRecord)>),
}

impl<T> Sample<T> {
    fn retry(reader: Reader, pending: Discovery, reason: &str) -> Self {
        Self::Retry(Box::new((
            reader,
            pending,
            error("runtime_observation_unavailable", reason),
        )))
    }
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
    stamp: airship_engine::runtimes::SourceStamp,
    opened: Vec<airship_engine::runtimes::OpenFile>,
    frame: String,
    activity_at: u64,
}

impl Verification {
    fn matches(
        &self,
        reader: &Reader,
        frame: &str,
        activity_at: u64,
        opened: &[airship_engine::runtimes::OpenFile],
    ) -> bool {
        self.frame == frame
            && self.activity_at == activity_at
            && self
                .opened
                .iter()
                .any(|file| file.path == Path::new(&self.path))
            && (self.opened == opened
                || self.opened.iter().all(|file| opened.contains(file))
                    && opened.iter().all(|file| self.opened.contains(file)))
            && reader.verification_stamp(Path::new(&self.path)).as_ref() == Some(&self.stamp)
    }
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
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
    adapter.observe_screen(frame, &mut observation, now() as i64);
    airship_engine::runtimes::ReadTurn {
        title: None,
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
        usage: None,
        offset: state["offset"].as_u64().unwrap_or(0),
    }
}

fn settled(previous: &Value, turn: &airship_engine::runtimes::ReadTurn) -> bool {
    previous["complete"] == true
        && previous["degraded"].is_null()
        && !turn.reset
        && !turn.continuation
        && !turn.reconciliation
        && previous["offset"] == json!(turn.offset)
        && serde_json::to_value(&turn.observation).is_ok_and(|mut observation| {
            observations::keep_dialog_start(&previous["observation"], &mut observation);
            observation == previous["observation"]
        })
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
    files.checked.remove(&unit.launch_id);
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

pub async fn public_unit(service: &Service, unit: &Unit) -> Result<Value, ErrorRecord> {
    let mut value = unit_with_queue(service, unit).await?;
    airship_engine::delivery::omit_delivered(&mut value);
    Ok(value)
}

pub(super) async fn unit_with_queue(service: &Service, unit: &Unit) -> Result<Value, ErrorRecord> {
    unit_with_queue_at(service, unit, now()).await
}

pub(super) async fn unit_with_queue_at(
    service: &Service,
    unit: &Unit,
    at: u64,
) -> Result<Value, ErrorRecord> {
    let mut value = observed_unit(service, unit).await?;
    super::moves::decorate(service, unit, &mut value).await?;
    let extras = session_cmds::framework_status(service, unit).await?;
    value["framework"] = extras["units"][&unit.name].clone();
    units::decorate_capabilities(service, unit, &mut value);
    airship_engine::delivery::mark_waiting(&mut value, at);
    if unit.spec.role == "lane" {
        let askers = units::settle::askers(service).await?;
        units::settle::decorate(service, &mut value, &askers)?;
    }
    Ok(value)
}

pub(super) async fn observed_unit(service: &Service, unit: &Unit) -> Result<Value, ErrorRecord> {
    let projection = projection(service, unit).await?;
    let progress = observations::progress(&service.writer, unit)
        .await
        .map_err(storage_error)?;
    let mut value = observations::public_unit(unit, Some(&projection), progress);
    super::titles::decorate(service, &unit.id, &mut value).await?;
    if projection.fence.launch == unit.launch_id
        && projection.fence.session == unit.session_id
        && value["blocked"].is_null()
        && matches!(
            value["activity"].as_str(),
            Some("idle" | "working" | "unknown" | "starting")
        )
        && let Some(account) = value["account"].as_str()
        && let Some(blocked) =
            airship_engine::runtimes::accounts::limit(&projection.data, account, now() as f64)
    {
        if value["activity"] == "idle" {
            value["activity"] = json!("needs_you");
            value["reason"] = blocked["text"].clone();
            value["wait_reason"] = blocked["text"].clone();
        }
        value["blocked"] = blocked;
    }
    super::lane_run::decorate(service, unit, &mut value)?;
    value["queue"] = delivery::public_queue(service, unit).await?;
    airship_engine::delivery::mark_held(&mut value, &projection);
    super::session_cmds::decorate(service, unit, &mut value).await?;
    if let Some(pending) = policy::pending(service, &unit.id).await?
        && !pending.applied
    {
        if let Some(reason) = pending.failure {
            value["model_warning"] = json!(reason);
        } else {
            value["pending"] = pending.settings();
        }
    }
    Ok(value)
}

#[cfg(test)]
mod tests;
