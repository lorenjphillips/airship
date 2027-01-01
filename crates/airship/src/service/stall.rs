use super::*;
use airship_engine::doctor::{Check, Level};
use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    sync::{Mutex, PoisonError, Weak, mpsc},
    time::Instant,
};

const STALL: Duration = Duration::from_secs(180);
const POLL: Duration = Duration::from_secs(15);
const GRACE: Duration = Duration::from_secs(15);
const HOUR: u64 = 3600;
const RESTARTS_PER_HOUR: usize = 3;
const ANSWER: Duration = Duration::from_secs(5);
const SAVE: Duration = Duration::from_secs(5);
const UNSAVED_UPTIME: Duration = Duration::from_secs(1200);
const KEPT: usize = 10;
const FILE: &str = "state/stalls.json";

pub(super) struct Stall(Mutex<Marks>);

struct Marks {
    progress: Instant,
    harm: Option<Instant>,
    restarting: bool,
}

impl Default for Stall {
    fn default() -> Self {
        Self(Mutex::new(Marks {
            progress: Instant::now(),
            harm: None,
            restarting: false,
        }))
    }
}

impl Stall {
    fn marks(&self) -> std::sync::MutexGuard<'_, Marks> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn progress(&self) {
        self.progress_at(Instant::now());
    }

    fn progress_at(&self, at: Instant) {
        self.marks().progress = at;
    }

    pub(super) fn harm(&self) {
        self.marks().harm = Some(Instant::now());
    }

    pub(super) fn restarting(&self) -> bool {
        self.marks().restarting
    }

    fn since(&self, at: Instant, limit: Duration) -> Option<(Instant, bool)> {
        let marks = self.marks();
        (at.duration_since(marks.progress) >= limit).then_some((
            marks.progress,
            marks.harm.is_some_and(|harm| harm > marks.progress),
        ))
    }
}

fn saved(home: &Path) -> Vec<Value> {
    std::fs::read(home.join(FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save(home: &Path, rows: &[Value]) -> io::Result<()> {
    let path = home.join(FILE);
    let next = path.with_extension("json.next");
    let _ = std::fs::remove_file(&next);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&next)?;
    file.write_all(&serde_json::to_vec(rows)?)?;
    file.sync_all()?;
    std::fs::rename(next, path)
}

fn record(home: &Path, managed: bool, open: &[Value], at: u64, again: bool) -> io::Result<bool> {
    let mut rows = saved(home);
    let recent = rows
        .iter()
        .filter(|row| {
            row["restarted"] == true
                && row["at"]
                    .as_u64()
                    .is_some_and(|then| at.saturating_sub(then) < HOUR)
        })
        .count();
    let restart = managed && recent < RESTARTS_PER_HOUR;
    if again && !restart {
        return Ok(false);
    }
    if again {
        rows.pop();
    }
    rows.push(json!({"at":at,"restarted":restart,"open_requests":open}));
    let surplus = rows.len().saturating_sub(KEPT);
    rows.drain(..surplus);
    save(home, &rows)?;
    Ok(restart)
}

fn within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (done, result) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("service-stall-save".into())
        .spawn(move || {
            let _ = done.send(work());
        })
        .ok()?;
    result.recv_timeout(limit).ok()
}

fn answers(home: &Path) -> bool {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return true;
    };
    match runtime.block_on(crate::client::greet(home, ANSWER)) {
        Ok(_) => true,
        Err(failure) => failure.details["stage"] == "authentication",
    }
}

fn poll_until_stopped(ended: mpsc::Receiver<()>) -> impl Fn(Duration) -> Option<Instant> {
    move |poll| {
        (ended.recv_timeout(poll) == Err(mpsc::RecvTimeoutError::Timeout)).then(Instant::now)
    }
}

fn watch(
    service: &Weak<Service>,
    managed: bool,
    mut next_poll: impl FnMut(Duration) -> Option<Instant>,
    [limit, poll, grace]: [Duration; 3],
    answers: impl Fn(&Path) -> bool,
    exit: impl FnOnce(),
) {
    let started = Instant::now();
    let mut reported = None;
    while let Some(at) = next_poll(poll) {
        let Some(service) = service.upgrade() else {
            return;
        };
        let stall = &service.connections.stall;
        let Some((since, harmed)) = stall.since(at, limit) else {
            continue;
        };
        if !harmed && service.connections.slow().is_empty() && answers(&service.home) {
            continue;
        }
        let again = reported == Some(since);
        let home = service.home.clone();
        let open = service.connections.open_longest();
        let restart = match within(SAVE, move || record(&home, managed, &open, now(), again)) {
            Some(Ok(restart)) => {
                reported = Some(since);
                restart
            }
            Some(Err(_)) | None => managed && started.elapsed() >= UNSAVED_UPTIME,
        };
        if restart {
            stall.marks().restarting = true;
            service.stop.send_replace(true);
            drop(service);
            std::thread::sleep(grace);
            return exit();
        }
    }
}

fn supervised() -> bool {
    if cfg!(target_os = "macos") {
        std::os::unix::process::parent_id() == 1
    } else {
        std::env::var("SYSTEMD_EXEC_PID").is_ok_and(|pid| pid == std::process::id().to_string())
    }
}

pub(super) fn guard(service: &Arc<Service>) -> io::Result<mpsc::SyncSender<()>> {
    let (alive, ended) = mpsc::sync_channel(1);
    let watched = Arc::downgrade(service);
    let managed = supervised()
        && airship_engine::install::state(&service.home)
            .ok()
            .flatten()
            .is_some_and(|state| state.scheduler);
    std::thread::Builder::new()
        .name("service-stall".into())
        .spawn(move || {
            let times = [STALL, POLL, GRACE];
            watch(
                &watched,
                managed,
                poll_until_stopped(ended),
                times,
                answers,
                || std::process::exit(1),
            );
        })?;
    Ok(alive)
}

pub(super) fn check(home: &Path) -> Option<Check> {
    let last = saved(home).pop()?;
    let ago = now().saturating_sub(last["at"].as_u64()?);
    if ago >= 24 * HOUR {
        return None;
    }
    let outcome = if last["restarted"] == true {
        "The service stopped making progress and restarted itself"
    } else {
        "The service stopped making progress and was not restarted"
    };
    let open = last["open_requests"]
        .as_array()
        .map(|rows| requests::describe(rows))
        .filter(|open| !open.is_empty())
        .map_or_else(String::new, |open| format!("; open then: {open}"));
    Some(
        Check::new("service.stall", Level::Warn, outcome)
            .detail(format!("{} min ago{open}", ago / 60))
            .remedy("report the requests named here; if commands still hang, run airship service ensure --operator"),
    )
}

#[cfg(test)]
mod tests;
