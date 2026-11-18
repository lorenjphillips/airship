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
    loop {
        let _ = pass(&service).await;
        tokio::select! {
            _ = stop.changed() => return,
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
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

async fn pass(service: &Service) -> Result<(), ErrorRecord> {
    refresh(service).await?;
    request(&service.writer, Request::Backfill)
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
