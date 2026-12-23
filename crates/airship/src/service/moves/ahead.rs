use super::*;
use airship_engine::transport::move_scope::Chunk;
use moves::workspace::{
    ahead::{self, Parcel, Stage, megabytes},
    history::{self, Known, Settled},
};
use std::{collections::BTreeMap, sync::LazyLock};
use tokio::{sync::Mutex, task::AbortHandle, time::Instant};

const AT_ONCE: usize = 3;
const WORTH_IT: u64 = 4 * 1024 * 1024;
const PAUSE: Duration = Duration::from_secs(2);
const SAY: Duration = Duration::from_secs(5);
const STUCK: Duration = Duration::from_secs(2400);

static WORKERS: LazyLock<Mutex<BTreeMap<String, AbortHandle>>> = LazyLock::new(Default::default);

pub(super) fn pending(service: &Service, source: &Record) -> bool {
    let moved = service.home.join("moves").join(&source.binding.id);
    source.binding.source == service.host
        && source.state == State::Leased
        && !matches!(history::settled(&moved), Ok(Some(_)))
}

pub(in crate::service) async fn schedule(service: &Arc<Service>) -> Result<(), ErrorRecord> {
    let request = Request::List { active_only: true };
    let Reply::Records(records) = moves::request(&service.writer, request)
        .await
        .map_err(failure)?
    else {
        return Err(error("internal", "unexpected move job list"));
    };
    let mut workers = WORKERS.lock().await;
    workers.retain(|_, worker| !worker.is_finished());
    for source in records.iter().filter(|it| it.role == Role::Source) {
        let id = &source.binding.id;
        let reserved = records.iter().any(|peer| {
            peer.role == Role::Destination
                && peer.binding.id == *id
                && peer.state == State::Reserved
        });
        let paused = source.report["transport"]["next"]
            .as_u64()
            .is_some_and(|next| next > SystemClock.now());
        if workers.len() < AT_ONCE
            && reserved
            && !paused
            && !workers.contains_key(id)
            && pending(service, source)
        {
            let (service, name) = (service.clone(), id.clone());
            let jobs = service.clone();
            let worker = async move { run(&service, &name).await };
            workers.insert(id.clone(), jobs.jobs.spawn(worker).await);
        }
    }
    Ok(())
}

async fn run(service: &Service, id: &str) {
    let settled = match Box::pin(prepare(service, id)).await {
        Ok(settled) => settled,
        Err(problem) if transport_problem(&problem) => return,
        Err(problem) => Settled {
            base: Vec::new(),
            problem: Some(problem.message),
        },
    };
    if let Ok(source) = record(service, id, Role::Source).await
        && pending(service, &source)
        && !*service.stop.borrow()
        && let Ok(moved) = move_directory(service, id, "")
    {
        let _ = blocking(move || {
            history::settle(&moved, &settled)?;
            ahead::discard(&moved)
        })
        .await;
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, airship_engine::runtimes::AdapterError> + Send + 'static,
) -> Result<T, ErrorRecord> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|failure| error("internal", failure.to_string()))?
        .map_err(adapter_error)
}

fn going(service: &Service) -> impl Fn() -> bool + Send + 'static {
    let stop = service.stop.subscribe();
    move || !*stop.borrow()
}

async fn prepare(service: &Service, id: &str) -> Result<Settled, ErrorRecord> {
    let source = record(service, id, Role::Source).await?;
    let saved = unit(service, &source.binding.unit).await?;
    let (cwd, home) = (PathBuf::from(&saved.spec.cwd), destination_home()?);
    let folder = cwd.clone();
    let Some(known) = blocking(move || history::known(&folder, &home)).await? else {
        return Ok(Settled::default());
    };
    let near = source.binding.destination == service.host;
    let base = if near {
        offer_history(service, &source, known.clone()).await?
    } else {
        ask(service, id, &known).await?
    };
    history::agree(&known, &base).map_err(adapter_error)?;
    let (folder, held) = (cwd.clone(), base.clone());
    let size = blocking(move || history::missing(&folder, &held)).await?;
    if near || size < WORTH_IT {
        return Ok(Settled {
            base,
            problem: None,
        });
    }
    match Box::pin(send(service, id, cwd, base.clone(), size)).await {
        Ok(base) => Ok(Settled {
            base,
            problem: None,
        }),
        Err(problem) if transport_problem(&problem) => Err(problem),
        Err(problem) => Ok(Settled {
            base,
            problem: Some(problem.message),
        }),
    }
}

async fn ask(service: &Service, id: &str, known: &Known) -> Result<Vec<String>, ErrorRecord> {
    let reply = Box::pin(tell(service, id, json!({"known":known}))).await?;
    serde_json::from_value(reply["base"].clone())
        .map_err(|_| error("delegation_invalid", "invalid answer about the history"))
}

async fn tell(service: &Service, id: &str, mut payload: Value) -> Result<Value, ErrorRecord> {
    let mut refused = error("internal", "the destination was not asked");
    payload["precopy"] = json!(true);
    for _ in 0..3 {
        let source = record(service, id, Role::Source).await?;
        if *service.stop.borrow() || !pending(service, &source) {
            return Err(error("preflight_failed", "the move no longer waits here"));
        }
        payload["turn"] = json!(airship_engine::operations::random_hex(8).map_err(storage_error)?);
        let command = CommandId::InternalMoveReserve;
        match Box::pin(remote_data(
            service,
            &source,
            command,
            payload.clone(),
            None,
        ))
        .await
        {
            Ok((_, reply)) => return Ok(reply),
            Err(problem) if problem.code == "delegation_invalid" => refused = problem,
            Err(problem) => return Err(problem),
        }
    }
    Err(refused)
}

async fn say(service: &Service, id: &str, text: &str) {
    if let Ok(source) = record(service, id, Role::Source).await
        && pending(service, &source)
    {
        let _ = wait_reason(service, &source, text).await;
    }
}

async fn send(
    service: &Service,
    id: &str,
    cwd: PathBuf,
    base: Vec<String>,
    size: u64,
) -> Result<Vec<String>, ErrorRecord> {
    let size = megabytes(size);
    let text = format!("packing {size} MB of the project's history");
    say(service, id, &text).await;
    let moved = move_directory(service, id, "")?;
    let (folder, going) = (moved.clone(), going(service));
    let parcel = blocking(move || ahead::gather(&folder, &cwd, &base, &going)).await?;
    let total = parcel.content.bytes;
    let mut said = Instant::now();
    let mut grew = (0, Instant::now());
    let mut part: Option<Chunk> = None;
    while grew.1.elapsed() < STUCK {
        let reply = tell(service, id, json!({"ahead":parcel,"part":part})).await?;
        let stage: Stage = serde_json::from_value(reply["stage"].clone())
            .map_err(|_| error("delegation_invalid", "invalid answer about the copy"))?;
        part = None;
        let text = match stage {
            Stage::Unpacked => return Ok(parcel.tips),
            Stage::Failed(problem) => return Err(error("preflight_failed", problem)),
            Stage::Unpacking => {
                tokio::time::sleep(PAUSE).await;
                "unpacking the project's history on the destination".to_owned()
            }
            Stage::Held(held) => {
                if held > grew.0 {
                    grew = (held, Instant::now());
                }
                let (folder, whole) = (moved.clone(), parcel.clone());
                let next = move || ahead::part(&folder, &whole, held, ahead::PART);
                part = Some(blocking(next).await?);
                let (held, total) = (megabytes(held), megabytes(total));
                format!("copying the project's history: {held} of {total} MB")
            }
        };
        if said.elapsed() >= SAY {
            said = Instant::now();
            say(service, id, &text).await;
        }
    }
    Err(error("preflight_failed", "the copy stopped moving forward"))
}

pub(super) async fn receive(
    service: &Service,
    id: &str,
    payload: &Value,
) -> Result<Stage, ErrorRecord> {
    let invalid = |_| error("delegation_invalid", "invalid copy of the history");
    let parcel: Parcel = serde_json::from_value(payload["ahead"].clone()).map_err(invalid)?;
    let part: Option<Chunk> = serde_json::from_value(payload["part"].clone()).map_err(invalid)?;
    let moved = move_directory(service, id, "")?;
    let (folder, whole) = (moved.clone(), parcel.clone());
    let stage = blocking(move || ahead::accept(&folder, &whole, part.as_ref())).await?;
    if stage != Stage::Held(parcel.content.bytes) {
        return Ok(stage);
    }
    let going = going(service);
    let unpack = async move {
        let _ = blocking(move || ahead::unpack(&moved, &parcel, &going)).await;
    };
    service.jobs.spawn(unpack).await;
    Ok(Stage::Unpacking)
}

pub(super) async fn sendable(
    service: &Service,
    source: &Record,
    cwd: &str,
) -> Result<(), ErrorRecord> {
    let moved = move_directory(service, &source.binding.id, "")?;
    let cwd = PathBuf::from(cwd);
    let checked = blocking(move || {
        let settled = history::settled(&moved)?.unwrap_or_default();
        Ok((history::missing(&cwd, &settled.base)?, settled.problem))
    });
    match checked.await {
        Ok((size, problem)) if size > ahead::AFTER_THE_STOP => {
            let problem = problem.unwrap_or_else(|| "it was committed after the copy".into());
            Err(error(
                "preflight_failed",
                format!(
                    "{} still lacks {} MB of the project's history and at most {} MB can be sent once the session stops: {problem}",
                    source.binding.destination,
                    megabytes(size),
                    megabytes(ahead::AFTER_THE_STOP)
                ),
            ))
        }
        _ => Ok(()),
    }
}
