use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::time::Instant;

const FRESH: Duration = Duration::from_secs(30);
const APP_SEEN: Duration = Duration::from_secs(20);

pub(super) struct Memo {
    snapshot: u64,
    generation: String,
    home: PathBuf,
    brief: bool,
    revision: u64,
    built: Instant,
    pub(super) host: Value,
}

static MEMOS: tokio::sync::Mutex<Vec<Arc<Memo>>> = tokio::sync::Mutex::const_new(Vec::new());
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

pub(super) async fn status(
    service: &Service,
    invocation: &Invocation,
    requested: Option<&Value>,
) -> Result<Value, ErrorRecord> {
    let brief = flag(invocation, "brief");
    let (memo, reused) = reuse(service, brief, || async {
        let status = service.status().await?;
        delivery::host_status(service, &status, brief).await
    })
    .await?;
    let mut data = json!({});
    if let Some(requested) = requested {
        let cursor = json!({
            "generation": service.generation,
            "revision": memo.revision,
            "snapshot": memo.snapshot,
            "all": flag(invocation, "all"),
            "no_history": flag(invocation, "no_history"),
        });
        if reused && requested == &cursor {
            return Ok(json!({"watch_cursor": cursor, "unchanged": true}));
        }
        data["watch_cursor"] = cursor;
    }
    let mut host = memo.host.clone();
    public::shape_status(&mut host, invocation);
    data["hosts"] = Value::Array(vec![host]);
    Ok(data)
}

pub(super) async fn reuse<F, Fut>(
    service: &Service,
    brief: bool,
    build: F,
) -> Result<(Arc<Memo>, bool), ErrorRecord>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Value, ErrorRecord>>,
{
    let revision = units::background_revision(service).await?;
    if let Some(memo) = MEMOS.lock().await.iter().find(|memo| {
        memo.home == service.home
            && memo.generation == service.generation
            && memo.brief == brief
            && memo.revision == revision
            && memo.built.elapsed() < FRESH
    }) {
        return Ok((memo.clone(), true));
    }
    static NEXT_SNAPSHOT: AtomicU64 = AtomicU64::new(1);
    let built = Instant::now();
    let snapshot = NEXT_SNAPSHOT.fetch_add(1, Ordering::Relaxed);
    let host = build().await?;
    let memo = Arc::new(Memo {
        generation: service.generation.clone(),
        snapshot,
        home: service.home.clone(),
        brief,
        revision,
        built,
        host,
    });
    let mut memos = MEMOS.lock().await;
    let same_view = |other: &Arc<Memo>| other.home == service.home && other.brief == brief;
    let superseded = memos.iter().any(|other| {
        same_view(other)
            && other.built.elapsed() < FRESH
            && (other.snapshot > snapshot
                || (other.generation == service.generation && other.revision > revision))
    });
    if !superseded && built.elapsed() < FRESH {
        memos.retain(|other| !same_view(other) && other.built.into_std().elapsed() < FRESH);
        memos.push(memo.clone());
    }
    Ok((memo, false))
}
