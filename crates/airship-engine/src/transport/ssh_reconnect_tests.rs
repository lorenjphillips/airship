use super::*;
use crate::{paths::Paths, transport::Enrollment};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    time::Instant,
};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Fixture {
    root: PathBuf,
    origin: ServiceIdentity,
    peer: ServiceIdentity,
    trust: TrustStore,
    pool: ChannelPool,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new() -> TestResult<Self> {
        let root =
            std::env::temp_dir().join(format!("airship-ssh-{}", crate::operations::random_hex(6)?));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let uid = fs::metadata(&root)?.uid();
        let origin = ServiceIdentity::generate(
            &Paths::resolve(&root.join("a"), uid)?,
            "box-a",
            "generation-a",
        )?;
        let peer = ServiceIdentity::generate(
            &Paths::resolve(&root.join("b"), uid)?,
            "box-b",
            "generation-b",
        )?;
        let trust = TrustStore::new(&origin);
        trust.enroll(Enrollment {
            endpoint: peer.endpoint().clone(),
            certificate: peer.certificate(),
        })?;
        Ok(Self {
            root,
            origin,
            peer,
            trust,
            pool: ChannelPool::new(),
        })
    }

    fn shim(&self, body: &str) -> TestResult<SshRoute> {
        let path = self.root.join("ssh");
        let staged = self.root.join("ssh.next");
        fs::write(
            &staged,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\n{body}\n",
                self.root.join("calls").display()
            ),
        )?;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o700))?;
        fs::rename(&staged, &path)?;
        Ok(SshRoute {
            executable: path,
            alias: "box-b".into(),
            options: Vec::new(),
            binary: "/fixture/bin/airship".into(),
        })
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }

    async fn connect(&self, route: &SshRoute) -> Result<MultiplexedChannel> {
        self.connect_within(route, Duration::from_secs(2)).await
    }

    async fn connect_within(
        &self,
        route: &SshRoute,
        handshake: Duration,
    ) -> Result<MultiplexedChannel> {
        Box::pin(route.connect_persistent_within(
            &self.origin,
            &self.trust,
            &self.peer.endpoint().identity,
            &self.pool,
            false,
            handshake,
        ))
        .await
    }
}

fn runtime() -> TestResult<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

async fn both<A, B>(
    left: impl std::future::Future<Output = A>,
    right: impl std::future::Future<Output = B>,
) -> (A, B) {
    let mut left = std::pin::pin!(left);
    let mut right = std::pin::pin!(right);
    let (mut first, mut second) = (None, None);
    std::future::poll_fn(|context| {
        if first.is_none()
            && let Poll::Ready(value) = left.as_mut().poll(context)
        {
            first = Some(value);
        }
        if second.is_none()
            && let Poll::Ready(value) = right.as_mut().poll(context)
        {
            second = Some(value);
        }
        match (first.take(), second.take()) {
            (Some(a), Some(b)) => Poll::Ready((a, b)),
            (a, b) => {
                first = a;
                second = b;
                Poll::Pending
            }
        }
    })
    .await
}

const REFUSED: &str = "echo 'ssh: connect to host box-b port 22: Connection refused' >&2\nexit 255";

#[test]
fn ssh_warning_preserves_handshake_closure() -> TestResult {
    let warning = "Warning: synthetic SSH notice";
    let diagnostics = Diagnostics::default();
    diagnostics.record(warning.as_bytes());
    let Error::Unreachable(detail) = unreachable(Error::HandshakeClosed, &diagnostics) else {
        return Err("unexpected error class".into());
    };
    assert!(detail.starts_with(&Error::HandshakeClosed.to_string()) && detail.ends_with(warning));
    Ok(())
}

#[test]
fn refused_host_fails_once_then_fails_fast_during_backoff() -> TestResult {
    let fixture = Fixture::new()?;
    let route = fixture.shim(REFUSED)?;
    runtime()?.block_on(async {
        let started = Instant::now();
        let Err(Error::Unreachable(first)) = fixture.connect(&route).await else {
            return Err("first attempt was not unreachable".into());
        };
        assert!(first.contains("Connection refused"), "{first}");
        assert!(started.elapsed() < Duration::from_secs(2));
        let started = Instant::now();
        for _ in 0..20 {
            let Err(Error::Unreachable(next)) = fixture.connect(&route).await else {
                return Err("backoff attempt was not unreachable".into());
            };
            assert!(next.contains("Connection refused") && next.contains("next attempt"));
        }
        assert!(started.elapsed() < Duration::from_millis(250));
        let calls = fixture.calls();
        assert_eq!(calls.len(), 1);
        for option in [
            "BatchMode=yes",
            "ServerAliveInterval=5",
            "ServerAliveCountMax=2",
            "ControlMaster=no",
            "ControlPath=none",
        ] {
            assert!(calls[0].contains(option), "{option} missing: {}", calls[0]);
        }
        assert_eq!(Error::Unreachable(first).code(), "unreachable");
        Ok::<(), Box<dyn std::error::Error>>(())
    })
}

#[test]
fn identity_failures_are_not_retried_until_trust_or_an_operator_says_so() -> TestResult {
    let fixture = Fixture::new()?;
    let route = fixture.shim("echo 'Host key verification failed.' >&2\nexit 255")?;
    let peer = fixture.peer.endpoint().identity.clone();
    runtime()?.block_on(async {
        assert!(fixture.connect(&route).await.is_err());
        fixture.pool.reset_peers().await;
        let Err(Error::Unreachable(held)) = fixture.connect(&route).await else {
            return Err("refused identity was retried".into());
        };
        assert!(held.contains("Host key") && held.contains("host check box-b"));
        assert_eq!(fixture.calls().len(), 1);
        fixture.pool.retry_peer(&peer).await;
        assert!(fixture.connect(&route).await.is_err());
        assert!(fixture.connect(&route).await.is_err());
        assert_eq!(fixture.calls().len(), 2);
        fixture.trust.enroll(Enrollment {
            endpoint: fixture.peer.endpoint().clone(),
            certificate: fixture.peer.certificate(),
        })?;
        assert!(fixture.connect(&route).await.is_err());
        assert_eq!(fixture.calls().len(), 3);
        Ok::<(), Box<dyn std::error::Error>>(())
    })
}

#[test]
fn a_certificate_refused_by_either_side_is_reported_as_one() -> TestResult {
    let fixture = Fixture::new()?;
    let uid = fs::metadata(&fixture.root)?.uid();
    let renewed = |name: &str, home: &str, generation: &str| -> TestResult<ServiceIdentity> {
        let trash = fixture.root.join("old").join(name);
        fs::create_dir_all(&trash)?;
        fs::rename(fixture.root.join(home), trash.join(home))?;
        let paths = Paths::resolve(&fixture.root.join(home), uid)?;
        Ok(ServiceIdentity::generate(&paths, name, generation)?)
    };
    let impostor = renewed("box-b", "b", "generation-b")?;
    let stranger = renewed("box-a", "a", "generation-a")?;
    runtime()?.block_on(async {
        for (server, enrolled, local) in [
            (&impostor, &fixture.origin, true),
            (&fixture.peer, &stranger, false),
        ] {
            let trust = TrustStore::new(server);
            trust.enroll(Enrollment {
                endpoint: enrolled.endpoint().clone(),
                certificate: enrolled.certificate(),
            })?;
            let pool = ChannelPool::new();
            let (near, far) = tokio::io::duplex(65536);
            let (_, connected) = both(
                AuthenticatedChannel::accept_enrolled(far, server, &trust, &pool),
                AuthenticatedChannel::connect(
                    near,
                    &fixture.origin,
                    &fixture.trust,
                    &fixture.peer.endpoint().identity,
                    &fixture.pool,
                ),
            )
            .await;
            assert!(
                match connected {
                    Err(Error::Certificate) => local,
                    Err(Error::Refused) => !local,
                    _ => false,
                },
                "{:?}",
                connected.err()
            );
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    })
}

#[test]
fn hung_host_never_serialises_waiters_behind_backoff() -> TestResult {
    let fixture = Fixture::new()?;
    let route = fixture.shim("exec sleep 30")?;
    runtime()?.block_on(async {
        let started = Instant::now();
        let pair = || Box::pin(both(fixture.connect(&route), fixture.connect(&route)));
        let ((a, b), ((c, d), (e, f))) = both(pair(), both(pair(), pair())).await;
        assert!(started.elapsed() < Duration::from_secs(3));
        for result in [a, b, c, d, e, f] {
            assert!(matches!(result, Err(Error::Unreachable(_))));
        }
        assert_eq!(fixture.calls().len(), 1);
        Ok::<(), Box<dyn std::error::Error>>(())
    })
}

#[test]
fn reset_clears_backoff_and_reconnects_after_the_peer_returns() -> TestResult {
    if !Path::new("/usr/bin/nc").is_file() {
        return Ok(());
    }
    let fixture = Fixture::new()?;
    let down = fixture.shim(REFUSED)?;
    let socket = fixture.root.join("peer.sock");
    runtime()?.block_on(async {
        assert!(fixture.connect_within(&down, HANDSHAKE).await.is_err());
        assert_eq!(fixture.calls().len(), 1);
        let listener = tokio::net::UnixListener::bind(&socket)?;
        let peer_trust = TrustStore::new(&fixture.peer);
        peer_trust.enroll(Enrollment {
            endpoint: fixture.origin.endpoint().clone(),
            certificate: fixture.origin.certificate(),
        })?;
        let peer_pool = ChannelPool::new();
        let up = fixture.shim(&format!("exec /usr/bin/nc -U '{}'", socket.display()))?;
        fixture.pool.reset_peers().await;
        let accept = async {
            let (stream, _) = listener.accept().await?;
            AuthenticatedChannel::accept_enrolled(stream, &fixture.peer, &peer_trust, &peer_pool)
                .await
                .map_err(Box::<dyn std::error::Error>::from)
        };
        let connect = fixture.connect_within(&up, HANDSHAKE);
        let (accepted, connected) =
            tokio::time::timeout(HANDSHAKE * 2, both(accept, connect)).await?;
        let first = accepted?;
        let channel = connected?;
        assert!(channel.revalidate().is_ok());
        assert!(fixture.connect_within(&up, HANDSHAKE).await.is_ok());
        assert_eq!(fixture.calls().len(), 2);
        drop(first);
        let deadline = Instant::now() + Duration::from_secs(5);
        while channel.revalidate().is_ok() {
            assert!(Instant::now() < deadline, "dropped peer was not noticed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let accept = async {
            let (stream, _) = listener.accept().await?;
            AuthenticatedChannel::accept_enrolled(stream, &fixture.peer, &peer_trust, &peer_pool)
                .await
                .map_err(Box::<dyn std::error::Error>::from)
        };
        let connect = fixture.connect_within(&up, HANDSHAKE);
        let (accepted, connected) =
            tokio::time::timeout(HANDSHAKE * 2, both(accept, connect)).await?;
        let _second = accepted?;
        assert!(connected?.revalidate().is_ok());
        assert_eq!(fixture.calls().len(), 3);
        Ok::<(), Box<dyn std::error::Error>>(())
    })
}

#[test]
fn wall_clock_jump_beyond_awake_time_counts_as_sleep() {
    let start = (tokio::time::Instant::now(), SystemTime::now());
    let awake = (
        start.0 + Duration::from_secs(600),
        start.1 + Duration::from_secs(605),
    );
    let woke = (
        start.0 + Duration::from_secs(5),
        start.1 + Duration::from_secs(3600),
    );
    let rewound = (
        start.0 + Duration::from_secs(5),
        start.1 - Duration::from_secs(3600),
    );
    assert!(!slept(start, awake));
    assert!(slept(start, woke));
    assert!(!slept(start, rewound));
}

#[path = "inbound_tests.rs"]
mod inbound_tests;
