use super::*;
use crate::service::units::start_tests::{
    Fixture, TestResult, failure, invocation, request_key, run, service,
};
use tokio::io::AsyncReadExt;

struct Client {
    stream: UnixStream,
    served: tokio::task::JoinHandle<io::Result<()>>,
}

async fn ask(
    service: &Arc<Service>,
    connections: &Arc<Semaphore>,
    invocation: Invocation,
    timeout_ms: u64,
) -> TestResult<Client> {
    ask_over(
        UnixStream::pair()?,
        "request".into(),
        service,
        connections,
        invocation,
        timeout_ms,
    )
    .await
}

async fn ask_over(
    (stream, mut server): (UnixStream, UnixStream),
    id: String,
    service: &Arc<Service>,
    connections: &Arc<Semaphore>,
    invocation: Invocation,
    timeout_ms: u64,
) -> TestResult<Client> {
    let mut admission = Admission::new(
        connections.clone().try_acquire_owned()?,
        Arc::new(Semaphore::new(1)),
    );
    let mut caller = settings::service_caller(service).await.map_err(failure)?;
    let incoming = Incoming {
        id,
        generation: service.generation.clone(),
        request_key: Some(request_key()?),
        timeout_ms,
        invocation,
        secret_input: None,
    };
    let service = service.clone();
    let served = tokio::spawn(async move {
        serve(&mut server, &service, &mut caller, &mut admission, incoming).await
    });
    Ok(Client { stream, served })
}

fn whoami() -> Invocation {
    Invocation {
        command: CommandId::Whoami,
        arguments: Default::default(),
        options: Default::default(),
    }
}

async fn block_jobs(service: &Arc<Service>) -> tokio::task::JoinHandle<()> {
    service.jobs.spawn(std::future::pending()).await;
    let blocked = service.clone();
    let holder = tokio::spawn(async move { blocked.jobs.drain().await });
    tokio::task::yield_now().await;
    holder
}

async fn free(connections: &Semaphore, expected: u32) -> TestResult {
    let permits = tokio::time::timeout(
        crate::service::tests::HANG_GUARD,
        connections.acquire_many(expected),
    )
    .await??;
    drop(permits);
    Ok(())
}

async fn admitted(service: &Service, count: usize) -> TestResult {
    tokio::time::timeout(crate::service::tests::HANG_GUARD, async {
        while service.connections.open_longest().len() != count {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    Ok(())
}

#[test]
fn stuck_reads_release_their_connections_when_clients_leave() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = Arc::new(service(&fixture.0).await?);
        let connections = Arc::new(Semaphore::new(4));
        let holder = block_jobs(&service).await;
        crate::service::tests::with_frozen_time(async {
            let mut clients = Vec::new();
            for _ in 0..4 {
                clients.push(ask(&service, &connections, whoami(), 30000).await?);
            }
            admitted(&service, 4).await?;
            assert!(clients.iter().all(|client| !client.served.is_finished()));
            assert_eq!(connections.available_permits(), 0);
            drop(clients);
            free(&connections, 4).await?;
            assert!(service.connections.open().requests.is_empty());
            TestResult::Ok(())
        })
        .await??;
        holder.abort();
        let _ = holder.await;
        let mut next = ask(&service, &connections, whoami(), 30000).await?;
        let Message::Reply { envelope, .. } = wire::receive(&mut next.stream).await? else {
            return Err("reply missing".into());
        };
        assert!(envelope.ok);
        Ok(())
    })
}

#[test]
fn a_stuck_read_ends_at_its_time_limit_and_doctor_names_it() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = Arc::new(service(&fixture.0).await?);
        let connections = Arc::new(Semaphore::new(1));
        assert_eq!(check(&service).level, Level::Pass);
        let _holder = block_jobs(&service).await;
        tokio::time::pause();
        let mut client = ask(&service, &connections, whoami(), 300).await?;
        let Message::Reply { envelope, .. } = wire::receive(&mut client.stream).await? else {
            return Err("reply missing".into());
        };
        let refused = envelope.error.ok_or("error missing")?;
        assert_eq!(refused.code, "service_unavailable");
        assert_eq!(refused.details["reason"], "timeout");
        assert_eq!(refused.details["retryable"], true);
        assert_eq!(refused.details["command"], "whoami");
        free(&connections, 1).await?;
        let row = check(&service);
        assert_eq!(row.level, Level::Warn);
        assert!(row.detail.contains("`whoami`"), "{}", row.detail);
        Ok(())
    })
}

#[test]
fn the_time_limit_never_cuts_into_a_reply_that_has_started() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = Arc::new(service(&fixture.0).await?);
        let connections = Arc::new(Semaphore::new(1));
        let (client, server) = UnixStream::pair()?;
        rustix::net::sockopt::set_socket_send_buffer_size(&server, 4096)?;
        let large_id = "x".repeat(64 * 1024);
        let mut client = ask_over(
            (client, server),
            large_id.clone(),
            &service,
            &connections,
            whoami(),
            200,
        )
        .await?;
        crate::service::tests::with_frozen_time(async {
            client.stream.readable().await?;
            tokio::time::advance(Duration::from_millis(600)).await;
            Ok::<_, io::Error>(())
        })
        .await??;
        assert!(!client.served.is_finished());
        let Message::Reply { envelope, id, .. } = wire::receive(&mut client.stream).await? else {
            return Err("reply missing".into());
        };
        assert_eq!(id, large_id);
        assert!(envelope.ok);
        client.served.await??;
        assert_eq!(client.stream.read(&mut [0; 1]).await?, 0);
        assert_eq!(check(&service).level, Level::Pass);
        Ok(())
    })
}

#[test]
fn a_started_write_outlives_its_client_without_holding_a_connection() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = Arc::new(service(&fixture.0).await?);
        let connections = Arc::new(Semaphore::new(1));
        let gate = service
            .units
            .as_ref()
            .ok_or("units missing")?
            .gate
            .lock()
            .await;
        let Client { stream, served } =
            ask(&service, &connections, invocation(&fixture.0), 30000).await?;
        admitted(&service, 1).await?;
        assert_eq!(connections.available_permits(), 0);
        drop(stream);
        free(&connections, 1).await?;
        assert!(!served.is_finished());
        assert_eq!(
            service.connections.departed.available_permits(),
            DEPARTED - 1
        );
        drop(gate);
        let _ = served.await?;
        assert_eq!(service.connections.departed.available_permits(), DEPARTED);
        assert!(
            units::snapshot(&service)
                .await
                .map_err(failure)?
                .units
                .iter()
                .any(|unit| !unit.id.is_empty())
        );
        Ok(())
    })
}

#[tokio::test(start_paused = true)]
async fn a_full_service_names_the_requests_open_longest() -> TestResult {
    let connections = Connections::default();
    let _old = connections.enter("send", SLOW);
    tokio::time::advance(Duration::from_secs(61)).await;
    let _new = connections.enter("status", SLOW);
    let _deploy = connections.enter("host deploy", Duration::from_secs(960));
    let slow = connections.slow();
    assert_eq!(slow, [json!({"command":"send","seconds":61})]);
    let Message::Reply { envelope, .. } = lifecycle::overloaded("fixture", &slow) else {
        return Err("reply missing".into());
    };
    let refused = envelope.error.ok_or("error missing")?;
    assert!(refused.message.contains("`send` for 61 s"));
    assert_eq!(refused.details["open_requests"][0]["command"], "send");
    Ok(())
}
