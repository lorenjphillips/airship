use super::{
    AuthenticatedChannel, ChannelPool, Error, MultiplexedChannel, Result, ServiceIdentity,
    TrustStore,
};
use airship_protocol::ipc::HostHome;
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::{Arc, Mutex as StdMutex},
    task::{Context, Poll},
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
    sync::Mutex,
};

type PeerKey = (HostHome, bool);

#[derive(Default)]
pub(crate) struct PeerBridges {
    peers: Mutex<BTreeMap<PeerKey, Arc<Mutex<PeerBridge>>>>,
    clock: StdMutex<Option<(tokio::time::Instant, SystemTime)>>,
}

struct PeerBridge {
    channel: Option<MultiplexedChannel>,
    backoff: ReconnectBackoff,
    connected: tokio::time::Instant,
    failure: Option<String>,
}

struct ReconnectBackoff {
    failures: u32,
    next: tokio::time::Instant,
}
impl Default for ReconnectBackoff {
    fn default() -> Self {
        Self {
            failures: 0,
            next: tokio::time::Instant::now(),
        }
    }
}
impl ReconnectBackoff {
    fn failed(&mut self) {
        let mut random = [0; 8];
        let _ = getrandom::fill(&mut random);
        let jitter = Duration::from_millis(u64::from_le_bytes(random) % 251);
        let delay = (Duration::from_secs(2u64.pow(self.failures.min(4))) + jitter)
            .min(Duration::from_secs(15));
        self.failures = self.failures.saturating_add(1);
        self.next = tokio::time::Instant::now() + delay;
    }

    fn remaining(&self) -> Option<Duration> {
        let remaining = self
            .next
            .saturating_duration_since(tokio::time::Instant::now());
        (!remaining.is_zero()).then_some(remaining)
    }
}

fn slept(
    previous: (tokio::time::Instant, SystemTime),
    current: (tokio::time::Instant, SystemTime),
) -> bool {
    let awake = current.0.saturating_duration_since(previous.0);
    current
        .1
        .duration_since(previous.1)
        .is_ok_and(|wall| wall.saturating_sub(awake) >= Duration::from_secs(20))
}

fn unreachable(failure: Error, diagnostics: &Diagnostics) -> Error {
    match failure {
        Error::Authentication | Error::Deadline | Error::Io(_) | Error::Codec => {
            let cause = failure.to_string();
            let detail = diagnostics.last_line().unwrap_or(cause);
            Error::Unreachable(detail)
        }
        other => other,
    }
}

impl ChannelPool {
    pub async fn reset_peers(&self) {
        let peers: Vec<_> = self.peers.peers.lock().await.values().cloned().collect();
        for peer in peers {
            if let Ok(mut bridge) = peer.try_lock() {
                if let Some(channel) = bridge.channel.take() {
                    channel.close();
                }
                bridge.backoff = ReconnectBackoff::default();
            }
        }
    }

    async fn reset_after_sleep(&self) {
        let current = (tokio::time::Instant::now(), SystemTime::now());
        let woke = match self.peers.clock.lock() {
            Ok(mut clock) => clock
                .replace(current)
                .is_some_and(|previous| slept(previous, current)),
            Err(_) => false,
        };
        if woke {
            self.reset_peers().await;
        }
    }
}

pub const HANDSHAKE: Duration = Duration::from_secs(8);

impl<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin> AuthenticatedChannel<S> {
    pub async fn connect(
        stream: S,
        identity: &ServiceIdentity,
        trust: &TrustStore,
        peer: &HostHome,
        pool: &ChannelPool,
    ) -> Result<Self> {
        Self::connect_within(stream, identity, trust, peer, pool, Duration::from_secs(2)).await
    }
}

pub struct SshRoute {
    pub executable: PathBuf,
    pub alias: String,
    pub options: Vec<String>,
    pub binary: String,
}

pub struct SshStream {
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
    errors: ChildStderr,
    diagnostics: Diagnostics,
}

#[derive(Clone, Default)]
struct Diagnostics(Arc<StdMutex<Vec<u8>>>);

impl Diagnostics {
    fn record(&self, bytes: &[u8]) {
        if let Ok(mut tail) = self.0.lock() {
            tail.extend_from_slice(bytes);
            let excess = tail.len().saturating_sub(1024);
            tail.drain(..excess);
        }
    }

    fn last_line(&self) -> Option<String> {
        let tail = self.0.lock().ok()?;
        String::from_utf8_lossy(&tail)
            .lines()
            .rev()
            .map(|line| {
                line.chars()
                    .filter(|character| !character.is_control())
                    .take(200)
                    .collect::<String>()
            })
            .find(|line| !line.trim().is_empty())
            .map(|line| line.trim().to_owned())
    }
}

impl SshRoute {
    pub async fn connect_persistent(
        &self,
        identity: &ServiceIdentity,
        trust: &TrustStore,
        peer: &HostHome,
        pool: &ChannelPool,
        bulk: bool,
    ) -> Result<MultiplexedChannel> {
        self.connect_persistent_within(identity, trust, peer, pool, bulk, HANDSHAKE)
            .await
    }

    pub async fn connect_persistent_within(
        &self,
        identity: &ServiceIdentity,
        trust: &TrustStore,
        peer: &HostHome,
        pool: &ChannelPool,
        bulk: bool,
        handshake: Duration,
    ) -> Result<MultiplexedChannel> {
        pool.reset_after_sleep().await;
        let entry = {
            let mut peers = pool.peers.peers.lock().await;
            if peers.len() >= 128 && !peers.contains_key(&(peer.clone(), bulk)) {
                return Err(Error::Capacity);
            }
            peers
                .entry((peer.clone(), bulk))
                .or_insert_with(|| {
                    Arc::new(Mutex::new(PeerBridge {
                        channel: None,
                        backoff: ReconnectBackoff::default(),
                        connected: tokio::time::Instant::now(),
                        failure: None,
                    }))
                })
                .clone()
        };
        let Ok(mut bridge) = tokio::time::timeout(Duration::from_millis(250), entry.lock()).await
        else {
            return Err(Error::Unreachable("connection attempt in progress".into()));
        };
        if let Some(channel) = bridge.channel.take() {
            if channel.revalidate().is_ok() {
                bridge.channel = Some(channel.clone());
                return Ok(channel);
            }
            channel.close();
            if bridge.connected.elapsed() >= Duration::from_secs(30) {
                bridge.backoff = ReconnectBackoff::default();
            } else if bridge.backoff.failures == 0 {
                bridge.backoff.failures = 1;
            } else {
                bridge.failure = Some("connection dropped repeatedly".into());
                bridge.backoff.failed();
            }
        }
        if let Some(remaining) = bridge.backoff.remaining() {
            return Err(Error::Unreachable(format!(
                "{}; next attempt in {} s",
                bridge.failure.as_deref().unwrap_or("connection failed"),
                remaining.as_secs().max(1)
            )));
        }
        let failures = bridge.backoff.failures;
        bridge.backoff.failed();
        let diagnostics = Diagnostics::default();
        let result = async {
            let mut stream = self.spawn_in_home(Path::new(&peer.home))?;
            stream.diagnostics = diagnostics.clone();
            let channel = AuthenticatedChannel::connect_within(
                stream, identity, trust, peer, pool, handshake,
            )
            .await?;
            if bulk {
                channel.multiplex_bulk(pool)
            } else {
                channel.multiplex()
            }
        }
        .await;
        match result {
            Ok(channel) => {
                bridge.connected = tokio::time::Instant::now();
                bridge.backoff = ReconnectBackoff {
                    failures,
                    next: bridge.connected,
                };
                bridge.failure = None;
                bridge.channel = Some(channel.clone());
                Ok(channel)
            }
            Err(failure) => {
                bridge.backoff.failures = failures;
                bridge.backoff.failed();
                let failure = unreachable(failure, &diagnostics);
                bridge.failure = Some(match &failure {
                    Error::Unreachable(detail) => detail.clone(),
                    other => other.to_string(),
                });
                Err(failure)
            }
        }
    }

    pub fn spawn(&self) -> Result<SshStream> {
        self.spawn_with_home(None)
    }
    pub fn spawn_in_home(&self, home: &Path) -> Result<SshStream> {
        if !home.is_absolute() {
            return Err(Error::Delegation);
        }
        self.spawn_with_home(Some(home.to_str().ok_or(Error::Delegation)?))
    }
    fn remote_command(&self, home: Option<&str>) -> Result<String> {
        if home.is_some_and(|home| home.contains(['\n', '\r', '\0'])) {
            return Err(Error::Delegation);
        }
        let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
        let prefix = home
            .map(|home| format!("AIRSHIP_HOME={} ", quote(home)))
            .unwrap_or_default();
        Ok(format!("{prefix}{} _service-bridge", quote(&self.binary)))
    }
    fn spawn_with_home(&self, home: Option<&str>) -> Result<SshStream> {
        if !self.executable.is_absolute()
            || self.alias.is_empty()
            || self.alias.starts_with('-')
            || self
                .alias
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b == 0)
            || self.binary.is_empty()
            || self.binary.starts_with('~')
            || self.binary.contains(['\n', '\r', '\0'])
        {
            return Err(Error::Delegation);
        }
        if self
            .options
            .iter()
            .any(|option| option.contains(['\n', '\r', '\0']))
        {
            return Err(Error::Delegation);
        }
        let remote = self.remote_command(home)?;
        let mut child = Command::new(&self.executable)
            .args(&self.options)
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=5",
                "-o",
                "ServerAliveInterval=5",
                "-o",
                "ServerAliveCountMax=2",
                "-o",
                "TCPKeepAlive=yes",
                "-o",
                "ControlMaster=no",
                "-o",
                "ControlPath=none",
                "-T",
                "--",
                &self.alias,
                &remote,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let input = child.stdin.take().ok_or(Error::Identity)?;
        let output = child.stdout.take().ok_or(Error::Identity)?;
        let errors = child.stderr.take().ok_or(Error::Identity)?;
        Ok(SshStream {
            child,
            input,
            output,
            errors,
            diagnostics: Diagnostics::default(),
        })
    }
}

impl SshStream {
    fn drain_errors(&mut self, cx: &mut Context<'_>) {
        let mut bytes = [0; 4096];
        for _ in 0..16 {
            let mut buffer = ReadBuf::new(&mut bytes);
            match Pin::new(&mut self.errors).poll_read(cx, &mut buffer) {
                Poll::Ready(Ok(())) if !buffer.filled().is_empty() => {
                    self.diagnostics.record(buffer.filled());
                }
                _ => return,
            }
        }
        cx.waker().wake_by_ref();
    }

    pub fn process_id(&self) -> Option<u32> {
        self.child.id()
    }
}
impl AsyncRead for SshStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.drain_errors(cx);
        Pin::new(&mut self.output).poll_read(cx, buffer)
    }
}
impl AsyncWrite for SshStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.drain_errors(cx);
        Pin::new(&mut self.input).poll_write(cx, buffer)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.input).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.input).poll_shutdown(cx)
    }
}

#[cfg(test)]
#[path = "ssh_reconnect_tests.rs"]
mod reconnect_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reconnect_backoff_grows_and_is_bounded() {
        let mut backoff = ReconnectBackoff::default();
        for expected in [1000, 2000, 4000, 8000, 15000, 15000] {
            let before = tokio::time::Instant::now();
            backoff.failed();
            let delay = backoff.next.saturating_duration_since(before);
            assert!(delay >= Duration::from_millis(expected.min(14900)));
            assert!(delay < Duration::from_millis(expected + 251));
        }
    }

    #[test]
    fn explicit_home_and_binary_are_independently_shell_quoted() -> Result<()> {
        let route = SshRoute {
            executable: "/fixture/ssh".into(),
            alias: "box-b".into(),
            options: Vec::new(),
            binary: "/fixture/it's home/bin/airship".into(),
        };
        assert_eq!(
            route.remote_command(Some("/fixture/it's home"))?,
            "AIRSHIP_HOME='/fixture/it'\\''s home' '/fixture/it'\\''s home/bin/airship' _service-bridge"
        );
        assert!(
            route
                .remote_command(Some("/fixture/invalid\nnext"))
                .is_err()
        );
        Ok(())
    }
}
