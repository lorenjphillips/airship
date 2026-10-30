use airship_protocol::ipc::{self, Message, Record, bulk};
use std::{io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{OwnedSemaphorePermit, Semaphore},
};

pub struct Charge {
    _frame: OwnedSemaphorePermit,
    _bulk: Option<bulk::Reservation>,
}

async fn frame(
    stream: &mut (impl AsyncRead + Unpin),
    budget: Arc<Semaphore>,
) -> io::Result<(Message, OwnedSemaphorePermit)> {
    let length = stream.read_u32().await? as usize;
    if length == 0 || length > ipc::MAX_FRAME_LEN {
        return Err(io::Error::other("invalid IPC frame size"));
    }
    let charge = budget
        .try_acquire_many_owned(length as u32)
        .map_err(io::Error::other)?;
    let mut payload = vec![0; length];
    stream.read_exact(&mut payload).await?;
    let message = ipc::decode_payload(&payload)
        .map_err(io::Error::other)?
        .message;
    Ok((message, charge))
}

pub async fn receive(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Message> {
    receive_charged(stream, Arc::new(Semaphore::new(ipc::MAX_FRAME_LEN)))
        .await
        .map(|(message, _)| message)
}

pub async fn receive_charged(
    stream: &mut (impl AsyncRead + Unpin),
    budget: Arc<Semaphore>,
) -> io::Result<(Message, Charge)> {
    tokio::time::timeout(Duration::from_secs(30), async {
        let (message, charge) = frame(stream, budget.clone()).await?;
        let Message::Bulk { frame: begin } = message else {
            return Ok((
                message,
                Charge {
                    _frame: charge,
                    _bulk: None,
                },
            ));
        };
        let mut assembly = bulk::Assembly::new(begin).map_err(io::Error::other)?;
        drop(charge);
        loop {
            let (message, charge) = frame(stream, budget.clone()).await?;
            let Message::Bulk { frame: part } = message else {
                return Err(io::Error::other("bulk content interrupted"));
            };
            if part == bulk::Frame::End {
                let (value, reservation) = assembly.finish().map_err(io::Error::other)?;
                let message = ipc::decode_value(value).map_err(io::Error::other)?.message;
                if matches!(message, Message::Bulk { .. }) {
                    return Err(io::Error::other("nested bulk content"));
                }
                return Ok((
                    message,
                    Charge {
                        _frame: charge,
                        _bulk: Some(reservation),
                    },
                ));
            }
            assembly.push(part).map_err(io::Error::other)?;
        }
    })
    .await
    .map_err(io::Error::other)?
}

async fn send_frame(stream: &mut (impl AsyncWrite + Unpin), message: Message) -> io::Result<()> {
    let bytes = ipc::encode(&Record::new(message)).map_err(io::Error::other)?;
    stream.write_all(&bytes).await
}

pub async fn send(stream: &mut (impl AsyncWrite + Unpin), message: Message) -> io::Result<()> {
    tokio::time::timeout(Duration::from_secs(30), async {
        let value = serde_json::to_value(Record::new(message.clone())).map_err(io::Error::other)?;
        if matches!(message, Message::Bulk { .. }) {
            return Err(io::Error::other("unexpected bulk record"));
        }
        let Some(plan) = bulk::Plan::new(value).map_err(io::Error::other)? else {
            return send_frame(stream, message).await;
        };
        let _transfer = bulk::Transfer::new().map_err(io::Error::other)?;
        let bulk::Frame::Begin { contents, .. } = &plan.begin else {
            return Err(io::Error::other("invalid bulk plan"));
        };
        let contents = contents.clone();
        send_frame(stream, Message::Bulk { frame: plan.begin }).await?;
        for (body, reference) in plan.bodies.iter().zip(contents) {
            for (index, bytes) in body.chunks(bulk::CHUNK_LEN).enumerate() {
                send_frame(
                    stream,
                    Message::Bulk {
                        frame: bulk::Frame::chunk(
                            &reference.content,
                            (index * bulk::CHUNK_LEN) as u64,
                            bytes,
                        ),
                    },
                )
                .await?;
                tokio::task::yield_now().await;
            }
        }
        send_frame(
            stream,
            Message::Bulk {
                frame: bulk::Frame::End,
            },
        )
        .await
    })
    .await
    .map_err(io::Error::other)?
}

pub fn validate_content(
    value: &serde_json::Value,
) -> Result<(), airship_protocol::public::ErrorRecord> {
    bulk::validate(value).map_err(|failure| {
        let mut record = crate::service::error(
            if matches!(failure, bulk::Error::TooLarge) {
                "content_too_large"
            } else {
                "invalid_value"
            },
            failure.to_string(),
        );
        record.details = serde_json::json!({"limit":bulk::TEXT_LIMIT});
        record
    })
}
