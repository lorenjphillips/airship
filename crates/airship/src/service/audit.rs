use super::*;
use airship_engine::{
    host::tmux::Pane,
    units::{self, Launcher, Snapshot},
};
use session_cmds::completions;
use std::collections::BTreeMap;
use tokio::sync::oneshot::{self, error::TryRecvError};
use tokio::time::Instant;

#[derive(Default)]
pub(super) struct Background {
    moves: Option<(u64, bool)>,
    active: Option<(u64, bool)>,
    swept: Option<Instant>,
    moves_swept: Option<Instant>,
    delivery: Option<(u64, Vec<String>)>,
    tags: Option<(u64, bool)>,
    notices: Option<u64>,
    reporting: Option<oneshot::Receiver<()>>,
}

async fn pending(
    service: &Service,
    cached: &mut Option<(u64, bool)>,
    request: DbRequest,
) -> Result<bool, ErrorRecord> {
    let revision = super::units::background_revision(service).await?;
    if let Some((_, pending)) = cached.as_ref().filter(|(saved, _)| *saved == revision) {
        return Ok(*pending);
    }
    let pending = match service
        .writer
        .submit(request)
        .await
        .map_err(storage_error)?
    {
        DbReply::Moves(airship_engine::moves::Reply::Records(records)) => {
            records.iter().any(|record| !record.state.terminal())
        }
        DbReply::ConfigControlled(value) => !value
            .as_array()
            .ok_or_else(|| error("internal", "background tag rows unavailable"))?
            .is_empty(),
        _ => return Err(error("internal", "background work unavailable")),
    };
    *cached = Some((revision, pending));
    Ok(pending)
}

impl Background {
    pub(super) async fn completions(
        &mut self,
        service: &Arc<Service>,
    ) -> Result<bool, ErrorRecord> {
        let revision = super::units::revision(service).await?.completions;
        let mut forwarding = {
            let mut schedule = service
                .completion_schedule
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            schedule.observe(revision);
            if let Some(reporting) = &mut self.reporting {
                match reporting.try_recv() {
                    Ok(()) => {}
                    Err(TryRecvError::Empty) => return Ok(true),
                    Err(TryRecvError::Closed) => schedule.retry(completions::FLOOR),
                }
                self.reporting = None;
            }
            let Some(forwarding) = schedule.take_due(&service.tick_gate) else {
                return Ok(false);
            };
            forwarding
        };
        let (finished, reporting) = oneshot::channel();
        self.reporting = Some(reporting);
        let worker = service.clone();
        let pass = async move {
            completions::pass(&worker, &mut forwarding).await;
            drop(forwarding);
            let _ = finished.send(());
        };
        service.jobs.spawn(pass).await;
        Ok(true)
    }

    pub(super) async fn moves(&mut self, service: &Arc<Service>) -> Result<bool, ErrorRecord> {
        let active = pending(
            service,
            &mut self.active,
            DbRequest::Moves(airship_engine::moves::Request::List { active_only: true }),
        )
        .await?;
        let due = self.swept.is_none_or(|swept| swept.elapsed() >= MOVE_CHECK);
        if due {
            self.swept = Some(Instant::now());
        }
        let unfinished = !active
            && due
            && pending(
                service,
                &mut self.moves,
                DbRequest::Moves(airship_engine::moves::Request::List { active_only: false }),
            )
            .await?;
        if active || unfinished || sweep_due(self.moves_swept) {
            self.moves_swept = Some(Instant::now());
            super::moves::poll(service).await?;
            super::moves::copy_ahead(service).await?;
        }
        Ok(active)
    }

    pub(super) fn next_deadline(&self, service: &Service, idle: Instant) -> Instant {
        let completion = service
            .completion_schedule
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .due
            .filter(|due| *due > Instant::now());
        [
            self.swept.map(|at| at + MOVE_CHECK),
            self.moves_swept.map(|at| at + MOVE_SWEEP),
            completion,
        ]
        .into_iter()
        .flatten()
        .fold(idle, Instant::min)
    }

    pub(super) async fn delivery(
        &mut self,
        service: &Service,
    ) -> Result<Option<Instant>, ErrorRecord> {
        let revision = super::units::background_revision(service).await?;
        let pending = match &self.delivery {
            Some((saved, units)) if *saved == revision => units,
            _ => {
                let units = super::delivery::work_units(service).await?;
                &self.delivery.insert((revision, units)).1
            }
        };
        super::delivery::poll_units(service, pending, now).await
    }

    pub(super) async fn notices(&mut self, service: &Service) -> Result<(), ErrorRecord> {
        let revision = super::units::background_revision(service).await?;
        if self.notices == Some(revision) {
            return Ok(());
        }
        super::config::notify(service).await?;
        self.notices = Some(revision);
        Ok(())
    }

    pub(super) async fn tags(&mut self, service: &Service) -> Result<bool, ErrorRecord> {
        let pending = pending(
            service,
            &mut self.tags,
            DbRequest::ConfigControl(airship_engine::config::control::Request::PendingTags),
        )
        .await?;
        if pending {
            super::config::tags(service).await?;
        }
        Ok(pending)
    }
}

const MOVE_CHECK: Duration = Duration::from_secs(5);
const MOVE_SWEEP: Duration = Duration::from_secs(60);

fn sweep_due(swept: Option<Instant>) -> bool {
    swept.is_none_or(|at| at.elapsed() >= MOVE_SWEEP)
}

#[derive(Default)]
pub(super) struct Stable {
    eligible: Option<(u64, Option<Arc<Snapshot>>)>,
    unleased: Option<u64>,
    pub(super) panes: Option<(std::time::Instant, Arc<Vec<Pane>>, u64)>,
}

fn pane_matches(unit: &units::Unit, pane: &Pane) -> bool {
    Some(&pane.id) == unit.pane.as_ref()
        && pane.session == unit.name
        && pane.unit == unit.name
        && pane.launch == unit.launch_id
        && !pane.dead
}

impl Stable {
    pub(super) fn verify(&mut self, launcher: &Launcher) -> storage::Result<bool> {
        self.panes = None;
        let DbReply::UnitsRevision(revision) =
            launcher.writer.submit_blocking(DbRequest::UnitsRevision)?
        else {
            return Err(storage::Error::Closed);
        };
        let revision = revision.units;
        if self
            .eligible
            .as_ref()
            .is_none_or(|(saved, _)| *saved != revision)
        {
            let DbReply::UnitsAudit(snapshot) =
                launcher.writer.submit_blocking(DbRequest::UnitsAudit)?
            else {
                return Err(storage::Error::Closed);
            };
            let DbReply::UnitsRevision(after) =
                launcher.writer.submit_blocking(DbRequest::UnitsRevision)?
            else {
                return Err(storage::Error::Closed);
            };
            if revision != after.units {
                self.eligible = None;
                return Ok(false);
            }
            self.eligible = Some((revision, snapshot));
        }
        let Some((_, Some(snapshot))) = &self.eligible else {
            return Ok(false);
        };
        if self.unleased != Some(revision) {
            let DbReply::Moves(airship_engine::moves::Reply::Records(records)) =
                launcher.writer.submit_blocking(DbRequest::Moves(
                    airship_engine::moves::Request::List { active_only: true },
                ))?
            else {
                return Err(storage::Error::Closed);
            };
            if records.iter().any(|record| {
                snapshot
                    .units
                    .iter()
                    .any(|unit| unit.id == record.binding.unit)
                    && (!record.state.terminal()
                        || airship_engine::moves::rollback::quarantined(record))
            }) {
                return Ok(false);
            }
            self.unleased = Some(revision);
        }
        let live: Vec<_> = snapshot
            .units
            .iter()
            .filter(|unit| unit.closed.is_none() && unit.phase == "live")
            .collect();
        if !live.is_empty() {
            let names: Vec<_> = live.iter().map(|unit| unit.name.as_str()).collect();
            let checked = std::time::Instant::now();
            let (panes, receipts) = launcher
                .server
                .audit_panes(&names)
                .map_err(|failure| storage::Error::Io(io::Error::other(failure)))?;
            let mut processes = BTreeMap::new();
            for unit in live {
                let Some(root) = snapshot
                    .launches
                    .iter()
                    .find(|launch| launch.id == unit.launch_id)
                    .and_then(|launch| launch.root.as_ref())
                else {
                    return Ok(false);
                };
                let process = root.managed()?.process;
                let current = processes.entry(process.pid).or_insert_with(|| {
                    NativeProcessInspector
                        .inspect_metadata(process.pid)
                        .ok()
                        .map(|current| current.identity)
                });
                if current.as_ref() != Some(&process)
                    || receipts.get(&unit.name) != Some(&unit.launch_id)
                    || !panes
                        .iter()
                        .any(|pane| pane_matches(unit, pane) && pane.pid == process.pid)
                {
                    return Ok(false);
                }
            }
            self.panes = Some((checked, Arc::new(panes), revision));
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use airship_engine::{
        host::tmux::{Client, Hosting, Socket},
        units::{Begin, Reply, Request, Spec},
    };

    fn request(launcher: &Launcher, request: Request) -> storage::Result<Reply> {
        match launcher.writer.submit_blocking(DbRequest::Units(request))? {
            DbReply::Units(reply) => Ok(reply),
            _ => Err(storage::Error::Closed),
        }
    }

    #[test]
    fn move_sweep_runs_at_start_and_then_once_a_minute() {
        let now = Instant::now();
        assert!(sweep_due(None));
        assert!(!sweep_due(Some(now)));
        assert!(
            now.checked_sub(MOVE_SWEEP)
                .is_none_or(|past| sweep_due(Some(past)))
        );
    }

    #[test]
    fn background_cache_reuses_empty_work_and_retains_positive_work()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(units::new_launch_id()?);
        std::fs::create_dir(&root)?;
        let outcome = background_fixture(&root);
        std::fs::remove_dir_all(root)?;
        outcome
    }

    fn background_fixture(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let uid = std::fs::metadata(root)?.uid();
        let paths = Paths::resolve(&root.join("home"), uid)?;
        let writer = Arc::new(Writer::open(
            paths,
            "fixture".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )?);
        let (stop, _) = watch::channel(false);
        let service = Service {
            writer,
            home: root.join("home"),
            host: "fixture".into(),
            uid,
            roots: Default::default(),
            units: None,
            generation: String::new(),
            stop,
            ingress: Arc::new(Semaphore::new(1024)),
            jobs: Default::default(),
            tick_gate: Default::default(),
            completion_schedule: Default::default(),
            maintenance: false.into(),
            maintenance_owner: false,
            identity_maintenance: false.into(),
            upgrade_maintenance: false.into(),
            connections: Default::default(),
            uninstall: Default::default(),
        };
        let runtime =
            crate::client::runtime().map_err(|failure| io::Error::other(failure.message))?;
        runtime.block_on(async {
            let mut cached = None;
            let read =
                || DbRequest::Moves(airship_engine::moves::Request::List { active_only: false });
            assert!(
                !pending(&service, &mut cached, read())
                    .await
                    .map_err(|failure| io::Error::other(failure.message))?
            );
            let before = cached;
            assert!(
                !pending(&service, &mut cached, DbRequest::ReadStatus)
                    .await
                    .map_err(|failure| io::Error::other(failure.message))?
            );
            service.writer.submit(DbRequest::Maintain).await?;
            assert!(
                !pending(&service, &mut cached, read())
                    .await
                    .map_err(|failure| io::Error::other(failure.message))?
            );
            assert_ne!(before, cached);
            let (revision, _) = cached.ok_or("missing cached revision")?;
            cached = Some((revision, true));
            assert!(
                pending(&service, &mut cached, DbRequest::ReadStatus)
                    .await
                    .map_err(|failure| io::Error::other(failure.message))?
            );
            Ok(())
        })
    }

    #[test]
    fn writer_changes_invalidate_stable_eligibility_and_changed_panes_refuse()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(units::new_launch_id()?);
        std::fs::create_dir(&root)?;
        let result = fixture(&root);
        std::fs::remove_dir_all(root)?;
        result
    }

    fn fixture(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let uid = std::fs::metadata(root)?.uid();
        let paths = Paths::resolve(&root.join("home"), uid)?;
        let writer = Arc::new(Writer::open(
            paths.clone(),
            "fixture".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )?);
        let launcher = Launcher {
            writer: writer.clone(),
            paths,
            server: Client::new(
                "/fixture/tmux".into(),
                Socket::Name("fixture".into()),
                Default::default(),
            )?
            .managed(Hosting::Unregistered),
            roots: Default::default(),
        };
        let mut audit = Stable::default();
        assert!(audit.verify(&launcher)?);
        assert!(audit.verify(&launcher)?);
        let DbReply::Status(status) = writer.submit_blocking(DbRequest::ReadStatus)? else {
            return Err("status missing".into());
        };
        let caller = identity::verify_local(
            PeerCredentials {
                uid,
                gid: uid,
                pid: Some(42),
            },
            &super::super::status_tests::Inspector(uid),
            &scope("fixture", uid, &[]),
        )?;
        let authorization = Authorization::for_caller(&caller, false, Some("fixture"))?;
        let spec: Spec = serde_json::from_value(json!({
            "role":"fixture","runtime":"stub","cwd":root,"tier":null,
            "model":null,"effort":null,"permissions":"ask","framework":"none",
            "parent":null,"tags":{},"capabilities":[],"oneshot":false,
            "launch":{"unit":"fixture","cwd":root,"unit_dir":root,"mode":"tui",
                "model":null,"effort":null,"permission":"ask","allow":[],"brief":null,
                "prompt":null,"session_id":null,"resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}}
        }))?;
        let Reply::Accepted { mut unit, .. } = request(
            &launcher,
            Request::Begin(Box::new(Begin {
                authorization,
                generation: status.cursor.generation,
                key: RequestKey::generate(now())?,
                command: "start".into(),
                payload: json!({"name":"fixture"}),
                name: "fixture".into(),
                spec: Some(Box::new(spec)),
                launch_id: units::new_launch_id()?,
                slots: 10,
                settled: None,
                dry_run: false,
            })),
        )?
        else {
            return Err("unit missing".into());
        };
        assert!(!audit.verify(&launcher)?);
        assert!(!audit.verify(&launcher)?);
        unit.pane = Some("%1".into());
        let mut pane = Pane {
            id: "%1".into(),
            pid: 42,
            command: "fixture".into(),
            dead: false,
            exit_status: None,
            session: unit.name.clone(),
            window: "fixture".into(),
            unit: unit.name.clone(),
            launch: unit.launch_id.clone(),
            activity_at: Some(1000),
            width: 80,
            height: 24,
        };
        assert!(pane_matches(&unit, &pane));
        pane.dead = true;
        assert!(!pane_matches(&unit, &pane));
        pane.dead = false;
        pane.launch = "replacement".into();
        assert!(!pane_matches(&unit, &pane));
        Ok(())
    }
}
