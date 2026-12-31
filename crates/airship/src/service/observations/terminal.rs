use super::*;
use airship_engine::host::tmux::{ManagedServer, Pane};

const PANES_KEPT: Duration = Duration::from_secs(5);

fn matches_unit(pane: &Pane, unit: &Unit) -> bool {
    unit.pane.as_ref() == Some(&pane.id) && pane.launch == unit.launch_id && pane.unit == unit.name
}

pub(super) async fn record_exit(service: &Service, unit: &Unit) -> Result<(), ErrorRecord> {
    let mut projection = projection(service, unit).await?;
    if !projection.data["finished"].is_null() {
        return Ok(());
    }
    let server = super::super::session_cmds::server(service, unit).await?;
    let panes = server
        .read()
        .on_blocking_pool(|server| server.panes())
        .await
        .map_err(|_| error("not_running", "runtime pane unavailable"))?;
    let Some(pane) = panes
        .iter()
        .find(|pane| matches_unit(pane, unit) && pane.dead)
    else {
        return Ok(());
    };
    projection.data["exit"] = json!(pane.exit_status);
    projection.data["finished"] = json!(now());
    if projection.data["observation"].is_object() {
        projection.data["observation"]["blocked"] = Value::Null;
        projection.data["observation"]["activity"] = json!("stopped");
        projection.data["observation"]["turn_active"] = json!(false);
    }
    commit_projection(service, projection, false).await
}

pub(super) struct Screen {
    pub(super) pane: Pane,
    pub(super) running: bool,
    pub(super) frame: String,
}

#[derive(Default)]
pub(super) struct TerminalEvidence {
    pub(super) panes: Option<PaneEvidence>,
    pub(super) screens: BTreeMap<String, ScreenEvidence>,
}

pub(super) struct PaneEvidence {
    pub(super) checked: std::time::Instant,
    pub(super) socket: airship_engine::host::tmux::Socket,
    pub(super) rows: Arc<Vec<airship_engine::host::tmux::Pane>>,
    pub(super) default_revision: Option<u64>,
}

impl PaneEvidence {
    pub(super) fn default_binding(
        &self,
        socket: &airship_engine::host::tmux::Socket,
        revision: Option<u64>,
    ) -> bool {
        self.socket == *socket
            && self.default_revision.is_some()
            && self.default_revision == revision
    }
}

pub(super) struct ScreenEvidence {
    pub(super) pane: airship_engine::host::tmux::Pane,
    pub(super) process: airship_engine::host::process::ProcessIdentity,
    pub(super) frame: String,
    pub(super) captured: u64,
}

impl ScreenEvidence {
    pub(super) fn unchanged(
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

impl TerminalEvidence {
    pub(super) fn read(
        &mut self,
        managed: &ManagedServer,
        unit: &Unit,
        root: Option<&ManagedRoot>,
        fresh: bool,
    ) -> Result<Screen, ErrorRecord> {
        let unavailable = || error("not_running", "runtime pane unavailable");
        let server = managed.read();
        let id = unit.pane.as_deref().ok_or_else(unavailable)?;
        let mut captured = None;
        let rows = match self.panes.as_ref().filter(|panes| {
            !fresh && panes.socket == *managed.socket() && panes.checked.elapsed() < PANES_KEPT
        }) {
            Some(panes) => panes.rows.clone(),
            None => {
                let checked = std::time::Instant::now();
                let rows = if fresh {
                    let (rows, frame) = server
                        .panes_with_screen(id, true)
                        .map_err(|_| unavailable())?;
                    captured = Some(frame);
                    rows
                } else {
                    server.panes().map_err(|_| unavailable())?
                };
                let rows = Arc::new(rows);
                self.panes = Some(PaneEvidence {
                    checked,
                    socket: managed.socket().clone(),
                    rows: rows.clone(),
                    default_revision: None,
                });
                rows
            }
        };
        let pane = rows
            .iter()
            .find(|pane| matches_unit(pane, unit))
            .ok_or_else(unavailable)?;
        let running =
            !pane.dead && root.is_some_and(|root| managed.process_matches(pane, &root.process));
        let kept = self.screens.get(&unit.launch_id).filter(|screen| {
            !fresh
                && running
                && root.is_some_and(|root| screen.unchanged(pane, &root.process, now()))
        });
        let frame = if let Some(screen) = kept {
            screen.frame.clone()
        } else {
            let frame = match captured {
                Some(frame) => frame,
                None => server
                    .capture_screen(id, true)
                    .map_err(|_| error("not_running", "runtime screen unavailable"))?,
            };
            if let Some(root) = root {
                self.screens.insert(
                    unit.launch_id.clone(),
                    ScreenEvidence {
                        pane: pane.clone(),
                        process: root.process.clone(),
                        frame: frame.clone(),
                        captured: now(),
                    },
                );
            }
            frame
        };
        Ok(Screen {
            pane: pane.clone(),
            running,
            frame,
        })
    }
}
