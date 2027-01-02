use super::*;
use std::task::{Context, Poll};
use tokio::{
    io::ReadBuf,
    time::{Instant, timeout_at},
};

const IDLE: Duration = Duration::from_secs(60);
pub(super) const PROBE_DEADLINE: Duration = Duration::from_secs(10);

pub(super) fn probes(capabilities: &[String]) -> bool {
    capabilities.iter().any(|cap| cap == ipc::CHANNEL_LIVENESS)
}

struct Reader<'a, R> {
    stream: &'a mut R,
    last: &'a StdMutex<Instant>,
}

impl<R: AsyncRead + Unpin> AsyncRead for Reader<'_, R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.stream).poll_read(cx, buf);
        if matches!(result, Poll::Ready(Ok(()))) && buf.filled().len() > before {
            *self.last.lock().map_err(|_| std::io::ErrorKind::Other)? = Instant::now();
        }
        result
    }
}

pub(super) async fn receive_idle(
    stream: &mut (impl AsyncRead + Unpin),
    writer: &Mutex<impl AsyncWrite + Unpin>,
    last: &StdMutex<Instant>,
) -> Result<(ChannelMessage, Option<ipc::bulk::Reservation>)> {
    let activity = || last.lock().map(|t| *t).map_err(|_| Error::Revoked);
    let mut reader = Reader { stream, last };
    loop {
        let mut read = std::pin::pin!(receive_charged(&mut reader));
        let received = loop {
            let idle = activity()? + IDLE;
            if let Ok(result) = timeout_at(idle, &mut read).await {
                break result?;
            }
            if activity()? + IDLE > Instant::now() {
                continue;
            }
            let mut writer = tokio::select! {
                biased;
                result = &mut read => break result?,
                writer = writer.lock() => writer,
            };
            let before = activity()?;
            if before + IDLE > Instant::now() {
                continue;
            }
            tokio::time::timeout(
                PROBE_DEADLINE,
                send_frame(&mut *writer, ChannelMessage::Ping),
            )
            .await
            .map_err(|_| Error::Deadline)??;
            drop(writer);
            if let Ok(result) = timeout_at(Instant::now() + PROBE_DEADLINE, &mut read).await {
                break result?;
            }
            if activity()? == before {
                return Err(Error::Deadline);
            }
        };
        if !matches!(received.0, ChannelMessage::Pong) {
            return Ok(received);
        }
    }
}
