use super::*;
use airship_engine::titles::{Request, request};

pub(super) async fn decorate(
    service: &Service,
    unit: &str,
    value: &mut Value,
) -> Result<(), ErrorRecord> {
    let title = request(&service.writer, Request::Read(unit.into()))
        .await
        .map_err(storage_error)?;
    value["title"] = title["title"].clone();
    value["title_source"] = title["title_source"].clone();
    value["title_edit_supported"] = json!(true);
    Ok(())
}

pub(super) async fn run(service: Arc<Service>) {
    let mut stop = service.stop.subscribe();
    let mut changes = service.writer.title_changes();
    let floor = Duration::from_secs(5);
    let mut earliest = tokio::time::Instant::now();
    while refresh(&service).await.is_err() {
        tokio::select! {
            _ = stop.changed() => return,
            _ = tokio::time::sleep(floor) => {}
        }
    }
    loop {
        tokio::select! {
            _ = stop.changed() => return,
            _ = tokio::time::sleep_until(earliest) => {}
        }
        changes.borrow_and_update();
        let delay = request(&service.writer, Request::NextBackfill).await;
        earliest = tokio::time::Instant::now() + floor;
        let Ok(delay) = delay else {
            continue;
        };
        if delay == 0 {
            let _ = request(&service.writer, Request::Backfill).await;
            continue;
        }
        tokio::select! {
            _ = stop.changed() => return,
            change = changes.changed() => if change.is_err() { return; },
            _ = async {
                match delay.as_u64() {
                    Some(seconds) => tokio::time::sleep(Duration::from_secs(seconds)).await,
                    None => std::future::pending().await,
                }
            } => {}
        }
    }
}

pub(super) async fn refresh(service: &Service) -> Result<(), ErrorRecord> {
    let document = airship_engine::config::document::Document::load(&service.home)?;
    let config = document.resolved(Some(&service.host), "", &service.home)?;
    let mode = config["titles"]["mode"].as_str().unwrap_or("local");
    request(&service.writer, Request::Mode(mode.into()))
        .await
        .map_err(storage_error)?;

    Ok(())
}

pub(super) async fn refresh_path(service: &Service) -> Result<(), ErrorRecord> {
    refresh(service).await?;
    if let Some(context) = &service.units {
        let temporary = std::env::var_os("TMUX_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let socket = context
            .launcher
            .server
            .socket()
            .path(service.uid, &temporary);
        match std::fs::symlink_metadata(socket) {
            Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(failure) => return Err(error("unreachable", failure.to_string())),
            Ok(_) => {}
        }
        context
            .launcher
            .server
            .on_blocking_pool(|server| {
                if server.read().running()? {
                    server.refresh_path()?;
                }
                Ok(())
            })
            .await
            .map_err(|failure| error("unreachable", failure.to_string()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::units::start_tests::{self, Fixture, TestResult, service};
    use airship_engine::observations;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::mpsc;

    fn submissions(
        service: &Service,
        fail_first_mode: bool,
    ) -> TestResult<mpsc::Receiver<Request>> {
        let (send, receive) = mpsc::channel(8);
        let fail = AtomicBool::new(fail_first_mode);
        service.writer.on_submission(Box::new(move |request| {
            if let DbRequest::Units(airship_engine::units::Request::Session(session)) = request
                && let airship_engine::units::session_ops::Request::Titles(title) = session.as_ref()
            {
                send.try_send(title.clone())
                    .map_err(|_| storage::Error::Closed)?;
                if matches!(title, Request::Mode(_)) && fail.swap(false, Ordering::Relaxed) {
                    return Err(storage::Error::StoreBusy);
                }
            }
            Ok(())
        }))?;
        Ok(receive)
    }

    #[test]
    fn idle_titles_submit_no_work_for_ten_minutes() -> TestResult {
        start_tests::run(async {
            tokio::time::pause();
            let fixture = Fixture::new()?;
            let service = Arc::new(service(&fixture.0).await?);
            let mut requests = submissions(&service, false)?;
            let idle = async {
                assert!(
                    matches!(requests.recv().await, Some(Request::Mode(mode)) if mode == "local")
                );
                assert!(matches!(requests.recv().await, Some(Request::NextBackfill)));
                service.writer.submit(DbRequest::Maintain).await?;
                tokio::time::sleep(Duration::from_secs(600)).await;
                assert!(matches!(
                    requests.try_recv(),
                    Err(mpsc::error::TryRecvError::Empty)
                ));
                request(&service.writer, Request::Mode("off".into())).await?;
                assert!(
                    matches!(requests.recv().await, Some(Request::Mode(mode)) if mode == "off")
                );
                assert!(matches!(requests.recv().await, Some(Request::NextBackfill)));
                TestResult::Ok(())
            };
            tokio::select! {
                biased;
                _ = run(service.clone()) => Err("title loop stopped".into()),
                result = idle => result,
            }
        })
    }

    #[test]
    fn failed_startup_refresh_retries_while_stored_mode_is_off() -> TestResult {
        start_tests::run(async {
            tokio::time::pause();
            let fixture = Fixture::new()?;
            let service = Arc::new(service(&fixture.0).await?);
            request(&service.writer, Request::Mode("off".into())).await?;
            let unit =
                crate::service::moves::reservation_tests::bound_unit(&service, "claude").await?;
            let path = fixture.0.join("history.jsonl");
            let message = json!({
                "type":"user","sessionId":unit.session_id,
                "message":{"content":"Improve search results"}
            });
            std::fs::write(&path, message.to_string())?;
            observations::request(
                &service.writer,
                observations::Request::Commit {
                    projection: Box::new(observations::Projection {
                        fence: observations::Fence {
                            unit: unit.id.clone(),
                            launch: unit.launch_id,
                            session: unit.session_id,
                            unit_revision: unit.revision,
                            revision: 0,
                        },
                        runtime: "claude".into(),
                        data: json!({"transcript":path}),
                    }),
                    events: vec![],
                    retain: None,
                    reset: false,
                },
            )
            .await?;
            let mut requests = submissions(&service, true)?;
            let recovery = async {
                assert!(
                    matches!(requests.recv().await, Some(Request::Mode(mode)) if mode == "local")
                );
                let failed = tokio::time::Instant::now();
                assert!(
                    matches!(requests.recv().await, Some(Request::Mode(mode)) if mode == "local")
                );
                assert_eq!(failed.elapsed().as_secs(), 5);
                assert!(matches!(requests.recv().await, Some(Request::NextBackfill)));
                assert!(matches!(requests.recv().await, Some(Request::Backfill)));
                let result = request(&service.writer, Request::Read(unit.id)).await?;
                assert_eq!(result["title"], "Improve search results");
                TestResult::Ok(())
            };
            tokio::select! {
                biased;
                _ = run(service.clone()) => Err("title loop stopped".into()),
                result = recovery => result,
            }
        })
    }
}
