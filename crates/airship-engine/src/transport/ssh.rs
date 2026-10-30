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
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
    sync::Mutex,
};

pub(crate) type PeerBridges = Mutex<BTreeMap<(HostHome, bool), Arc<Mutex<PeerBridge>>>>;

pub(crate) struct PeerBridge {
    channel: Option<MultiplexedChannel>,
    backoff: ReconnectBackoff,
    connected: tokio::time::Instant,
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
        let delay = (Duration::from_secs(2u64.pow(self.failures.min(5))) + jitter)
            .min(Duration::from_secs(30));
        self.failures = self.failures.saturating_add(1);
        self.next = tokio::time::Instant::now() + delay;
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
        let entry = {
            let mut peers = pool.peers.lock().await;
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
                    }))
                })
                .clone()
        };
        let mut bridge = entry.lock().await;
        if let Some(channel) = bridge.channel.as_ref() {
            if channel.revalidate().is_ok() {
                return Ok(channel.clone());
            }
            bridge.channel = None;
            if bridge.connected.elapsed() >= Duration::from_secs(30) {
                bridge.backoff.failures = 0;
            }
            bridge.backoff.failed();
        }
        tokio::time::sleep_until(bridge.backoff.next).await;
        let result = async {
            let stream = self.spawn_in_home(Path::new(&peer.home))?;
            let channel =
                AuthenticatedChannel::connect(stream, identity, trust, peer, pool).await?;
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
                bridge.channel = Some(channel.clone());
                Ok(channel)
            }
            Err(error) => {
                bridge.backoff.failed();
                Err(error)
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
                "ConnectTimeout=10",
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
        })
    }
}

impl SshStream {
    fn drain_errors(&mut self, cx: &mut Context<'_>) {
        let mut bytes = [0; 4096];
        for _ in 0..16 {
            let mut buffer = ReadBuf::new(&mut bytes);
            match Pin::new(&mut self.errors).poll_read(cx, &mut buffer) {
                Poll::Ready(Ok(())) if !buffer.filled().is_empty() => {}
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
mod tests {
    use super::*;
    #[test]
    fn reconnect_backoff_grows_and_is_bounded() {
        let mut backoff = ReconnectBackoff::default();
        for expected in [1000, 2000, 4000, 8000, 16000, 30000, 30000] {
            let before = tokio::time::Instant::now();
            backoff.failed();
            let delay = backoff.next.saturating_duration_since(before);
            assert!(delay >= Duration::from_millis(expected));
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
