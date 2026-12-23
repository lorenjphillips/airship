#[cfg(test)]
mod dialog_tests;
mod http;
mod reports;
mod snapshots;
#[cfg(test)]
mod transcript_tests;

use crate::{
    client,
    service::{error, now},
};
use airship_engine::server::mobile::read_token;
use airship_protocol::{
    CommandId,
    ipc::Invocation,
    public::{Envelope, ErrorRecord},
};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::{Semaphore, watch},
    task::JoinSet,
};

const MAX_RESPONSE: usize = 2 * 1024 * 1024;

struct Context {
    home: PathBuf,
    host: String,
    origin: String,
    port: u16,
    uid: u32,
    active: Arc<Semaphore>,
    routes: http::Routes,
    snapshots: snapshots::Cache,
}
fn unknown() -> ErrorRecord {
    let mut failure = error(
        "mobile_outcome_unknown",
        "mobile operation outcome is unknown; inspect current state before a new action",
    );
    failure.details = json!({"outcome":"unknown","retry":false});
    failure
}
fn matches_transcript(controller: &str, invocation: &Invocation, envelope: &Envelope) -> bool {
    let Some((host, _)) = invocation
        .arguments
        .get("target")
        .and_then(Value::as_str)
        .and_then(|target| target.split_once(':'))
    else {
        return false;
    };
    let refused = !envelope.ok && envelope.error.is_some() && envelope.data.is_null();
    refused && envelope.host == controller
        || envelope.host == host
            && (refused
                || envelope.data["host"] == host
                    && invocation
                        .arguments
                        .get("session")
                        .is_none_or(|session| envelope.data["session_id"] == *session))
}

fn matches_dialog(invocation: &Invocation, envelope: &Envelope) -> bool {
    let Some((host, unit)) = invocation
        .arguments
        .get("target")
        .and_then(Value::as_str)
        .and_then(|s| s.split_once(':'))
    else {
        return false;
    };
    if envelope.host != host {
        return false;
    }
    let current = |data: &Value| {
        let prompt = &data["blocked"];
        data["unit_id"] == unit
            && data["choices"].is_array()
            && (data.get("blocked").is_some_and(Value::is_null)
                || matches!(prompt["kind"].as_str(), Some("permission" | "question"))
                    && prompt["source"] == "screen"
                    && prompt["fingerprint"]
                        .as_str()
                        .is_some_and(|fp| !fp.is_empty())
                    && prompt["options"].is_array())
    };
    if !envelope.ok {
        return envelope.data.is_null()
            && envelope
                .error
                .as_ref()
                .is_some_and(|failure| failure.details.get("current").is_none_or(current));
    }
    if envelope.error.is_some() {
        return false;
    }
    let data = &envelope.data;
    if let Some(choice) = invocation.arguments.get("choose") {
        data["unit_id"] == unit
            && data["result"] == "chosen"
            && data["cleared"] == true
            && data["fingerprint"] == invocation.arguments["fingerprint"]
            && data["chose"]
                .as_u64()
                .is_some_and(|index| choice == &index.to_string())
    } else {
        current(data)
    }
}

async fn operation(context: &Context, invocation: &Invocation) -> Envelope {
    bounded_reply(&context.host, invocation, async {
        if invocation.command == CommandId::Lane
            && !http::lane::advertised(&context.home, invocation).await
        {
            return Ok(Envelope::failure(
                "lane",
                &context.host,
                error(
                    "invalid_value",
                    "Check the configured lane role, reference and tier. Refresh launch options.",
                ),
            ));
        }
        client::request_envelope(&context.home, invocation.clone()).await
    })
    .await
}

async fn bounded_reply(
    host: &str,
    invocation: &Invocation,
    reply: impl Future<Output = Result<Envelope, ErrorRecord>>,
) -> Envelope {
    let command = invocation.command.wire();
    match tokio::time::timeout(Duration::from_secs(45), reply).await {
        Ok(Ok(envelope))
            if envelope.schema == "airship/v1"
                && envelope.command == command
                && (invocation.command != CommandId::Show
                    || invocation
                        .arguments
                        .get("target")
                        .and_then(Value::as_str)
                        .and_then(|target| target.split_once(':'))
                        .is_some_and(|(host, id)| {
                            envelope.host == host && envelope.data["unit"]["unit_id"] == id
                        }))
                && (invocation.command != CommandId::Dialog
                    || matches_dialog(invocation, &envelope))
                && (invocation.command != CommandId::Transcript
                    || matches_transcript(host, invocation, &envelope)) =>
        {
            envelope
        }
        _ => Envelope::failure(command, host, unknown()),
    }
}
async fn refusal(
    stream: &mut TcpStream,
    status: u16,
    host: &str,
    failure: ErrorRecord,
) -> io::Result<()> {
    let envelope = Envelope::failure("mobile serve", host, failure);
    let bytes = serde_json::to_vec(&envelope).map_err(io::Error::other)?;
    response(stream, status, &bytes).await
}
async fn response(stream: &mut TcpStream, status: u16, bytes: &[u8]) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\n\r\n",
        if status == 200 {
            "OK"
        } else {
            "Request Failed"
        },
        bytes.len()
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(bytes).await?;
        stream.shutdown().await
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "mobile response stalled"))?
}
async fn current_token(context: &Context) -> Result<String, ErrorRecord> {
    let home = context.home.clone();
    let uid = context.uid;
    tokio::task::spawn_blocking(move || read_token(&home, uid))
        .await
        .map_err(|_| error("mobile_token_invalid", "mobile credential unavailable"))?
}
async fn authenticated(context: &Context, token: &str) -> bool {
    current_token(context)
        .await
        .is_ok_and(|current| current == token)
}

async fn connection(
    mut stream: TcpStream,
    context: Arc<Context>,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let _active = match tokio::time::timeout(
        Duration::from_secs(5),
        context.active.clone().acquire_owned(),
    )
    .await
    {
        Ok(Ok(permit)) => permit,
        _ => return Ok(()),
    };
    if *shutdown.borrow() {
        return Ok(());
    }
    let token = match current_token(&context).await {
        Ok(token) => token,
        Err(failure) => return refusal(&mut stream, 403, &context.host, failure).await,
    };
    let route = match tokio::time::timeout(
        Duration::from_secs(5),
        http::receive(
            &mut stream,
            &context.origin,
            context.port,
            &token,
            &context.routes,
        ),
    )
    .await
    {
        Ok(Ok(route)) => route,
        result => {
            let failure = match result {
                Ok(Err(failure)) => failure,
                _ => http::Failure::refused(400),
            };
            return refusal(
                &mut stream,
                failure.status,
                &context.host,
                error(failure.code, "mobile request refused"),
            )
            .await;
        }
    };
    if !authenticated(&context, &token).await || *shutdown.borrow() {
        return refusal(
            &mut stream,
            401,
            &context.host,
            error("mobile_unauthorized", "mobile credential revoked"),
        )
        .await;
    }
    if route.stream {
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nCache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\n\r\n").await?;
        loop {
            if !authenticated(&context, &token).await || *shutdown.borrow() {
                break;
            }
            let envelope = tokio::select! {
                result=operation(&context,&route.invocation)=>result,
                _=shutdown.changed()=>break,
            };
            let mut bytes = context.routes.encode(&envelope)?;
            if bytes.len() > MAX_RESPONSE {
                break;
            }
            bytes.push(b'\n');
            if !authenticated(&context, &token).await {
                break;
            }
            tokio::time::timeout(Duration::from_secs(5), stream.write_all(&bytes))
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "mobile stream stalled"))??;
            tokio::select! {_=tokio::time::sleep(Duration::from_secs(1))=>{},_=shutdown.changed()=>break}
        }
        return stream.shutdown().await;
    }
    if !route.report && snapshots::supports(route.invocation.command) {
        let command = route.invocation.command.wire();
        if let Some(bytes) = snapshot_bytes(&context, route.invocation).await {
            return response(&mut stream, 200, &bytes).await;
        }
        let failed = Envelope::failure(command, &context.host, unknown());
        return response(&mut stream, 502, &context.routes.encode(&failed)?).await;
    }
    let mut envelope = operation(&context, &route.invocation).await;
    if route.invocation.command == CommandId::Folders {
        route.project_folders(&mut envelope);
    }
    if route.report {
        reports::project(route.invocation.command, &mut envelope);
    }
    let (status, bytes) = single_response(&context.routes, &context.host, envelope)?;
    response(&mut stream, status, &bytes).await
}

fn single_response(
    routes: &http::Routes,
    host: &str,
    mut envelope: Envelope,
) -> io::Result<(u16, Vec<u8>)> {
    if envelope.command == CommandId::Dialog.wire()
        && let Some(failure) = &mut envelope.error
    {
        if !failure.details.is_object() {
            failure.details = json!({});
        }
        if !routes.capabilities().contains("dialog-read")
            && let Some(details) = failure.details.as_object_mut()
        {
            details.remove("current");
        }
        if failure.code == "dialog_unconfirmed"
            || failure.details["operation_id"].is_string()
                && failure.details["outcome"] != "not_attempted"
        {
            failure.details["outcome"] = json!("unknown");
            failure.details["retry"] = json!(false);
        }
    }
    if !unavailable(&envelope)
        && let Ok(bytes) = routes.encode(&envelope)
        && bytes.len() <= MAX_RESPONSE
    {
        return Ok((200, bytes));
    }
    let failed = Envelope::failure(&envelope.command, host, unknown());
    Ok((502, routes.encode(&failed)?))
}

fn unavailable(envelope: &Envelope) -> bool {
    envelope.error.as_ref().is_some_and(|failure| {
        matches!(
            failure.code.as_str(),
            "mobile_outcome_unknown" | "operation_outcome_unknown" | "service_unavailable"
        )
    })
}

async fn snapshot_bytes(context: &Context, invocation: Invocation) -> Option<Arc<[u8]>> {
    tokio::time::timeout(
        Duration::from_secs(45),
        context
            .snapshots
            .read(invocation.clone(), operation(context, &invocation)),
    )
    .await
    .ok()?
}

pub async fn serve(home: &Path, host: &str, plan: Value) -> Result<Value, ErrorRecord> {
    let routes = http::Routes::from_plan(&plan)?;
    let port = plan["port"]
        .as_u64()
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port > 0)
        .ok_or_else(|| error("invalid_value", "mobile port is invalid"))?;
    let origin =
        airship_engine::server::mobile::origin(plan["https_origin"].as_str().unwrap_or_default())?;
    if plan["bind"] != "127.0.0.1" {
        return Err(error(
            "mobile_request_refused",
            "mobile listener requires IPv4 loopback",
        ));
    }
    let uid = nix::unistd::geteuid().as_raw();
    let token_home = home.to_owned();
    tokio::task::spawn_blocking(move || read_token(&token_home, uid))
        .await
        .map_err(|_| error("mobile_token_invalid", "mobile credential unavailable"))??;
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .map_err(|_| error("internal", "cannot register mobile shutdown"))?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|_| error("internal", "cannot register mobile shutdown"))?;
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|_| error("unreachable", "mobile loopback listener could not bind"))?;
    let context = Arc::new(Context {
        home: home.to_owned(),
        host: host.into(),
        origin: origin.clone(),
        port,
        uid,
        active: Arc::new(Semaphore::new(4)),
        routes,
        snapshots: snapshots::Cache::default(),
    });
    let json_mode = std::env::var("AIRSHIP_JSON").as_deref() == Ok("1")
        || std::env::args().any(|arg| arg == "--json");
    if json_mode {
        let requested_groups = plan["requested_groups"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let event = json!({
            "schema": "airship/v1",
            "command": "mobile serve",
            "host": host,
            "event": {
                "ts": now(),
                "type": "listening",
                "bind": "127.0.0.1",
                "port": port,
                "https_origin": origin,
                "token_file": home.join("mobile.token"),
                "requested_groups": requested_groups,
                "mobile_capabilities": context.routes.capabilities()
            }
        });
        writeln!(io::stdout().lock(), "{event}")
            .map_err(|_| error("unreachable", "mobile output closed"))?;
    }
    let slots = Arc::new(Semaphore::new(8));
    let (stop, shutdown) = watch::channel(false);
    let mut tasks = JoinSet::new();
    let failure = loop {
        tokio::select! {
            _=interrupt.recv()=>break None,
            _=terminate.recv()=>break None,
            Some(_)=tasks.join_next(), if !tasks.is_empty()=>{},
            result=listener.accept()=>{
                let (stream,peer)=match result {Ok(pair)=>pair,Err(_)=>break Some(error("unreachable","mobile listener failed"))};
                if !peer.ip().is_loopback() {continue;}
                let Ok(slot)=slots.clone().try_acquire_owned() else {continue;};
                let context=context.clone();
                let shutdown=shutdown.clone();
                tasks.spawn(async move {let _slot=slot;let _=connection(stream,context,shutdown).await;});
            }
        }
    };
    drop(listener);
    stop.send_replace(true);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !tasks.is_empty() {
        if tokio::time::timeout_at(deadline, tasks.join_next())
            .await
            .is_err()
        {
            tasks.abort_all();
            break;
        }
    }
    while tasks.join_next().await.is_some() {}
    match failure {
        Some(failure) => Err(failure),
        None => Ok(json!({"stopped_by":"signal"})),
    }
}
