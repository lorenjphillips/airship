use super::*;
use airship_engine::units as engine_units;
use moves::retention::{self, Cleaned, Cleanup, Errors};
use std::{collections::BTreeMap, sync::LazyLock};
use tokio::{sync::Mutex, task::AbortHandle, time::Instant};

const INTERVAL: Duration = Duration::from_secs(3600);
const MOVES_PER_PASS: usize = 8;

#[derive(Default)]
struct Pace {
    worker: Option<AbortHandle>,
    last: Option<Instant>,
    seen: u64,
    cursor: String,
    errors: BTreeMap<String, Errors>,
}

impl Pace {
    fn take(&mut self, records: &[Record]) -> Option<Vec<String>> {
        let finished = || records.iter().filter(|record| record.state.terminal());
        let newest = finished().map(|record| record.updated).max()?;
        if newest <= self.seen && self.last.is_some_and(|last| last.elapsed() < INTERVAL) {
            return None;
        }
        let order: std::collections::BTreeSet<_> = finished()
            .map(|record| {
                let id = &record.binding.id;
                (record.updated <= self.seen, *id <= self.cursor, id.clone())
            })
            .collect();
        self.errors
            .retain(|id, _| order.iter().any(|(_, _, finished)| finished == id));
        self.seen = self.seen.max(newest);
        self.last = Some(Instant::now());
        Some(order.into_iter().map(|(_, _, id)| id).collect())
    }

    fn keep_errors(&mut self, waiting: &[String]) {
        self.errors.retain(|id, _| waiting.contains(id));
    }

    fn record(&mut self, id: &str, errors: Errors) {
        if errors.is_empty() {
            self.errors.remove(id);
        } else {
            self.errors.insert(id.into(), errors);
        }
    }
}

static PACE: LazyLock<Mutex<Pace>> = LazyLock::new(Default::default);

fn cleanup(service: &Service, config: &Value) -> Cleanup {
    Cleanup {
        home: service.home.clone(),
        host: service.host.clone(),
        days: config["moves"]["retain_days"].as_u64().unwrap_or(7).max(1),
    }
}

pub(super) async fn schedule(service: &Service, records: &[Record], config: &Value) {
    let mut pace = PACE.lock().await;
    let running = pace.worker.as_ref().is_some_and(|job| !job.is_finished());
    if !running && let Some(ids) = pace.take(records) {
        let pass = pass(service.writer.clone(), cleanup(service, config), ids);
        pace.worker = Some(service.jobs.spawn(pass).await);
    }
}

fn occupied(
    writer: &Writer,
    path: &Path,
    own: Option<&str>,
) -> Result<bool, airship_engine::runtimes::AdapterError> {
    let real = path.canonicalize();
    let real = real.as_deref().unwrap_or(path);
    let mut paths = vec![path.to_string_lossy().into_owned()];
    if real != path {
        paths.push(real.to_string_lossy().into_owned());
    }
    let request = engine_units::Request::Locations(engine_units::LocationQuery::Workspace {
        paths,
        own: own.map(str::to_owned),
    });
    let result = writer.submit_blocking(DbRequest::Units(request));
    let Ok(DbReply::Units(engine_units::Reply::Workspace { occupied, open })) = result else {
        return Err(airship_engine::runtimes::AdapterError {
            code: "internal".into(),
            message: "units are unavailable".into(),
        });
    };
    Ok(occupied || retention::occupied_paths(path, &open))
}

async fn pass(writer: Arc<Writer>, cleanup: Cleanup, mut ids: Vec<String>) {
    let found = cleanup.clone();
    let search = tokio::task::spawn_blocking(move || {
        ids.retain(|id| found.waiting(id));
        ids
    });
    let Ok(waiting) = search.await else {
        return;
    };
    PACE.lock().await.keep_errors(&waiting);
    let mut handled = 0;
    for id in waiting {
        let request = Request::Inspect { id: id.clone() };
        let Ok(Reply::View(view)) = moves::request(&writer, request).await else {
            continue;
        };
        let (cleanup, writer) = (cleanup.clone(), writer.clone());
        let cleaned = tokio::task::spawn_blocking(move || {
            cleanup.clean(&view, SystemClock.now(), &|path, own| {
                occupied(&writer, path, own)
            })
        });
        let cleaned = cleaned.await.unwrap_or_else(|failure| Cleaned {
            errors: [(id.clone(), failure.to_string())].into(),
            ..Cleaned::default()
        });
        let quiet = !cleaned.changed && cleaned.errors.is_empty();
        PACE.lock().await.record(&id, cleaned.errors);
        if !quiet {
            handled += 1;
            if handled == MOVES_PER_PASS {
                PACE.lock().await.cursor = id;
                return;
            }
        }
    }
    PACE.lock().await.cursor.clear();
}

pub(super) async fn kept(service: &Service, id: &str) -> Option<Value> {
    let view = view(service, id).await.ok()?;
    let writer = service.writer.clone();
    let config = airship_engine::config::document::Document::load(&service.home)
        .and_then(|config| config.resolved(Some(&service.host), "", &service.home));
    let cleanup = cleanup(service, &config.unwrap_or_default());
    let errors = PACE.lock().await.errors.get(id).cloned();
    let id = id.to_owned();
    let kept = move || {
        let path = cleanup.home.join("moves").join(id).join("workspace");
        let used = occupied(&writer, &path, None).ok()?;
        Some(
            cleanup.kept(&view, &errors.unwrap_or_default(), |candidate| {
                candidate == path && used
            }),
        )
    };
    let kept = tokio::task::spawn_blocking(kept).await.ok()??;
    serde_json::to_value(kept).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_pass_follows_a_finished_move_and_is_otherwise_hourly() {
        let finished = |id: &str, updated: u64| {
            let mut record = super::super::tests::record(State::Committed);
            record.binding.id = id.into();
            record.updated = updated;
            record
        };
        let mut records = vec![finished("mv-a", 10), finished("mv-b", 20)];
        let mut pace = Pace::default();
        let ids = pace.take(&records).unwrap_or_default();
        assert_eq!(ids, ["mv-a", "mv-b"]);
        assert_eq!(pace.take(&records), None);
        records.push(finished("mv-c", 30));
        assert_eq!(pace.take(&records).unwrap_or_default()[0], "mv-c");
        assert_eq!(pace.take(&records), None);
        tokio::time::advance(INTERVAL).await;
        pace.cursor = "mv-a".into();
        let ids = pace.take(&records).unwrap_or_default();
        assert_eq!(ids, ["mv-b", "mv-c", "mv-a"]);
        let failed = || Errors::from([("bundle".into(), "denied".into())]);
        pace.record("mv-a", failed());
        pace.record("mv-b", failed());
        pace.record("mv-b", Errors::new());
        assert_eq!(pace.errors.keys().collect::<Vec<_>>(), ["mv-a"]);
        pace.record("mv-b", failed());
        pace.keep_errors(&["mv-a".into(), "mv-c".into()]);
        assert_eq!(pace.errors.keys().collect::<Vec<_>>(), ["mv-a"]);
        records.remove(0);
        tokio::time::advance(INTERVAL).await;
        assert!(pace.take(&records).is_some() && pace.errors.is_empty());
    }
}
