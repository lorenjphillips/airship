use super::{lifecycle::Admission, *};
use airship_engine::doctor::{Check, Level};
use std::{
    collections::BTreeMap,
    os::fd::AsFd,
    sync::{Mutex, PoisonError, atomic::AtomicUsize},
};
use tokio::{io::Interest, time::Instant};

const DEPARTED: usize = 32;
const NAMED: usize = 5;
const SLOW: Duration = Duration::from_secs(60);
const RECENT: Duration = Duration::from_secs(600);

pub(super) struct Connections {
    pub(super) count: AtomicUsize,
    departed: Arc<Semaphore>,
    open: Mutex<Open>,
}

#[derive(Default)]
struct Open {
    next: u64,
    requests: BTreeMap<u64, (&'static str, Instant)>,
    expired: Option<(&'static str, Instant)>,
}

impl Default for Connections {
    fn default() -> Self {
        Self {
            count: AtomicUsize::new(0),
            departed: Arc::new(Semaphore::new(DEPARTED)),
            open: Mutex::default(),
        }
    }
}

struct Entry<'a> {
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

    fn enter(&self, command: &'static str) -> Entry<'_> {
        let mut open = self.open();
        let id = open.next;
        open.next += 1;
        open.requests.insert(id, (command, Instant::now()));
        Entry {
            connections: self,
            id,
        }
    }

    pub(super) fn slow(&self) -> Vec<Value> {
        self.open()
            .requests
            .values()
            .filter(|(_, started)| started.elapsed() >= SLOW)
            .take(NAMED)
            .map(|(command, started)| {
                json!({"command":command,"seconds":started.elapsed().as_secs()})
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

pub(super) fn check(service: &Service) -> Check {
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

fn waits(invocation: &Invocation) -> bool {
    matches!(
        invocation.command,
        CommandId::DecisionsGet
            | CommandId::HostDeploy
            | CommandId::Exec
            | CommandId::InternalRehydrate
    ) || !matches!(
        airship_engine::moves::response_timeout(invocation.command, &invocation.arguments),
        Ok(None)
    )
}

fn departure(stream: &UnixStream) -> io::Result<impl Future<Output = ()> + use<>> {
    let watched = std::os::unix::net::UnixStream::from(stream.as_fd().try_clone_to_owned()?);
    let watched = UnixStream::from_std(watched)?;
    Ok(async move {
        while let Ok(ready) = watched.ready(Interest::READABLE).await {
            if ready.is_read_closed() {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
}

pub(super) async fn serve(
    stream: &mut UnixStream,
    service: &Arc<Service>,
    caller: &mut VerifiedCaller,
    admission: &mut Admission,
    incoming: Incoming,
) -> io::Result<()> {
    let departed = departure(stream)?;
    let command = incoming.invocation.command.wire();
    let waits = waits(&incoming.invocation);
    let _entry = (!waits).then(|| service.connections.enter(command));
    if !crate::client::safe_read(&incoming.invocation) {
        let control = admission.control();
        let mut work = Box::pin(answer(stream, service, caller, admission, incoming));
        return match race(&mut work, departed).await {
            Left(result) => result,
            Right(()) => {
                let slot = service.connections.departed.clone().try_acquire_owned();
                if slot.is_ok() {
                    control.release();
                }
                work.await
            }
        };
    }
    let id = incoming.id.clone();
    let limit = match incoming.timeout_ms {
        limit @ 1..=30000 if !waits => Duration::from_millis(limit - limit / 30),
        _ => Duration::MAX,
    };
    let work = Box::pin(answer(stream, service, caller, admission, incoming));
    match race(tokio::time::timeout(limit, work), departed).await {
        Left(Ok(result)) => result,
        Right(()) => Ok(()),
        Left(Err(_)) => {
            service.connections.open().expired = Some((command, Instant::now()));
            let slow = service.connections.slow();
            let mut failure = error(
                "timeout",
                format!(
                    "`{command}` did not finish on this host within {} s",
                    limit.as_secs()
                ),
            );
            failure.details = json!({"command":command,"open_requests":slow,"retryable":true});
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
    }
}

async fn answer(
    stream: &mut UnixStream,
    service: &Arc<Service>,
    caller: &mut VerifiedCaller,
    admission: &mut Admission,
    incoming: Incoming,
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
            &id,
            stream,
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
