use super::*;
use airship_engine::{
    runtimes::AdapterError,
    units::{self as engine_units, LocationQuery},
};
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

fn unavailable() -> AdapterError {
    AdapterError {
        code: "internal".into(),
        message: "units are unavailable".into(),
    }
}

fn locations(writer: &Writer, query: LocationQuery) -> Result<engine_units::Reply, AdapterError> {
    let request = DbRequest::Units(engine_units::Request::Locations(query));
    match writer.submit_blocking(request) {
        Ok(DbReply::Units(reply)) => Ok(reply),
        _ => Err(unavailable()),
    }
}

fn occupied(writer: &Writer, path: &Path, own: Option<&str>) -> Result<bool, AdapterError> {
    let real = path.canonicalize();
    let real = real.as_deref().unwrap_or(path);
    let mut paths = vec![path.to_string_lossy().into_owned()];
    if real != path {
        paths.push(real.to_string_lossy().into_owned());
    }
    let query = LocationQuery::Workspace {
        paths,
        own: own.map(str::to_owned),
    };
    let engine_units::Reply::Workspace { occupied, open } = locations(writer, query)? else {
        return Err(unavailable());
    };
    Ok(occupied || retention::occupied_paths(path, &open))
}

fn occupied_for_cleanup(
    writer: &Writer,
    path: &Path,
    own: Option<&str>,
) -> Result<bool, AdapterError> {
    let used = occupied(writer, path, own)?;
    if used || own.is_some() {
        return Ok(used);
    }
    let mut cursor = Some(Default::default());
    while let Some(page) = cursor {
        let engine_units::Reply::SavedFolders { paths, next } =
            locations(writer, LocationQuery::SavedFolders(page))?
        else {
            return Err(unavailable());
        };
        if retention::occupied_paths(path, &paths) {
            return Ok(true);
        }
        cursor = next;
    }
    Ok(false)
}

fn clean(writer: &Writer, cleanup: &Cleanup, view: &View) -> Cleaned {
    cleanup.clean(view, SystemClock.now(), &|path, own| {
        occupied_for_cleanup(writer, path, own)
    })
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
        let cleaned = tokio::task::spawn_blocking(move || clean(&writer, &cleanup, &view));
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

    #[test]
    fn cleanup_keeps_an_aborted_workspace_while_a_closed_folder_links_to_it()
    -> crate::service::units::start_tests::TestResult {
        use std::{fs, os::unix::fs::symlink};
        let root = crate::service::units::start_tests::Fixture::new()?;
        let paths = Paths::resolve(&root.0.join("service"), fs::metadata(&root.0)?.uid())?;
        let record = super::super::tests::record(State::Aborted);
        let cleanup = Cleanup {
            host: record.binding.destination.clone(),
            home: paths.home().into(),
            days: 7,
        };
        let writer = Writer::open(
            paths.clone(),
            cleanup.host.clone(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )?;
        let saved = root.0.join("old");
        fs::create_dir(&saved)?;
        let spec = json!({"cwd":saved,"launch":{"cwd":saved}});
        rusqlite::Connection::open(paths.database())?.execute(
            "INSERT INTO units VALUES('old','old',?1,?2,'launch',NULL,NULL,'closed',NULL,1,1,2,'move')",
            rusqlite::params![cleanup.host, spec.to_string()],
        )?;
        let workspace = cleanup
            .home
            .join("moves")
            .join(&record.binding.id)
            .join("workspace");
        fs::create_dir_all(&workspace)?;
        let view = View {
            source: None,
            destination: Some(record),
            attempts: vec![],
            events: vec![],
        };
        let run = || clean(&writer, &cleanup, &view);
        fs::remove_dir(&saved)?;
        symlink(&workspace, &saved)?;
        assert!(!occupied(&writer, &workspace, None)?);
        assert!(run().errors.is_empty());
        assert!(saved.is_dir() && workspace.is_dir());
        fs::remove_file(&saved)?;
        assert!(run().errors.is_empty());
        assert!(!workspace.exists());
        fs::create_dir(&workspace)?;
        writer.on_submission(Box::new(|request| {
            if matches!(
                request,
                DbRequest::Units(engine_units::Request::Locations(
                    LocationQuery::SavedFolders(_)
                ))
            ) {
                return Err(storage::Error::StoreBusy);
            }
            Ok(())
        }))?;
        assert!(!run().errors.is_empty());
        assert!(workspace.is_dir());
        Ok(())
    }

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
