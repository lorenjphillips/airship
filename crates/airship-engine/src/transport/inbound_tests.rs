use super::*;
use crate::transport::{identity::roots, request_hash, server_name};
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
const SECOND: Duration = Duration::from_secs(1);

async fn write(wire: &mut Wire, message: ChannelMessage) -> TestResult {
    wire.write_all(&ipc::encode_authenticated(&ChannelRecord::new(message))?)
        .await?;
    wire.flush().await?;
    Ok(())
}

async fn read(wire: &mut Wire) -> TestResult<ChannelMessage> {
    let len = wire.read_u32().await? as usize;
    assert!(len <= ipc::MAX_FRAME_LEN);
    let mut payload = vec![0; len];
    wire.read_exact(&mut payload).await?;
    Ok(ipc::decode_authenticated_payload(&payload)?.message)
}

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

async fn incoming(f: &Fixture, legacy: bool) -> TestResult<(Channel, Wire)> {
    let (near, far) = duplex(65536);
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

async fn outgoing(
    f: &Fixture,
    close_after_hello: bool,
) -> TestResult<(Result<Channel>, Option<Wire>)> {
    let (near, far) = duplex(65536);
    let server = async {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots(&f.origin.certificate)?),
            provider.clone(),
        )
        .build()?;
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![f.peer.certificate.clone()], f.peer.key())?;
        config.alpn_protocols = vec![ipc::PROTOCOL.as_bytes().to_vec()];
        let mut wire = TlsStream::Server(TlsAcceptor::from(Arc::new(config)).accept(far).await?);
        write(
            &mut wire,
            ChannelMessage::ChannelHello {
                binding: ChannelBinding {
                    origin: f.origin.endpoint().clone(),
                    destination: f.peer.endpoint().clone(),
                    connection_id: crate::operations::random_hex(16)?,
                    minor: 0,
                },
                supported_minor: ipc::CHANNEL_MINORS.to_vec(),
                capabilities: ipc::CHANNEL_CAPABILITIES
                    .iter()
                    .map(|cap| (*cap).into())
                    .collect(),
            },
        )
        .await?;
        if close_after_hello {
            return TestResult::Ok(None);
        }
        assert!(matches!(
            previous(&mut wire).await?,
            ChannelMessage::ChannelHello { .. }
        ));
        Ok(Some(wire))
    };
    let (connected, peer) = both(
        Channel::connect(
            near,
            &f.origin,
            &f.trust,
            &f.peer.endpoint().identity,
            &f.pool,
        ),
        server,
    )
    .await;
    Ok((connected, peer?))
}

fn request(channel: &Channel, body: Option<String>) -> TestResult<ChannelMessage> {
    let binding = channel.binding().clone();
    let mut request = ipc::DelegatedRequest {
        scope: ipc::TargetScope {
            host: binding.destination.identity.host.clone(),
            unit: None,
        },
        caller: ipc::CallerBinding {
            principal: ipc::DelegatedPrincipal::External {
                origin_host: binding.origin.identity.host.clone(),
                boot_id: "fixture".into(),
                pid: 1,
                uid: 1,
                start: ipc::ProcessStart::Linux { ticks: 1 },
            },
            restrictions: Default::default(),
            evidence_digest: "b".repeat(64),
            policy_revision: 0,
        },
        binding,
        sequence: 1,
        remaining_ms: 300_000,
        hop_count: 1,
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
        request_hash: String::new(),
    };
    request.request_hash = request_hash(&request)?;
    Ok(ChannelMessage::DelegatedRequest {
        request: Box::new(request),
    })
}

fn reply(data: String) -> Message {
    Message::Reply {
        id: "c".repeat(32),
        exit: 0,
        envelope: Envelope::success(CommandId::RuntimesUpdate.wire(), "box-a", data.into()),
        operation_id: None,
    }
}

#[tokio::test(start_paused = true)]
async fn legacy_channels_survive_ten_idle_minutes_and_long_concurrent_work() -> TestResult {
    let f = Fixture::new()?;
    let (control, mut peer) = incoming(&f, true).await?;
    let first = request(&control, None)?;
    let (mut requests, responder) = control.requests()?;
    let serve = async {
        let work = requests.receive().await?;
        let (bulk, mut other) = incoming(&f, true).await?;
        write(&mut other, request(&bulk, None)?).await?;
        let (mut concurrent, answer) = bulk.requests()?;
        let transfer = concurrent.receive().await?;
        let waiting = timeout(80 * SECOND, requests.receive()).await;
        assert!(waiting.is_err());
        responder.respond(&work, reply("updated".into())).await?;
        answer.respond(&transfer, reply("sent".into())).await?;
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
        assert_eq!(*response, reply("updated".into()));
        TestResult::Ok(())
    };
    tokio::try_join!(serve, client)?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_slow_bulk_request_crosses_the_idle_minute_without_a_probe() -> TestResult {
    let f = Fixture::new()?;
    let (channel, mut peer) = incoming(&f, false).await?;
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
        write(
            &mut peer,
            ChannelMessage::Bulk {
                frame: bulk::Frame::End,
            },
        )
        .await?;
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
    let (channel, mut peer) = incoming(&f, false).await?;
    let frame = ipc::encode_authenticated(&ChannelRecord::new(request(&channel, None)?))?;
    let (mut requests, _responder) = channel.requests()?;
    let client = async {
        assert_eq!(read(&mut peer).await?, ChannelMessage::Ping);
        sleep(9 * SECOND).await;
        peer.write_all(&frame[..1]).await?;
        peer.flush().await?;
        sleep(6 * SECOND).await;
        peer.write_all(&frame[1..]).await?;
        peer.flush().await?;
        TestResult::Ok(())
    };
    let (received, sent) = timeout(80 * SECOND, both(requests.receive(), client)).await?;
    sent?;
    received?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_slow_reply_finishes_before_the_ping_and_its_ten_second_deadline() -> TestResult {
    let f = Fixture::new()?;
    let (channel, mut peer) = incoming(&f, false).await?;
    write(&mut peer, request(&channel, None)?).await?;
    let (mut requests, responder) = channel.requests()?;
    let work = requests.receive().await?;
    let message = reply("x".repeat(5 * bulk::CHUNK_LEN));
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
        assert_eq!(
            read(&mut peer).await?,
            ChannelMessage::Bulk {
                frame: bulk::Frame::End
            }
        );
        let (value, _) = assembly.finish()?;
        let ChannelMessage::DelegatedReply { response, .. } =
            ipc::decode_authenticated_value(value)?.message
        else {
            return Err("missing reply".into());
        };
        assert_eq!(*response, message);
        assert_eq!(read(&mut peer).await?, ChannelMessage::Ping);
        assert_eq!(start.elapsed().as_secs(), 74);
        TestResult::Ok(Instant::now())
    };
    let (closed, sent, ping) = timeout(85 * SECOND, async {
        tokio::join!(requests.receive(), send, client)
    })
    .await?;
    sent?;
    assert!(matches!(closed, Err(Error::Deadline)));
    assert_eq!(ping?.elapsed().as_secs(), 10);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn idle_multiplexed_peers_exchange_one_ping_and_pong_per_minute() -> TestResult {
    let f = Fixture::new()?;
    let (channel, mut client) = incoming(&f, false).await?;
    let (connected, server) = outgoing(&f, false).await?;
    let mut server = server.ok_or("missing server")?;
    let live = connected?.multiplex()?;
    let (mut requests, _responder) = channel.requests()?;
    let relay = async {
        for _ in 0..3 {
            let start = Instant::now();
            let ping = read(&mut client).await?;
            assert_eq!(ping, ChannelMessage::Ping);
            assert_eq!(start.elapsed().as_secs(), 60);
            write(&mut server, ping).await?;
            let pong = read(&mut server).await?;
            assert_eq!(pong, ChannelMessage::Pong);
            assert_eq!(start.elapsed().as_secs(), 60);
            write(&mut client, pong).await?;
            assert!(timeout(Duration::ZERO, read(&mut server)).await.is_err());
        }
        TestResult::Ok(())
    };
    let (waiting, exchanged) = both(
        timeout(185 * SECOND, requests.receive()),
        timeout(185 * SECOND, relay),
    )
    .await;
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
    closed(
        Channel::connect(
            near,
            &f.origin,
            &f.trust,
            &f.peer.endpoint().identity,
            &f.pool,
        )
        .await,
    )?;
    closed(outgoing(&f, true).await?.0)
}

#[tokio::test(start_paused = true)]
async fn six_silent_inbound_and_two_outbound_allow_reentry_after_the_probe() -> TestResult {
    let f = Fixture::new()?;
    let (first, _a) = outgoing(&f, false).await?;
    let (second, _b) = outgoing(&f, false).await?;
    let outbound = [first?, second?];
    let mut stale = Vec::new();
    for _ in 0..6 {
        let (inbound, peer) = incoming(&f, false).await?;
        let (requests, responder) = inbound.requests()?;
        stale.push((requests, responder, peer));
    }
    let trust = TrustStore::new(&f.peer);
    trust.enroll(Enrollment {
        endpoint: f.origin.endpoint().clone(),
        certificate: f.origin.certificate(),
    })?;
    let (near, far) = duplex(65536);
    let (accepted, connected) = both(
        Channel::accept_enrolled(far, &f.origin, &f.trust, &f.pool),
        Channel::connect(
            near,
            &f.peer,
            &trust,
            &f.origin.endpoint().identity,
            &ChannelPool::new(),
        ),
    )
    .await;
    assert!(matches!(accepted, Err(Error::Capacity)));
    closed(connected)?;
    let [a, b, c, d, e, g] = stale.as_mut_slice() else {
        return Err("expected six stale channels".into());
    };
    let start = Instant::now();
    timeout(71 * SECOND, async {
        tokio::try_join!(
            expire(a),
            expire(b),
            expire(c),
            expire(d),
            expire(e),
            expire(g)
        )
    })
    .await??;
    assert_eq!(start.elapsed().as_secs(), 70);
    let mut fresh = Vec::new();
    for _ in 0..6 {
        fresh.push(incoming(&f, false).await?);
    }
    for channel in outbound {
        channel.authority().revalidate()?;
    }
    Ok(())
}

async fn expire(
    (requests, _, peer): &mut (
        crate::transport::ChannelRequests<DuplexStream>,
        crate::transport::ChannelResponder,
        Wire,
    ),
) -> TestResult {
    let (closed, ping) = both(requests.receive(), async {
        assert_eq!(read(peer).await?, ChannelMessage::Ping);
        TestResult::Ok(Instant::now())
    })
    .await;
    assert!(matches!(closed, Err(Error::Deadline)));
    assert_eq!(ping?.elapsed().as_secs(), 10);
    Ok(())
}
