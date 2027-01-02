use super::*;
use tokio::{
    io::{AsyncReadExt, DuplexStream, duplex},
    time::{Instant, advance, timeout},
};

type Channel = AuthenticatedChannel<DuplexStream>;

struct Server {
    fixture: Fixture,
    clients: Vec<ServiceIdentity>,
}

impl Server {
    fn new(count: usize) -> TestResult<Self> {
        let fixture = Fixture::new()?;
        let uid = fs::metadata(&fixture.root)?.uid();
        let mut clients = Vec::new();
        for index in 0..count {
            let host = format!("client-{index}");
            let client = ServiceIdentity::generate(
                &Paths::resolve(&fixture.root.join(&host), uid)?,
                &host,
                "generation",
            )?;
            fixture.trust.enroll(Enrollment {
                endpoint: client.endpoint().clone(),
                certificate: client.certificate(),
            })?;
            clients.push(client);
        }
        Ok(Self { fixture, clients })
    }

    async fn open<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        index: usize,
        near: S,
        far: DuplexStream,
        pool: &ChannelPool,
        purpose: ChannelPurpose,
    ) -> TestResult<(Result<Channel>, Result<AuthenticatedChannel<S>>)> {
        let client = &self.clients[index];
        let server = &self.fixture.origin;
        let trust = TrustStore::new(client);
        trust.enroll(Enrollment {
            endpoint: server.endpoint().clone(),
            certificate: server.certificate(),
        })?;
        Ok(both(
            Channel::accept_enrolled(far, server, &self.fixture.trust, &self.fixture.pool),
            AuthenticatedChannel::connect_for(
                near,
                client,
                &trust,
                &server.endpoint().identity,
                pool,
                HANDSHAKE,
                purpose,
            ),
        )
        .await)
    }

    async fn pair(&self, index: usize) -> TestResult<(Channel, Channel)> {
        let (near, far) = duplex(65536);
        let (accepted, connected) = self
            .open(
                index,
                near,
                far,
                &ChannelPool::new(),
                ChannelPurpose::Control,
            )
            .await?;
        Ok((accepted?, connected?))
    }

    async fn half_open(&self, index: usize) -> TestResult<(Channel, DuplexStream)> {
        let (mut near, far) = duplex(65536);
        let (accepted, connected) = self
            .open(
                index,
                &mut near,
                far,
                &ChannelPool::new(),
                ChannelPurpose::Control,
            )
            .await?;
        drop(connected?);
        Ok((accepted?, near))
    }

    async fn fill(&self, first: usize) -> TestResult<Vec<(Channel, DuplexStream)>> {
        let mut channels = Vec::new();
        for index in first..first + 8 {
            channels.push(self.half_open(index).await?);
        }
        Ok(channels)
    }

    async fn refused(&self) -> TestResult {
        let (near, far) = duplex(65536);
        let (accepted, connected) = self
            .open(8, near, far, &ChannelPool::new(), ChannelPurpose::Control)
            .await?;
        assert!(matches!(accepted, Err(Error::Capacity)));
        assert!(matches!(connected, Err(Error::Capacity)));
        Ok(())
    }
}

#[test]
fn a_full_pool_replaces_a_restarted_peer_before_the_first_probe() -> TestResult {
    let server = Server::new(17)?;
    runtime()?.block_on(async {
        tokio::time::pause();
        let mut channels = server.fill(0).await?;
        let (mut old, mut socket) = channels.remove(0);
        let start = Instant::now();
        let (mut replacement, client) = server.pair(0).await?;
        assert!(matches!(old.receive_request().await, Err(Error::Revoked)));
        assert_eq!(socket.read(&mut [0]).await?, 0);
        assert!(start.elapsed() < Duration::from_secs(1));
        client.authority().revalidate()?;
        server.refused().await?;
        replacement.close();
        let (mut active, remote) = server.pair(8).await?;
        drop(remote);
        assert!(matches!(active.receive_request().await, Err(Error::Io(_))));
        drop(channels);
        let _refilled = server.fill(9).await?;
        server.refused().await?;
        Ok(())
    })
}

#[test]
fn a_different_peer_gets_the_slot_after_an_unanswered_probe() -> TestResult {
    let server = Server::new(17)?;
    runtime()?.block_on(async {
        tokio::time::pause();
        let mut channels = server.fill(0).await?;
        server.refused().await?;
        let (dead, mut socket) = channels.remove(0);
        let (mut requests, responder) = dead.requests()?;
        let started = Instant::now();
        assert!(matches!(requests.receive().await, Err(Error::Deadline)));
        assert!((70_000..=70_002).contains(&started.elapsed().as_millis()));
        let (new, client) = server.pair(8).await?;
        drop((requests, responder));
        let mut bytes = Vec::new();
        assert!(socket.read_to_end(&mut bytes).await? > 0);
        drop((channels, new, client));
        let _refilled = server.fill(9).await?;
        server.refused().await?;
        Ok(())
    })
}

#[test]
fn a_clock_jump_starts_one_probe_with_a_fresh_deadline() -> TestResult {
    let server = Server::new(1)?;
    runtime()?.block_on(async {
        tokio::time::pause();
        let (mut dead, _socket) = server.half_open(0).await?;
        let start = Instant::now();
        let (result, ()) = both(dead.receive_request(), advance(Duration::from_secs(7200))).await;
        assert!(matches!(result, Err(Error::Deadline)));
        assert!((7_210_000..=7_210_002).contains(&start.elapsed().as_millis()));
        Ok(())
    })
}

#[test]
fn live_channels_answer_idle_probes_and_reject_excess_peers() -> TestResult {
    let server = Server::new(9)?;
    runtime()?.block_on(async {
        tokio::time::pause();
        let mut channels = Vec::new();
        for index in 0..8 {
            let (incoming, client) = server.pair(index).await?;
            channels.push((incoming, client.multiplex()?));
        }
        let (mut first, client) = channels.remove(0);
        let (second, _second_client) = channels.remove(0);
        let (mut others, _responder) = second.requests()?;
        let idle = Duration::from_secs(185);
        let (a, b) = both(
            timeout(idle, first.receive_request()),
            timeout(idle, others.receive()),
        )
        .await;
        assert!(a.is_err() && b.is_err());
        client.revalidate()?;
        server.refused().await?;
        Ok(())
    })
}

#[test]
fn restart_replaces_both_control_and_bulk_without_interrupting_sibling_channels() -> TestResult {
    let server = Server::new(1)?;
    runtime()?.block_on(async {
        tokio::time::pause();
        let pool = ChannelPool::new();
        let mut pairs = Vec::new();
        for purpose in [
            ChannelPurpose::Control,
            ChannelPurpose::Bulk,
            ChannelPurpose::Direct,
        ] {
            let (near, far) = duplex(65536);
            let (incoming, connected) = server.open(0, near, far, &pool, purpose).await?;
            pairs.push((incoming?, connected?));
        }
        for (channel, _) in &pairs {
            channel.authority().revalidate()?;
        }
        let _fresh = server.pair(0).await?;
        for (mut channel, _) in pairs {
            assert!(matches!(
                channel.receive_request().await,
                Err(Error::Revoked)
            ));
        }
        Ok(())
    })
}

#[test]
fn an_early_stream_close_is_reported_as_a_closed_handshake() -> TestResult {
    let fixture = Fixture::new()?;
    runtime()?.block_on(async {
        tokio::time::pause();
        let (near, far) = duplex(65536);
        drop(far);
        let result = Channel::connect(
            near,
            &fixture.origin,
            &fixture.trust,
            &fixture.peer.endpoint().identity,
            &fixture.pool,
        )
        .await;
        assert!(matches!(result, Err(Error::HandshakeClosed)));
        Ok(())
    })
}

#[test]
fn an_older_client_receives_no_unnegotiated_frames_before_idle_expiry() -> TestResult {
    use airship_protocol::ipc::{self, ChannelMessage};
    use tokio::io::AsyncWriteExt;

    let fixture = Fixture::new()?;
    let server = &fixture.origin;
    let client = &fixture.peer;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(server.certificate.clone())?;
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])?
    .with_root_certificates(roots)
    .with_client_auth_cert(vec![client.certificate.clone()], client.key())?;
    config.alpn_protocols = vec![ipc::PROTOCOL.as_bytes().to_vec()];
    runtime()?.block_on(async {
        tokio::time::pause();
        let (mut near, far) = duplex(65536);
        let legacy = async {
            let name = crate::transport::server_name(&server.endpoint().identity)?;
            let mut stream = tokio_rustls::TlsConnector::from(Arc::new(config))
                .connect(name, &mut near)
                .await?;
            let length = stream.read_u32().await? as usize;
            let mut bytes = vec![0; length];
            stream.read_exact(&mut bytes).await?;
            let mut record = ipc::decode_authenticated_payload(&bytes)?;
            let ChannelMessage::ChannelHello {
                capabilities,
                session: None,
                ..
            } = &mut record.message
            else {
                return Err("expected legacy hello".into());
            };
            capabilities.retain(|cap| cap != ipc::CHANNEL_LIVENESS);
            stream
                .write_all(&ipc::encode_authenticated(&record)?)
                .await?;
            stream.flush().await?;
            Ok::<_, Box<dyn std::error::Error>>(())
        };
        let (incoming, sent) = both(
            Channel::accept_enrolled(far, server, &fixture.trust, &fixture.pool),
            legacy,
        )
        .await;
        sent?;
        assert!(matches!(
            incoming?.receive_request().await,
            Err(Error::Deadline)
        ));
        assert_eq!(near.read(&mut [0]).await?, 0);
        Ok(())
    })
}
