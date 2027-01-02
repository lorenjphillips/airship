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
    let mut configured = refresh(&service).await.is_ok();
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
            if !configured {
                configured = refresh(&service).await.is_ok();
            }
            if configured {
                let _ = request(&service.writer, Request::Backfill).await;
            }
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
    use crate::service::units::start_tests::{Fixture, TestResult, service};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test(start_paused = true)]
    async fn idle_titles_submit_no_work_for_ten_minutes() -> TestResult {
        let fixture = Fixture::new()?;
        let service = Arc::new(service(&fixture.0).await?);
        let submissions = Arc::new(AtomicUsize::new(0));
        let count = submissions.clone();
        service.writer.on_submission(Box::new(move |request| {
            if let DbRequest::Units(airship_engine::units::Request::Session(session)) = request
                && matches!(
                    session.as_ref(),
                    airship_engine::units::session_ops::Request::Titles(_)
                )
            {
                count.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        }))?;
        let idle = async {
            for _ in 0..100_000 {
                if submissions.load(Ordering::Relaxed) >= 2 {
                    break;
                }
                tokio::task::yield_now().await;
            }
            let startup = submissions.load(Ordering::Relaxed);
            assert!(startup >= 2);
            service.writer.submit(DbRequest::Maintain).await?;
            tokio::time::sleep(Duration::from_secs(600)).await;
            assert_eq!(submissions.load(Ordering::Relaxed), startup);
            let after_mode = startup + 1;
            request(&service.writer, Request::Mode("off".into())).await?;
            service.writer.submit(DbRequest::Maintain).await?;
            tokio::time::sleep(Duration::from_secs(5)).await;
            service.stop.send_replace(true);
            assert!(submissions.load(Ordering::Relaxed) > after_mode);
            TestResult::Ok(())
        };
        let ((), result) = tokio::join!(run(service.clone()), idle);
        result
    }
}
