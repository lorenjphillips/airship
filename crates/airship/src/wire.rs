use airship_engine::transport::bulk_slot;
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

const FRAME_DEADLINE: Duration = Duration::from_secs(30);

async fn frame(
    stream: &mut (impl AsyncRead + Unpin),
    budget: Arc<Semaphore>,
    lead: Option<u8>,
) -> io::Result<(Message, OwnedSemaphorePermit)> {
    let length = match lead {
        Some(lead) => {
            let mut rest = [0; 3];
            stream.read_exact(&mut rest).await?;
            u32::from_be_bytes([lead, rest[0], rest[1], rest[2]]) as usize
        }
        None => stream.read_u32().await? as usize,
    };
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

async fn incoming(
    stream: &mut (impl AsyncRead + Unpin),
    budget: Arc<Semaphore>,
    lead: Option<u8>,
) -> io::Result<(Message, Charge)> {
    let (message, charge) = frame(stream, budget.clone(), lead).await?;
    let Message::Bulk { frame: begin } = message else {
        return Ok((
            message,
            Charge {
                _frame: charge,
                _bulk: None,
            },
        ));
    };
    let _transfer = bulk_slot().await.map_err(io::Error::other)?;
    let mut assembly = bulk::Assembly::new(begin).map_err(io::Error::other)?;
    drop(charge);
    loop {
        let (message, charge) = frame(stream, budget.clone(), None).await?;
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
}

pub async fn receive_charged(
    stream: &mut (impl AsyncRead + Unpin),
    budget: Arc<Semaphore>,
) -> io::Result<(Message, Charge)> {
    tokio::time::timeout(FRAME_DEADLINE, incoming(stream, budget, None))
        .await
        .map_err(io::Error::other)?
}

async fn after_idle(
    stream: &mut (impl AsyncRead + Unpin),
    budget: Arc<Semaphore>,
    deadline: Duration,
) -> io::Result<(Message, Charge)> {
    let lead = stream.read_u8().await?;
    tokio::time::timeout(deadline, incoming(stream, budget, Some(lead)))
        .await
        .map_err(io::Error::other)?
}

pub async fn receive_waiting(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Message> {
    after_idle(
        stream,
        Arc::new(Semaphore::new(ipc::MAX_FRAME_LEN)),
        FRAME_DEADLINE,
    )
    .await
    .map(|(message, _)| message)
}

pub async fn receive_subscription(
    stream: &mut (impl AsyncRead + Unpin),
    budget: Arc<Semaphore>,
) -> io::Result<(Message, Charge)> {
    after_idle(stream, budget, FRAME_DEADLINE).await
}

async fn send_frame(stream: &mut (impl AsyncWrite + Unpin), message: Message) -> io::Result<()> {
    let bytes = ipc::encode(&Record::new(message)).map_err(io::Error::other)?;
    stream.write_all(&bytes).await
}

pub async fn send(stream: &mut (impl AsyncWrite + Unpin), message: Message) -> io::Result<()> {
    tokio::time::timeout(FRAME_DEADLINE, async {
        if matches!(message, Message::Bulk { .. }) {
            return Err(io::Error::other("unexpected bulk record"));
        }
        let record = Record::new(message);
        let value = serde_json::to_value(&record).map_err(io::Error::other)?;
        let Some(plan) = bulk::Plan::new(value).map_err(io::Error::other)? else {
            return send_frame(stream, record.message).await;
        };
        drop(record);
        let _transfer = bulk_slot().await.map_err(io::Error::other)?;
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
    bulk::Plan::new(value.clone())
        .map(|_| ())
        .map_err(|failure| {
            let mut record = crate::service::error(
                match failure {
                    bulk::Error::TooLarge => "content_too_large",
                    bulk::Error::Capacity => "store_busy",
                    _ => "invalid_value",
                },
                failure.to_string(),
            );
            record.details = serde_json::json!({"limit":bulk::TEXT_LIMIT});
            record
        })
}

pub async fn send_binary(
    stream: &mut (impl AsyncWrite + Unpin),
    content: &bulk::Content,
    source: &mut (impl std::io::Read + Send),
) -> io::Result<()> {
    let mut verifier =
        bulk::Verifier::new(content.clone(), bulk::BINARY_LIMIT).map_err(io::Error::other)?;
    let mut buffer = vec![0; bulk::CHUNK_LEN];
    let mut offset = 0u64;
    tokio::time::timeout(FRAME_DEADLINE, async {
        let _transfer = bulk_slot().await.map_err(io::Error::other)?;
        loop {
            let count = source.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            let frame = bulk::Frame::chunk(content, offset, &buffer[..count]);
            verifier
                .push(frame.clone(), &mut io::sink())
                .map_err(io::Error::other)?;
            send_frame(stream, Message::Bulk { frame }).await?;
            offset += count as u64;
            tokio::task::yield_now().await;
        }
        verifier.finish().map_err(io::Error::other)?;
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

pub async fn receive_binary(
    stream: &mut (impl AsyncRead + Unpin),
    content: &bulk::Content,
    sink: &mut (impl std::io::Write + Send),
    budget: Arc<Semaphore>,
) -> io::Result<()> {
    let mut verifier =
        bulk::Verifier::new(content.clone(), bulk::BINARY_LIMIT).map_err(io::Error::other)?;
    tokio::time::timeout(FRAME_DEADLINE, async {
        let _transfer = bulk_slot().await.map_err(io::Error::other)?;
        loop {
            let (message, _charge) = frame(stream, budget.clone(), None).await?;
            let Message::Bulk { frame } = message else {
                return Err(io::Error::other("binary upload interrupted"));
            };
            if frame == bulk::Frame::End {
                return verifier.finish().map_err(io::Error::other);
            }
            verifier.push(frame, sink).map_err(io::Error::other)?;
            tokio::task::yield_now().await;
        }
    })
    .await
    .map_err(io::Error::other)?
}

#[cfg(test)]
mod tests {
    use super::*;
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn runtime() -> io::Result<tokio::runtime::Runtime> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
    }

    #[test]
    fn third_bulk_send_waits_for_space_and_respects_deadlines() -> io::Result<()> {
        let _serial = SERIAL.lock().map_err(|_| io::Error::other("test lock"))?;
        runtime()?.block_on(async {
            tokio::time::pause();
            let first = bulk_slot().await.map_err(io::Error::other)?;
            let _second = bulk_slot().await.map_err(io::Error::other)?;
            let mut bytes = Vec::new();
            let message = || Message::UploadReady {
                id: "x".repeat(bulk::THRESHOLD + 1),
            };
            assert!(
                tokio::time::timeout(Duration::from_millis(10), send(&mut bytes, message()))
                    .await
                    .is_err()
            );
            assert!(bytes.is_empty());
            let release = async {
                tokio::task::yield_now().await;
                drop(first);
            };
            let (sent, ()) = tokio::join!(send(&mut bytes, message()), release);
            sent?;
            assert!(!bytes.is_empty());
            Ok(())
        })
    }

    #[test]
    fn subscription_waits_through_idle_but_bounds_a_started_frame() -> io::Result<()> {
        let _serial = SERIAL
            .lock()
            .map_err(|failure| io::Error::other(failure.to_string()))?;
        runtime()?.block_on(async {
            let budget = || Arc::new(Semaphore::new(ipc::MAX_FRAME_LEN));
            let deadline = Duration::from_millis(40);
            let message = Message::UploadReady {
                id: "fixture".into(),
            };
            let (mut sender, mut receiver) = tokio::io::duplex(4096);
            let reader = async {
                let (received, _) = after_idle(&mut receiver, budget(), deadline).await?;
                Ok::<_, io::Error>(received)
            };
            let writer = async {
                tokio::time::sleep(deadline * 5).await;
                send(&mut sender, message.clone()).await
            };
            let (received, sent) = tokio::join!(reader, writer);
            sent?;
            assert_eq!(
                serde_json::to_value(received?).map_err(io::Error::other)?,
                serde_json::to_value(&message).map_err(io::Error::other)?
            );

            let (mut sender, mut receiver) = tokio::io::duplex(4096);
            sender.write_all(&[0]).await?;
            assert!(after_idle(&mut receiver, budget(), deadline).await.is_err());
            Ok(())
        })
    }

    #[test]
    fn small_records_keep_the_existing_bytes() -> io::Result<()> {
        let _serial = SERIAL
            .lock()
            .map_err(|failure| io::Error::other(failure.to_string()))?;
        let message = Message::UploadReady {
            id: "fixture".into(),
        };
        let expected = ipc::encode(&Record::new(message.clone())).map_err(io::Error::other)?;
        runtime()?.block_on(async {
            let (mut sender, mut receiver) = tokio::io::duplex(4096);
            send(&mut sender, message).await?;
            let mut actual = vec![0; expected.len()];
            receiver.read_exact(&mut actual).await?;
            assert_eq!(actual, expected);
            Ok(())
        })
    }

    #[test]
    fn large_request_and_reply_roundtrip_with_small_frame_budget() -> io::Result<()> {
        let _serial = SERIAL
            .lock()
            .map_err(|failure| io::Error::other(failure.to_string()))?;
        runtime()?.block_on(async {
            let text = "λ\n".repeat(400_000);
            let invocation = ipc::Invocation {
                command: airship_protocol::CommandId::Send,
                arguments: serde_json::from_value(
                    serde_json::json!({"target":"fixture","text":text}),
                )
                .map_err(io::Error::other)?,
                options: Default::default(),
            };
            let request = Message::Request {
                id: "fixture".into(),
                generation: "fixture-generation".into(),
                request_key: None,
                timeout_ms: 30000,
                invocation,
                secret_input: None,
            };
            let envelope = airship_protocol::public::Envelope::success(
                "transcript",
                "fixture-host",
                serde_json::json!({"events":[{"text":text}]}),
            );
            let reply = Message::Reply {
                id: "fixture".into(),
                exit: 0,
                envelope,
                operation_id: None,
            };
            for message in [request, reply] {
                let expected = message.clone();
                let (mut sender, mut receiver) = tokio::io::duplex(8192);
                let (sent, received) = tokio::join!(
                    send(&mut sender, message),
                    receive_charged(&mut receiver, Arc::new(Semaphore::new(ipc::MAX_FRAME_LEN)))
                );
                sent?;
                assert_eq!(received?.0, expected);
            }
            Ok(())
        })
    }

    #[test]
    fn binary_parts_preserve_non_utf8_and_reject_truncation() -> io::Result<()> {
        let _serial = SERIAL
            .lock()
            .map_err(|failure| io::Error::other(failure.to_string()))?;
        runtime()?.block_on(async {
            let bytes: Vec<u8> = (0..1024 * 1024).map(|i| (i % 256) as u8).collect();
            let content = bulk::Content::of(&bytes);
            let mut source = io::Cursor::new(&bytes);
            let mut actual = Vec::new();
            let (mut sender, mut receiver) = tokio::io::duplex(8192);
            let (sent, received) = tokio::join!(
                send_binary(&mut sender, &content, &mut source),
                receive_binary(
                    &mut receiver,
                    &content,
                    &mut actual,
                    Arc::new(Semaphore::new(ipc::MAX_FRAME_LEN))
                )
            );
            sent?;
            received?;
            assert_eq!(actual, bytes);
            let (mut sender, mut receiver) = tokio::io::duplex(8192);
            send_frame(
                &mut sender,
                Message::Bulk {
                    frame: bulk::Frame::End,
                },
            )
            .await?;
            assert!(
                receive_binary(
                    &mut receiver,
                    &content,
                    &mut Vec::new(),
                    Arc::new(Semaphore::new(ipc::MAX_FRAME_LEN))
                )
                .await
                .is_err()
            );
            Ok(())
        })
    }
}
