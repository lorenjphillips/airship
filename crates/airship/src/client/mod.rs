mod requests;
pub(crate) use requests::RESTART_WAIT;
use requests::ensure;
pub use requests::request;
pub(crate) use requests::request_envelope;
use requests::request_envelope_key;
#[cfg(test)]
pub(crate) use requests::safe_read;
pub use requests::status;
use requests::{Runner, outlast_restart};
mod watch;
pub use watch::watch;
#[cfg(test)]
use watch::write_event_line;
mod execution;
pub use execution::execute;
use execution::prepare_input;
pub use execution::provider_exec;
use execution::provider_input;
pub use execution::run;
mod maintenance;
use maintenance::complete_local_upgrade;
use maintenance::finish_uninstall_request;
pub use maintenance::host_upgrade_owner;
pub(crate) use maintenance::upload;

#[cfg(test)]
#[path = "../client_reliability_tests.rs"]
mod reliability_tests;
#[path = "../service/delivery/follow.rs"]
mod transcript_follow;
use crate::{
    async_util::{
        Either::{Left, Right},
        race,
    },
    service::{self, error},
    wire,
};
use airship_engine::operations::RequestKey;
use airship_protocol::{
    CommandId,
    ipc::{Invocation, Message},
    public::{ErrorRecord, EventLine},
};
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::net::UnixStream;

pub fn runtime() -> Result<tokio::runtime::Runtime, ErrorRecord> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(16)
        .enable_all()
        .build()
        .map_err(|e| error("internal", e.to_string()))
}

fn unavailable() -> ErrorRecord {
    connection_failure("transport", "disconnected", true)
}

fn connection_failure(stage: &str, reason: &str, retryable: bool) -> ErrorRecord {
    let mut failure = error(
        "service_unavailable",
        format!("host service {stage} failed ({reason})"),
    );
    failure.details = json!({"stage":stage,"reason":reason,"retryable":retryable});
    failure.hint = Some("Reconnect with airship service ensure --operator; inspect persistent failures with airship doctor --json".into());
    failure
}

fn connection_io(stage: &str, failure: io::Error) -> ErrorRecord {
    let (reason, retryable) = match failure.kind() {
        io::ErrorKind::NotFound => ("socket_missing", true),
        io::ErrorKind::ConnectionRefused => ("connection_refused", true),
        io::ErrorKind::PermissionDenied => ("permission_denied", false),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => ("timeout", true),
        io::ErrorKind::UnexpectedEof
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::NotConnected
        | io::ErrorKind::BrokenPipe => ("disconnected", true),
        _ => ("invalid_transport", false),
    };
    connection_failure(stage, reason, retryable)
}

pub(crate) async fn connect(home: &Path) -> Result<(UnixStream, String, String), ErrorRecord> {
    connect_with_timeout(home, Duration::from_secs(5)).await
}

async fn connect_with_timeout(
    home: &Path,
    timeout: Duration,
) -> Result<(UnixStream, String, String), ErrorRecord> {
    let (stream, generation, host, _) = greet(home, timeout).await?;
    Ok((stream, generation, host))
}

pub(crate) async fn greet(
    home: &Path,
    timeout: Duration,
) -> Result<(UnixStream, String, String, Value), ErrorRecord> {
    let mut stream =
        tokio::time::timeout(timeout, UnixStream::connect(home.join("run/service.sock")))
            .await
            .map_err(|_| connection_failure("connect", "timeout", true))?
            .map_err(|failure| connection_io("connect", failure))?;
    let peer = airship_engine::identity::PeerCredentials::from_stream(&stream)
        .map_err(|failure| connection_io("peer", failure))?;
    if peer.uid != nix::unistd::Uid::effective().as_raw() || peer.pid.is_none() {
        return Err(connection_failure("peer", "owner_mismatch", false));
    }
    tokio::time::timeout(
        timeout,
        wire::send(
            &mut stream,
            Message::Hello {
                supported_minor: vec![0],
                host_id: String::new(),
                generation: String::new(),
                capabilities: Vec::new(),
                limits: json!({}),
            },
        ),
    )
    .await
    .map_err(|_| connection_failure("hello_send", "timeout", true))?
    .map_err(|failure| connection_io("hello_send", failure))?;
    let hello = tokio::time::timeout(timeout, wire::receive(&mut stream))
        .await
        .map_err(|_| connection_failure("hello_receive", "timeout", true))?
        .map_err(|failure| connection_io("hello_receive", failure))?;
    match hello {
        Message::Hello {
            generation,
            host_id,
            supported_minor,
            limits,
            ..
        } if !generation.is_empty()
            && airship_engine::config::valid_id(&host_id)
            && supported_minor.contains(&0) =>
        {
            Ok((stream, generation, host_id, limits))
        }
        Message::Reply { envelope, .. } if !envelope.ok => {
            let mut failure = envelope
                .error
                .ok_or_else(|| connection_failure("hello_receive", "invalid_reply", false))?;
            if failure.code == "service_unavailable" && failure.details["retryable"] == true {
                return Err(failure);
            }
            failure.details =
                json!({"stage":"authentication","reason":failure.code,"retryable":false});
            failure.hint = Some("Run airship doctor --json from the local signed-in session to inspect service access".into());
            Err(failure)
        }
        _ => Err(connection_failure("hello_receive", "invalid_reply", false)),
    }
}

#[derive(Default)]
struct ResyncBudget(u8);

impl ResyncBudget {
    fn retry(&mut self) -> Result<(), ErrorRecord> {
        self.0 += 1;
        if self.0 >= 3 {
            let mut failure = error(
                "store_busy",
                "status snapshot bounds exceeded after three attempts",
            );
            failure.hint = Some("airship status --brief".into());
            return Err(failure);
        }
        Ok(())
    }

    fn completed(&mut self) {
        self.0 = 0;
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod provider_input_tests;

pub(crate) fn complete_status_snapshot(
    host: &str,
    snapshot: &mut Value,
) -> Result<Value, ErrorRecord> {
    if snapshot["id"] != host || !snapshot["units"].is_array() {
        return Err(error(
            "internal",
            "status snapshot host or units are missing",
        ));
    }
    service::bound_status(snapshot)?;
    Ok(std::mem::take(snapshot))
}
