use super::*;
use tokio::time::timeout;

const IDLE: Duration = Duration::from_secs(60);
pub(super) const PROBE_DEADLINE: Duration = Duration::from_secs(10);

pub(super) fn probes(capabilities: &[String]) -> bool {
    capabilities.iter().any(|cap| cap == ipc::CHANNEL_LIVENESS)
}

pub(super) async fn receive_idle(
    reader: &mut (impl AsyncRead + Unpin),
    writer: &Mutex<impl AsyncWrite + Unpin>,
    capabilities: &[String],
) -> Result<(ChannelMessage, Option<ipc::bulk::Reservation>)> {
    if !probes(capabilities) {
        return timeout(IDLE + PROBE_DEADLINE, receive_charged(reader))
            .await
            .map_err(|_| Error::Deadline)?;
    }
    loop {
        let mut read = std::pin::pin!(receive_charged(reader));
        let received = match timeout(IDLE, &mut read).await {
            Ok(result) => result?,
            Err(_) => timeout(PROBE_DEADLINE, async {
                send_frame(&mut *writer.lock().await, ChannelMessage::Ping).await?;
                read.await
            })
            .await
            .map_err(|_| Error::Deadline)??,
        };
        if !matches!(received.0, ChannelMessage::Pong) {
            return Ok(received);
        }
    }
}
