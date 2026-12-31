use super::{lifecycle::Admission, *};
use airship_engine::doctor::{Check, Level};
use std::{
    collections::BTreeMap,
    os::fd::AsFd,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use tokio::{io::Interest, time::Instant};

const DEPARTED: usize = 32;
const NAMED: usize = 5;
pub(super) const SLOW: Duration = Duration::from_secs(60);
const RECENT: Duration = Duration::from_secs(600);

pub(super) struct Connections {
    pub(super) count: AtomicUsize,
    pub(super) stall: stall::Stall,
    departed: Arc<Semaphore>,
    open: Mutex<Open>,
}

#[derive(Default)]
struct Open {
    next: u64,
    requests: BTreeMap<u64, Request>,
    expired: Option<(&'static str, Instant)>,
}

struct Request {
    command: &'static str,
    started: Instant,
    expected: Duration,
}

impl Default for Connections {
    fn default() -> Self {
        Self {
            count: AtomicUsize::new(0),
            stall: Default::default(),
            departed: Arc::new(Semaphore::new(DEPARTED)),
            open: Mutex::default(),
        }
    }
}

pub(super) struct Entry<'a> {
    connections: &'a Connections,
    id: u64,
}

impl Drop for Entry<'_> {
    fn drop(&mut self) {
        self.connections.open().requests.remove(&self.id);
    }
}

impl Connections {
    fn open(&self) -> std::sync::MutexGuard<'_, Open> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn enter(&self, command: &'static str, expected: Duration) -> Entry<'_> {
        let mut open = self.open();
        let id = open.next;
        open.next += 1;
        let started = Instant::now();
        open.requests.insert(
            id,
            Request {
                command,
                started,
                expected,
            },
        );
        Entry {
            connections: self,
            id,
        }
    }

    pub(super) fn slow(&self) -> Vec<Value> {
        self.longest(|request| request.started.elapsed() >= request.expected)
    }

    pub(super) fn open_longest(&self) -> Vec<Value> {
        self.longest(|_| true)
    }

    fn longest(&self, wanted: impl Fn(&Request) -> bool) -> Vec<Value> {
        self.open()
            .requests
            .values()
            .filter(|request| wanted(request))
            .take(NAMED)
            .map(|request| {
                json!({"command":request.command,"seconds":request.started.elapsed().as_secs()})
            })
            .collect()
    }
}

pub(super) fn describe(slow: &[Value]) -> String {
    slow.iter()
        .map(|row| {
            format!(
                "`{}` for {} s",
                row["command"].as_str().unwrap_or_default(),
                row["seconds"]
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn checks(service: &Service) -> Vec<Check> {
    let mut rows = vec![check(service)];
    rows.extend(stall::check(&service.home));
    rows
}

fn check(service: &Service) -> Check {
    let slow = service.connections.slow();
    let expired = service
        .connections
        .open()
        .expired
        .filter(|(_, at)| at.elapsed() < RECENT);
    let mut found = Vec::new();
    if !slow.is_empty() {
        found.push(format!("open: {}", describe(&slow)));
    }
    if let Some((command, at)) = expired {
        found.push(format!(
            "`{command}` ran out of time {} s ago",
            at.elapsed().as_secs()
        ));
    }
    if found.is_empty() {
        return Check::new("service", Level::Pass, "Host service answered");
    }
    Check::new(
        "service",
        Level::Warn,
        "Host service answered, but some requests are stuck",
    )
    .detail(found.join("; "))
}

pub(super) struct Incoming {
    pub(super) id: String,
    pub(super) generation: String,
    pub(super) request_key: Option<airship_protocol::ipc::RequestKey>,
    pub(super) timeout_ms: u64,
    pub(super) invocation: Invocation,
    pub(super) secret_input: Option<airship_protocol::ipc::SecretInput>,
}

pub(super) struct Reply<'a> {
    pub(super) stream: &'a mut UnixStream,
    pub(super) id: &'a str,
    pub(super) started: &'a AtomicBool,
}

impl Reply<'_> {
    pub(super) fn begin(&self) {
        self.started.store(true, Ordering::Release);
    }
}

fn patience(invocation: &Invocation) -> Option<Duration> {
    match invocation.command {
        CommandId::DecisionsGet => {
            airship_engine::delivery::wait_duration(invocation.arguments.get("wait")).ok()
        }
        CommandId::HostDeploy => Some(Duration::from_secs(900)),
        _ => airship_engine::moves::response_timeout(invocation.command, &invocation.arguments)
            .ok()
            .flatten(),
    }
}

fn watched(stream: &UnixStream) -> io::Result<UnixStream> {
    UnixStream::from_std(stream.as_fd().try_clone_to_owned()?.into())
}

async fn departure(watched: Option<UnixStream>) {
    if let Some(watched) = watched {
        while let Ok(ready) = watched.ready(Interest::READABLE).await {
            if ready.is_read_closed() {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    std::future::pending().await
}

pub(super) async fn serve(
    stream: &mut UnixStream,
    service: &Arc<Service>,
    caller: &mut VerifiedCaller,
    admission: &mut Admission,
    incoming: Incoming,
) -> io::Result<()> {
    let departed = departure(watched(stream).ok());
    let command = incoming.invocation.command.wire();
    let patience = patience(&incoming.invocation);
    let turn = matches!(
        incoming.invocation.command,
        CommandId::Exec | CommandId::InternalRehydrate
    );
    let expected = patience.map_or(SLOW, |patience| patience + SLOW);
    let _entry = (!turn).then(|| service.connections.enter(command, expected));
    let started = AtomicBool::new(false);
    let read = incoming.invocation.command == CommandId::Transcript
        || crate::client::safe_read(&incoming.invocation);
    let control = admission.control();
    let id = incoming.id.clone();
    let limit = match incoming.timeout_ms {
        limit @ 1..=30000 if read && patience.is_none() => {
            Duration::from_millis(limit - limit / 30)
        }
        _ => Duration::MAX,
    };
    let mut work = Box::pin(answer(
        stream, service, caller, admission, incoming, &started,
    ));
    let ended = race(&mut work, race(departed, tokio::time::sleep(limit))).await;
    let left = match ended {
        Left(result) => {
            service.connections.stall.progress();
            return result;
        }
        Right(_) if read && started.load(Ordering::Acquire) => return work.await,
        Right(Left(())) => true,
        Right(Right(())) => false,
    };
    if !read {
        let slot = control
            .held()
            .then(|| service.connections.departed.clone().try_acquire_owned());
        if matches!(slot, Some(Ok(_))) {
            drop(control.release());
        }
        return work.await;
    }
    drop(work);
    if left {
        return Ok(());
    }
    service.connections.stall.harm();
    service.connections.open().expired = Some((command, Instant::now()));
    let mut failure = error(
        "service_unavailable",
        format!(
            "`{command}` did not finish on this host within {} s",
            limit.as_secs()
        ),
    );
    failure.details = json!({"stage":"response","reason":"timeout","retryable":true,"command":command,"open_requests":service.connections.slow()});
    failure.hint =
        Some("Run `airship doctor` on this host to see which requests are stuck.".into());
    let envelope = Envelope::failure(command, &service.host, failure);
    wire::send(
        stream,
        Message::Reply {
            id,
            exit: envelope.exit_code(),
            envelope,
            operation_id: None,
        },
    )
    .await
}

async fn answer(
    stream: &mut UnixStream,
    service: &Arc<Service>,
    caller: &mut VerifiedCaller,
    admission: &mut Admission,
    incoming: Incoming,
    started: &AtomicBool,
) -> io::Result<()> {
    let Incoming {
        id,
        generation,
        request_key,
        timeout_ms,
        invocation,
        secret_input,
    } = incoming;
    let command = invocation.command.wire();
    if invocation.command == CommandId::Status
        && invocation.options.get("dry_run") != Some(&Value::Bool(true))
        && !service
            .maintenance
            .load(std::sync::atomic::Ordering::Acquire)
    {
        let worker = service.clone();
        service
            .jobs
            .spawn(async move {
                let _ = session_cmds::collect_status(&worker).await;
            })
            .await;
    }
    if timeout_ms > 0
        && timeout_ms <= 30000
        && generation == service.generation
        && bridge::route(
            service,
            caller,
            &invocation,
            request_key.clone(),
            secret_input.as_ref(),
            Reply {
                stream,
                id: &id,
                started,
            },
        )
        .await?
    {
        return Ok(());
    }
    let result = if timeout_ms == 0 || timeout_ms > 30000 {
        Err(error("invalid_value", "request timeout outside bounds"))
    } else if generation != service.generation {
        let mut failure = error("idempotency_conflict", "database generation changed");
        failure.details = json!({"reason": "generation"});
        Err(failure)
    } else if let Err(failure) = admission.hold(&invocation) {
        Err(failure)
    } else {
        dispatch_secret(
            service,
            caller,
            &invocation,
            request_key,
            None,
            secret_input,
        )
        .await
    };
    started.store(true, Ordering::Release);
    if invocation.command == CommandId::InternalProviderExec && result.is_ok() {
        match runtime_cmds::provider_execution(service, caller, &invocation).await {
            Ok(permit) => {
                wire::send(
                    stream,
                    Message::ProviderExecution {
                        id,
                        argv: permit.argv,
                        key_env: permit.key_env,
                        env: permit.env,
                        secret_input: permit.secret,
                    },
                )
                .await?
            }
            Err(failure) => {
                let envelope = Envelope::failure(command, &service.host, failure);
                wire::send(
                    stream,
                    Message::Reply {
                        id,
                        exit: envelope.exit_code(),
                        envelope,
                        operation_id: None,
                    },
                )
                .await?;
            }
        }
    } else {
        finish(service, result, id, command, &mut ReplySink::Local(stream)).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
