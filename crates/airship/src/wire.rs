use airship_protocol::ipc::{self, Message, Record};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub async fn receive(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Message> {
    let length = length(stream).await?;
    let mut payload = vec![0; length];
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        stream.read_exact(&mut payload),
    )
    .await
    .map_err(io::Error::other)??;
    ipc::decode_payload(&payload)
        .map(|record| record.message)
        .map_err(io::Error::other)
}

pub async fn send(stream: &mut (impl AsyncWrite + Unpin), message: Message) -> io::Result<()> {
    let bytes = ipc::encode(&Record::new(message)).map_err(io::Error::other)?;
    tokio::time::timeout(std::time::Duration::from_secs(30), stream.write_all(&bytes))
        .await
        .map_err(io::Error::other)?
}

async fn length(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<usize> {
    let length = stream.read_u32().await? as usize;
    if length == 0 || length > ipc::MAX_FRAME_LEN {
        return Err(io::Error::other("invalid IPC frame size"));
    }
    Ok(length)
}

pub async fn receive_charged(
    stream: &mut (impl AsyncRead + Unpin),
    budget: std::sync::Arc<tokio::sync::Semaphore>,
) -> io::Result<(Message, tokio::sync::OwnedSemaphorePermit)> {
    let length = length(stream).await?;
    let charge = budget
        .try_acquire_many_owned(length as u32)
        .map_err(io::Error::other)?;
    let mut payload = vec![0; length];
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        stream.read_exact(&mut payload),
    )
    .await
    .map_err(io::Error::other)??;
    let message = ipc::decode_payload(&payload)
        .map_err(io::Error::other)?
        .message;
    Ok((message, charge))
}
