use super::*;

const FRESH: Duration = Duration::from_secs(30);
const APP_SEEN: Duration = Duration::from_secs(20);

struct Memo {
    home: PathBuf,
    brief: bool,
    revision: u64,
    built: std::time::Instant,
    host: Value,
}

static MEMOS: tokio::sync::Mutex<Vec<Memo>> = tokio::sync::Mutex::const_new(Vec::new());
static SEEN: std::sync::Mutex<Vec<(PathBuf, std::time::Instant)>> =
    std::sync::Mutex::new(Vec::new());

pub(super) fn app_seen_due(home: &Path) -> bool {
    let Ok(mut seen) = SEEN.lock() else {
        return true;
    };
    let now = std::time::Instant::now();
    match seen.iter_mut().find(|(saved, _)| saved == home) {
        Some((_, at)) if now.saturating_duration_since(*at) < APP_SEEN => false,
        Some((_, at)) => {
            *at = now;
            true
        }
        None => {
            seen.retain(|(_, at)| now.saturating_duration_since(*at) < APP_SEEN);
            seen.push((home.to_path_buf(), now));
            true
        }
    }
}

pub(super) async fn host(service: &Service, brief: bool) -> Result<Value, ErrorRecord> {
    reuse(service, brief, || async {
        let status = service.status().await?;
        delivery::host_status(service, &status, brief).await
    })
    .await
}

pub(super) async fn reuse<F, Fut>(
    service: &Service,
    brief: bool,
    build: F,
) -> Result<Value, ErrorRecord>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Value, ErrorRecord>>,
{
    let revision = units::background_revision(service).await?;
    if let Some(memo) = MEMOS.lock().await.iter().find(|memo| {
        memo.home == service.home
            && memo.brief == brief
            && memo.revision == revision
            && memo.built.elapsed() < FRESH
    }) {
        return Ok(memo.host.clone());
    }
    let host = build().await?;
    let mut memos = MEMOS.lock().await;
    memos.retain(|memo| {
        !(memo.home == service.home && memo.brief == brief) && memo.built.elapsed() < FRESH
    });
    memos.push(Memo {
        home: service.home.clone(),
        brief,
        revision,
        built: std::time::Instant::now(),
        host: host.clone(),
    });
    Ok(host)
}
