use super::*;
use crate::transport::{
    ForwardRequest, bulk_slot,
    channel::{prepare_request, receive_frame as read, send_frame as write},
    identity::roots,
    server_name,
};
use airship_protocol::ipc::ChannelMessage::{Ping, Pong};
use airship_protocol::{
    CommandId,
    ipc::{self, ChannelBinding, ChannelMessage, ChannelRecord, Message, bulk},
    public::Envelope,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
    time::{Instant, sleep, timeout},
};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};

type Channel = AuthenticatedChannel<DuplexStream>;
type Wire = TlsStream<DuplexStream>;
static TRANSFERS: Mutex<()> = Mutex::const_new(());
const SECOND: Duration = Duration::from_secs(1);
const BULK_END: ChannelMessage = ChannelMessage::Bulk {
    frame: bulk::Frame::End,
};

async fn previous(wire: &mut Wire) -> TestResult<ChannelMessage> {
    match read(wire).await? {
        frame @ (ChannelMessage::ChannelHello { .. }
        | ChannelMessage::DelegatedRequest { .. }
        | ChannelMessage::DelegatedReply { .. }
        | ChannelMessage::UploadRequest { .. }
        | ChannelMessage::UploadReady { .. }
        | ChannelMessage::Bulk { .. }) => Ok(frame),
        _ => Err("unsupported frame for previous peer".into()),
    }
}

async fn incoming(f: &Fixture, legacy: bool, capacity: usize) -> TestResult<(Channel, Wire)> {
    let (near, far) = duplex(capacity);
    let client = async {
        let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots(&f.origin.certificate)?)
        .with_client_auth_cert(vec![f.peer.certificate.clone()], f.peer.key())?;
        config.alpn_protocols = vec![ipc::PROTOCOL.as_bytes().to_vec()];
        let tls = TlsConnector::from(Arc::new(config))
            .connect(server_name(&f.origin.endpoint().identity)?, near)
            .await?;
        let mut wire = TlsStream::Client(tls);
        let mut hello = previous(&mut wire).await?;
        let ChannelMessage::ChannelHello { capabilities, .. } = &mut hello else {
            return Err("missing server hello".into());
        };
        if legacy {
            capabilities.retain(|cap| cap != ipc::CHANNEL_LIVENESS);
        }
        write(&mut wire, hello).await?;
        TestResult::Ok(wire)
    };
    let (accepted, peer) = both(
        Channel::accept_enrolled(far, &f.origin, &f.trust, &f.pool),
        client,
    )
    .await;
    Ok((accepted?, peer?))
}

enum Server<'a> {
    Relay(&'a ChannelBinding),
    Current,
    Blocked,
    Previous,
    Close,
}

async fn outgoing(f: &Fixture, version: Server<'_>) -> TestResult<(Result<Channel>, Option<Wire>)> {
    let (origin, peer, capacity) = match version {
        Server::Relay(_) => (&f.peer, &f.origin, 65536),
        Server::Blocked => (&f.origin, &f.peer, 32),
        _ => (&f.origin, &f.peer, 65536),
    };
    let (near, far) = duplex(capacity);
    let server = async {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots(&origin.certificate)?),
            provider.clone(),
        )
        .build()?;
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![peer.certificate.clone()], peer.key())?;
        config.alpn_protocols = vec![ipc::PROTOCOL.as_bytes().to_vec()];
        config.send_tls13_tickets = 0;
        let mut wire = TlsStream::Server(TlsAcceptor::from(Arc::new(config)).accept(far).await?);
        let current = !matches!(version, Server::Previous);
        let hello = ChannelMessage::ChannelHello {
            binding: match version {
                Server::Relay(binding) => binding.clone(),
                _ => ChannelBinding {
                    origin: origin.endpoint().clone(),
                    destination: peer.endpoint().clone(),
                    connection_id: crate::operations::random_hex(16)?,
                    minor: 0,
                },
            },
            supported_minor: ipc::CHANNEL_MINORS.to_vec(),
            capabilities: ipc::CHANNEL_CAPABILITIES
                .iter()
                .copied()
                .filter(|cap| current || *cap != ipc::CHANNEL_LIVENESS)
                .map(String::from)
                .collect(),
        };
        write(&mut wire, hello).await?;
        if matches!(version, Server::Close) {
            return TestResult::Ok(None);
        }
        assert!(matches!(
            previous(&mut wire).await?,
            ChannelMessage::ChannelHello { capabilities, .. } if capabilities.iter().any(|c| c == ipc::CHANNEL_LIVENESS) == current
        ));
        Ok(Some(wire))
    };
    let (connected, peer) = both(connect(near, origin, peer, &f.pool), server).await;
    Ok((connected, peer?))
}

async fn connect(
    near: DuplexStream,
    origin: &ServiceIdentity,
    peer: &ServiceIdentity,
    pool: &ChannelPool,
) -> Result<Channel> {
    let trust = TrustStore::new(origin);
    trust.enroll(Enrollment {
        endpoint: peer.endpoint().clone(),
        certificate: peer.certificate(),
    })?;
    Channel::connect(near, origin, &trust, &peer.endpoint().identity, pool).await
}

fn forward(body: Option<String>) -> ForwardRequest {
    ForwardRequest {
        request_key: ipc::RequestKey {
            random: "c".repeat(32),
            issued_at: 1,
        },
        invocation: ipc::Invocation {
            command: CommandId::RuntimesUpdate,
            arguments: Default::default(),
            options: Default::default(),
        },
        body,
        remaining: 30 * SECOND,
        policy_revision: 0,
        scope: ipc::TargetScope {
            host: "box-a".into(),
            unit: None,
        },
    }
}

fn request(channel: &Channel, body: Option<String>) -> TestResult<ChannelMessage> {
    let binding = channel.binding();
    let caller = crate::identity::external_caller(&binding.origin.identity.host)?;
    let mut input = forward(body);
    input.scope.host = binding.destination.identity.host.clone();
    input.remaining = 300 * SECOND;
    let request = prepare_request(binding, 1, input, &caller)?;
    Ok(ChannelMessage::DelegatedRequest {
        request: Box::new(request),
    })
}

fn reply(host: &str, data: impl Into<serde_json::Value>) -> Message {
    Message::Reply {
        id: "c".repeat(32),
        exit: 0,
        envelope: Envelope::success(CommandId::RuntimesUpdate.wire(), host, data.into()),
        operation_id: None,
    }
}

#[tokio::test(start_paused = true)]
async fn legacy_channels_survive_ten_idle_minutes_and_long_concurrent_work() -> TestResult {
    let f = Fixture::new()?;
    let (control, mut peer) = incoming(&f, true, 65536).await?;
    let first = request(&control, None)?;
    let (mut requests, responder) = control.requests()?;
    let serve = async {
        let work = requests.receive().await?;
        let (bulk, mut other) = incoming(&f, true, 65536).await?;
        write(&mut other, request(&bulk, None)?).await?;
        let (mut concurrent, answer) = bulk.requests()?;
        let transfer = concurrent.receive().await?;
        assert!(timeout(80 * SECOND, requests.receive()).await.is_err());
        responder.respond(&work, reply("box-a", "updated")).await?;
        answer.respond(&transfer, reply("box-a", "sent")).await?;
        assert!(matches!(
            previous(&mut other).await?,
            ChannelMessage::DelegatedReply { .. }
        ));
        TestResult::Ok(())
    };
    let client = async {
        sleep(600 * SECOND).await;
        write(&mut peer, first).await?;
        let started = Instant::now();
        let ChannelMessage::DelegatedReply { response, .. } = previous(&mut peer).await? else {
            return Err("missing reply".into());
        };
        assert!(started.elapsed() > 70 * SECOND);
        assert_eq!(*response, reply("box-a", "updated"));
        TestResult::Ok(())
    };
    tokio::try_join!(serve, client)?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_slow_bulk_request_crosses_the_idle_minute_without_a_probe() -> TestResult {
    let _serial = TRANSFERS.lock().await;
    let f = Fixture::new()?;
    let (channel, mut peer) = incoming(&f, false, 65536).await?;
    let body = "x".repeat(5 * bulk::CHUNK_LEN);
    let record = ChannelRecord::new(request(&channel, Some(body.clone()))?);
    let plan = bulk::Plan::new(serde_json::to_value(record)?)?.ok_or("expected bulk")?;
    let (mut requests, _responder) = channel.requests()?;
    let client = async {
        sleep(59 * SECOND).await;
        let begin = ipc::encode_authenticated(&ChannelRecord::new(ChannelMessage::Bulk {
            frame: plan.begin,
        }))?;
        peer.write_all(&begin[..1]).await?;
        peer.flush().await?;
        sleep(3 * SECOND).await;
        peer.write_all(&begin[1..]).await?;
        let content = bulk::Content::of(body.as_bytes());
        for (index, bytes) in body.as_bytes().chunks(bulk::CHUNK_LEN).enumerate() {
            if index != 0 {
                sleep(3 * SECOND).await;
            }
            let frame = bulk::Frame::chunk(&content, (index * bulk::CHUNK_LEN) as u64, bytes);
            write(&mut peer, ChannelMessage::Bulk { frame }).await?;
        }
        write(&mut peer, BULK_END).await?;
        assert!(timeout(SECOND, read(&mut peer)).await.is_err());
        TestResult::Ok(())
    };
    let (received, sent) = both(requests.receive(), client).await;
    sent?;
    assert_eq!(received?.request().body.as_ref(), Some(&body));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_byte_after_the_ping_preserves_the_partial_request() -> TestResult {
    let f = Fixture::new()?;
    let (channel, mut peer) = incoming(&f, false, 65536).await?;
    let frame = ipc::encode_authenticated(&ChannelRecord::new(request(&channel, None)?))?;
    let (mut requests, _responder) = channel.requests()?;
    let client = async {
        assert_eq!(read(&mut peer).await?, Ping);
        sleep(44 * SECOND).await;
        peer.write_all(&frame[..1]).await?;
        peer.flush().await?;
        sleep(6 * SECOND).await;
        peer.write_all(&frame[1..]).await?;
        peer.flush().await?;
        TestResult::Ok(())
    };
    let (received, sent) = timeout(111 * SECOND, both(requests.receive(), client)).await?;
    sent?;
    received?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_slow_reply_delays_the_ping_without_shortening_the_answer_window() -> TestResult {
    let _serial = TRANSFERS.lock().await;
    let f = Fixture::new()?;
    let (channel, mut peer) = incoming(&f, false, 65536).await?;
    write(&mut peer, request(&channel, None)?).await?;
    let (mut requests, responder) = channel.requests()?;
    let work = requests.receive().await?;
    let message = reply("box-a", "x".repeat(5 * bulk::CHUNK_LEN));
    let start = Instant::now();
    let send = async {
        sleep(59 * SECOND).await;
        responder.respond(&work, message.clone()).await
    };
    let client = async {
        let ChannelMessage::Bulk { frame } = read(&mut peer).await? else {
            return Err("expected bulk reply".into());
        };
        let mut assembly = bulk::Assembly::new(frame)?;
        for _ in 0..5 {
            sleep(3 * SECOND).await;
            let ChannelMessage::Bulk { frame } = read(&mut peer).await? else {
                return Err("interleaved frame".into());
            };
            assembly.push(frame)?;
        }
        assert_eq!(read(&mut peer).await?, BULK_END);
        let (value, _) = assembly.finish()?;
        let ChannelMessage::DelegatedReply { response, .. } =
            ipc::decode_authenticated_value(value)?.message
        else {
            return Err("missing reply".into());
        };
        assert_eq!(*response, message);
        assert_eq!(read(&mut peer).await?, Ping);
        assert_eq!(start.elapsed().as_secs(), 74);
        TestResult::Ok(Instant::now())
    };
    let receive = async {
        assert!(timeout(118 * SECOND, requests.receive()).await.is_err());
        requests.receive().await
    };
    let (closed, sent, ping) =
        timeout(120 * SECOND, async { tokio::join!(receive, send, client) }).await?;
    sent?;
    assert!(matches!(closed, Err(Error::Deadline)));
    assert_eq!(ping?.elapsed(), 45 * SECOND);
    assert!(timeout(Duration::ZERO, read(&mut peer)).await.is_err());
    Ok(())
}

async fn relay(from: &mut Wire, to: &mut Wire) -> Result<ChannelMessage> {
    let frame = read(from).await?;
    write(to, frame.clone()).await?;
    Ok(frame)
}

#[tokio::test(start_paused = true)]
async fn idle_multiplexed_peers_exchange_one_ping_and_pong_per_minute() -> TestResult {
    let f = Fixture::new()?;
    let (channel, mut client) = incoming(&f, false, 65536).await?;
    let (connected, server) = outgoing(&f, Server::Current).await?;
    let mut server = server.ok_or("missing server")?;
    let live = connected?.multiplex()?;
    let (mut requests, _responder) = channel.requests()?;
    let exchange_frames = async {
        for _ in 0..3 {
            let start = Instant::now();
            assert_eq!(relay(&mut client, &mut server).await?, Ping);
            assert_eq!(start.elapsed().as_secs(), 60);
            assert_eq!(relay(&mut server, &mut client).await?, Pong);
            assert_eq!(start.elapsed().as_secs(), 60);
            assert!(timeout(Duration::ZERO, read(&mut server)).await.is_err());
        }
        TestResult::Ok(())
    };
    let waiting = timeout(185 * SECOND, requests.receive());
    let (waiting, exchanged) = both(waiting, timeout(185 * SECOND, exchange_frames)).await;
    exchanged??;
    assert!(waiting.is_err());
    live.revalidate()?;
    Ok(())
}

fn closed(result: Result<Channel>) -> TestResult {
    let Err(error) = result else {
        return Err("unexpected connection".into());
    };
    assert!(matches!(error, Error::HandshakeClosed), "{error}");
    assert_eq!(error.code(), "unreachable");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn closes_before_tls_and_on_the_client_hello_write_are_unreachable() -> TestResult {
    let f = Fixture::new()?;
    let (near, far) = duplex(65536);
    drop(far);
    closed(connect(near, &f.origin, &f.peer, &f.pool).await)?;
    closed(outgoing(&f, Server::Close).await?.0)
}

#[tokio::test(start_paused = true)]
async fn six_silent_inbound_and_two_outbound_allow_reentry_after_the_probe() -> TestResult {
    let f = Fixture::new()?;
    let (first, _a) = outgoing(&f, Server::Current).await?;
    let (second, _b) = outgoing(&f, Server::Current).await?;
    let outbound = [first?, second?];
    let mut stale = Vec::new();
    for (inbound, mut peer) in fill(&f, 6).await? {
        let (mut requests, _responder) = inbound.requests()?;
        stale.push(Box::pin(async move {
            let ping = async {
                assert_eq!(read(&mut peer).await?, Ping);
                Result::Ok(Instant::now())
            };
            let (closed, ping) = both(requests.receive(), ping).await;
            assert_eq!(ping?.elapsed().as_secs(), 45);
            assert!(matches!(closed, Err(Error::Deadline)));
            Result::Ok(requests)
        }));
    }
    let [a, b, c, d, e, g] = stale.as_mut_slice() else {
        return Err("expected six stale channels".into());
    };
    let start = Instant::now();
    let mut waiting = std::pin::pin!(async { tokio::try_join!(a, b, c, d, e, g) });
    assert!(timeout(104 * SECOND, &mut waiting).await.is_err());
    let (near, far) = duplex(65536);
    let server = Channel::accept_enrolled(far, &f.origin, &f.trust, &f.pool);
    let pool = ChannelPool::new();
    let (accepted, connected) = both(server, connect(near, &f.peer, &f.origin, &pool)).await;
    assert!(matches!(accepted, Err(Error::Capacity)));
    closed(connected)?;
    let _expired = timeout(2 * SECOND, waiting).await??;
    assert_eq!(start.elapsed(), 105 * SECOND);
    let _fresh = fill(&f, 6).await?;
    for channel in outbound {
        channel.authority().revalidate()?;
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn blocked_ping_after_a_complete_reply_returns_the_slot() -> TestResult {
    blocked_ping(62).await?;
    blocked_ping(71).await
}

async fn blocked_ping(limit: u32) -> TestResult {
    let f = Fixture::new()?;
    let (channel, mut peer) = incoming(&f, false, 32).await?;
    let first = request(&channel, None)?;
    let (mut requests, responder) = channel.requests()?;
    let (work, ()) = tokio::try_join!(requests.receive(), write(&mut peer, first))?;
    let start = Instant::now();
    let accepted = Message::Accepted {
        id: "c".repeat(32),
        operation_id: format!("op-{}", "d".repeat(32)).try_into()?,
        cursor: ipc::Cursor {
            generation: "g".into(),
            seq: 1,
        },
    };
    let sent = responder.respond(&work, accepted);
    let ((), received) = tokio::try_join!(sent, read(&mut peer))?;
    assert!(matches!(received, ChannelMessage::DelegatedReply { .. }));
    let queued = async {
        sleep(61 * SECOND).await;
        responder.respond(&work, reply("box-a", "queued")).await
    };
    let receive = async { timeout(limit * SECOND, requests.receive()).await };
    let (closed, sent) = timeout(71 * SECOND, both(receive, queued)).await?;
    assert!(matches!(sent, Err(Error::Revoked)));
    if limit == 62 {
        assert!(closed.is_err());
        assert!(matches!(requests.receive().await, Err(Error::Revoked)));
    } else {
        assert!(matches!(closed?, Err(Error::Deadline)));
        assert_eq!(start.elapsed(), 70 * SECOND);
    }
    fill(&f, 8).await?;
    Ok(())
}

async fn fill(f: &Fixture, count: usize) -> TestResult<Vec<(Channel, Wire)>> {
    let mut channels = Vec::new();
    for _ in 0..count {
        channels.push(incoming(f, false, 65536).await?);
    }
    Ok(channels)
}

#[tokio::test(start_paused = true)]
async fn dropping_the_last_handle_during_a_blocked_pong_returns_the_slot() -> TestResult {
    let f = Fixture::new()?;
    let _others = fill(&f, 7).await?;
    let (client, server) = outgoing(&f, Server::Blocked).await?;
    let mut server = server.ok_or("missing server")?;
    let client = client?;
    let authority = client.authority().clone();
    let client = client.multiplex()?;
    write(&mut server, Ping).await?;
    let wire = server.get_mut().0;
    timeout(SECOND, wire.read_exact(&mut [0; 32])).await??;
    let start = Instant::now();
    drop(client);
    assert!(matches!(authority.revalidate(), Err(Error::Revoked)));
    incoming(&f, false, 65536).await?;
    assert_eq!(timeout(SECOND, wire.read(&mut [0])).await??, 0);
    assert_eq!(start.elapsed(), Duration::ZERO);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn current_client_exchanges_only_legacy_frames_with_previous_server() -> TestResult {
    let f = Fixture::new()?;
    let (client, server) = outgoing(&f, Server::Previous).await?;
    let mut server = server.ok_or("missing server")?;
    let client = client?.multiplex()?;
    let capabilities = client.capabilities();
    assert!(!capabilities.iter().any(|cap| cap == ipc::CHANNEL_LIVENESS));
    assert!(timeout(80 * SECOND, previous(&mut server)).await.is_err());
    exchange(&client, &mut server).await?;
    assert!(timeout(80 * SECOND, previous(&mut server)).await.is_err());
    client.revalidate()?;
    Ok(())
}

async fn exchange(client: &MultiplexedChannel, server: &mut Wire) -> TestResult {
    let caller = crate::identity::external_caller("box-a")?;
    let response = reply("box-b", "");
    let serve = async {
        let ChannelMessage::DelegatedRequest { request } = previous(server).await? else {
            return Err("missing request".into());
        };
        let frame = ChannelMessage::DelegatedReply {
            sequence: request.sequence.to_string(),
            response: Box::new(response.clone()),
        };
        write(server, frame).await?;
        TestResult::Ok(())
    };
    let mut input = forward(None);
    input.scope.host = "box-b".into();
    let (received, sent) = both(client.forward(input, &caller), serve).await;
    sent?;
    assert_eq!(received?, response);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn queued_transfer_answers_the_idle_probe() -> TestResult {
    let _serial = TRANSFERS.lock().await;
    let f = Fixture::new()?;
    let (server, mut to_server) = incoming(&f, false, 65536).await?;
    let (client, wire) = outgoing(&f, Server::Relay(server.binding())).await?;
    let mut to_client = wire.ok_or("missing client")?;
    let (mut requests, responder) = server.requests()?;
    let client = client?.multiplex()?;
    let caller = crate::identity::external_caller("box-b")?;
    let slots = [bulk_slot().await?, bulk_slot().await?];
    let start = Instant::now();
    let serve = async {
        let earlier = requests.receive().await?;
        let answer = async {
            sleep(61 * SECOND).await;
            responder.respond(&earlier, reply("box-a", "early")).await
        };
        let (work, ()) = tokio::try_join!(requests.receive(), answer)?;
        assert_eq!(start.elapsed(), 74 * SECOND);
        assert!(work.request().body.is_some());
        responder.respond(&work, reply("box-a", "sent")).await
    };
    let earlier = async {
        let mut input = forward(None);
        input.remaining = 90 * SECOND;
        let response = client.forward(input, &caller).await?;
        assert_eq!(response, reply("box-a", "early"));
        assert_eq!(start.elapsed(), 61 * SECOND);
        tokio::time::sleep_until(start + 74 * SECOND).await;
        drop(slots);
        Result::Ok(())
    };
    let transfer = async {
        sleep(59 * SECOND).await;
        let large = forward(Some("x".repeat(bulk::THRESHOLD + 1)));
        let response = client.forward(large, &caller).await?;
        assert_eq!(response, reply("box-a", "sent"));
        Result::Ok(())
    };
    let exchange_frames = async {
        relay(&mut to_client, &mut to_server).await?;
        assert_eq!(relay(&mut to_server, &mut to_client).await?, Ping);
        assert_eq!(start.elapsed(), 60 * SECOND);
        relay(&mut to_server, &mut to_client).await?;
        while relay(&mut to_client, &mut to_server).await? != BULK_END {}
        assert_eq!(relay(&mut to_client, &mut to_server).await?, Pong);
        assert_eq!(start.elapsed(), 74 * SECOND);
        write(&mut to_client, read(&mut to_server).await?).await
    };
    tokio::try_join!(serve, earlier, transfer, exchange_frames)?;
    client.revalidate()?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn pong_follows_a_full_transfer_admission_wait() -> TestResult {
    let _serial = TRANSFERS.lock().await;
    let f = Fixture::new()?;
    let (client, server) = outgoing(&f, Server::Current).await?;
    let mut server = server.ok_or("missing server")?;
    let client = client?;
    let large = request(&client, Some("x".repeat(bulk::THRESHOLD + 1)))?;
    let client = client.multiplex()?;
    let _slots = [bulk_slot().await?, bulk_slot().await?];
    let start = Instant::now();
    let wait = async {
        sleep(59 * SECOND).await;
        let sent = client.send_for_test(large).await;
        assert!(matches!(sent, Err(Error::Capacity)));
        assert_eq!(start.elapsed(), 89 * SECOND);
        TestResult::Ok(())
    };
    let probe = async {
        sleep(60 * SECOND).await;
        write(&mut server, Ping).await?;
        write(&mut server, Ping).await?;
        let next = ipc::encode_authenticated(&ChannelRecord::new(Ping))?;
        server.write_all(&next[..1]).await?;
        server.flush().await?;
        assert_eq!(timeout(45 * SECOND, read(&mut server)).await??, Pong);
        assert_eq!(start.elapsed(), 89 * SECOND);
        assert!(timeout(SECOND, read(&mut server)).await.is_err());
        server.write_all(&next[1..]).await?;
        server.flush().await?;
        assert_eq!(timeout(SECOND, read(&mut server)).await??, Pong);
        TestResult::Ok(())
    };
    tokio::try_join!(wait, probe)?;
    exchange(&client, &mut server).await
}
