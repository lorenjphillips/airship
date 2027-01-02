use super::*;
use crate::transport::BULK_ADMISSION_LIMIT;
use std::task::{Context, Poll};
use tokio::{
    io::ReadBuf,
    time::{Instant, timeout_at},
};

const IDLE: Duration = Duration::from_secs(60);
pub(super) const PROBE_WRITE_LIMIT: Duration = Duration::from_secs(10);
const ANSWER_WINDOW: Duration = BULK_ADMISSION_LIMIT.saturating_add(Duration::from_secs(15));

pub(super) fn probes(capabilities: &[String]) -> bool {
    capabilities.iter().any(|cap| cap == ipc::CHANNEL_LIVENESS)
}

#[derive(Clone, Copy)]
pub(super) struct Activity {
    last_read: Instant,
    answer_by: Option<Instant>,
}

impl Activity {
    pub(super) fn now() -> Self {
        Self {
            last_read: Instant::now(),
            answer_by: None,
        }
    }
}

struct Reader<'a, R> {
    stream: &'a mut R,
    clock: &'a StdMutex<Activity>,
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
            *self.clock.lock().map_err(|_| std::io::ErrorKind::Other)? = Activity::now();
        }
        result
    }
}

pub(super) async fn receive_idle(
    authority: &ChannelAuthority,
    stream: &mut (impl AsyncRead + Unpin),
    writer: &Mutex<impl AsyncWrite + Unpin>,
    clock: &StdMutex<Activity>,
) -> Result<(ChannelMessage, Option<ipc::bulk::Reservation>)> {
    let lock = || clock.lock().map_err(|_| Error::Revoked);
    let mut reader = Reader { stream, clock };
    loop {
        let mut read = std::pin::pin!(receive_charged(&mut reader));
        let received = loop {
            let activity = *lock()?;
            let deadline = activity.answer_by.unwrap_or(activity.last_read + IDLE);
            if let Ok(result) = timeout_at(deadline, &mut read).await {
                break result?;
            }
            let activity = *lock()?;
            if activity.answer_by.is_some() {
                return Err(Error::Deadline);
            }
            if activity.last_read + IDLE > Instant::now() {
                continue;
            }
            let mut writer = tokio::select! {
                biased;
                result = &mut read => break result?,
                writer = writer.lock() => writer,
            };
            if lock()?.last_read + IDLE > Instant::now() {
                continue;
            }
            multiplex::write_probe(authority, &mut *writer, ChannelMessage::Ping).await?;
            lock()?.answer_by = Some(Instant::now() + ANSWER_WINDOW);
        };
        if !matches!(received.0, ChannelMessage::Pong) {
            return Ok(received);
        }
    }
}
