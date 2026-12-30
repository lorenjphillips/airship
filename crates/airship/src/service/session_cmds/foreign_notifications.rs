use super::*;
use airship_engine::{
    host::tmux::{ForeignServer, Socket},
    runtimes::ReadAdapter,
};
use tokio::{sync::oneshot, time::Instant};

const SCAN_FLOOR: Duration = Duration::from_secs(10);

pub(in crate::service) async fn schedule_watched_notifications(
    service: &Service,
) -> Option<oneshot::Receiver<Result<(), ErrorRecord>>> {
    let context = service.units.as_ref()?;
    let mut last = context
        .observers
        .foreign_scan
        .clone()
        .try_lock_owned()
        .ok()?;
    if last.is_some_and(|at| at.elapsed() < SCAN_FLOOR) {
        return None;
    }

    let home = service.home.clone();
    let server = context.launcher.server.read();
    let writer = service.writer.clone();
    let adapters = context.read_adapters.values().copied().collect::<Vec<_>>();
    let (done, result) = oneshot::channel();
    service
        .jobs
        .spawn(async move {
            let outcome = scan(&home, &server, &writer, &adapters).await;
            *last = Some(Instant::now());
            drop(last);
            if let Err(failure) = &outcome {
                crate::redacted::record(crate::redacted::RuntimeFailure::Observation, failure);
            }
            let _ = done.send(outcome);
        })
        .await;
    Some(result)
}

async fn scan(
    home: &Path,
    server: &ForeignServer,
    writer: &Writer,
    adapters: &[ReadAdapter],
) -> Result<(), ErrorRecord> {
    let raw = units::raw_config(home)?;
    let names = raw["tmux"]["watch"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| vec![json!("default")]);
    for name in names
        .into_iter()
        .filter_map(|name| name.as_str().map(String::from))
        .take(16)
    {
        let socket = if name.starts_with('/') {
            Socket::Path(name.as_str().into())
        } else {
            Socket::Name(name.clone())
        };
        let server = server
            .at_socket(socket)
            .map_err(|e| error("invalid_value", e.to_string()))?;
        let adapters = adapters.to_vec();
        let dialogs = server
            .on_blocking_pool(move |server| {
                let panes = match server.panes() {
                    Ok(panes) => panes,
                    Err(_) => return Ok(Vec::new()),
                };
                let mut dialogs = Vec::new();
                for pane in panes
                    .into_iter()
                    .filter(|pane| pane.unit.is_empty() && pane.launch.is_empty() && !pane.dead)
                    .take(40)
                {
                    let Ok(root) = NativeProcessInspector.inspect(pane.pid) else {
                        continue;
                    };
                    let Ok(tree) =
                        airship_engine::observations::process::descendants(&root.identity)
                    else {
                        continue;
                    };
                    let Some(adapter) = adapters
                        .iter()
                        .find(|adapter| tree.iter().any(|process| adapter.owns_process(process)))
                    else {
                        continue;
                    };
                    let frame = server.capture(&pane.id, 120, false)?;
                    let mut observed = airship_engine::runtimes::Observation {
                        activity: "unknown".into(),
                        reason: String::new(),
                        since: None,
                        blocked: None,
                        draft: String::new(),
                        turn_active: None,
                        session_id: None,
                        transcript: None,
                        ctx_tokens: None,
                        last_message: String::new(),
                        model_seen: None,
                    };
                    adapter.delivery_screen(&frame, &mut observed, now() as i64);
                    dialogs.push((
                        format!("{name}:{}", pane.id),
                        serde_json::to_value(observed.blocked).map_err(|_| {
                            airship_engine::host::tmux::Error::Invalid("blocked projection")
                        })?,
                    ));
                }
                Ok(dialogs)
            })
            .await
            .map_err(|e| error("internal", e.to_string()))?;
        for (unit, blocked) in dialogs {
            airship_engine::notifications::request(
                writer,
                airship_engine::notifications::Request::Blocked { unit, blocked },
            )
            .await
            .map_err(storage_error)?;
        }
    }
    Ok(())
}
