use super::*;
use crate::transport::bulk_slot;
use airship_protocol::catalog;
use tokio::{sync::SemaphorePermit, time};

type ChannelWriter = Pin<Box<dyn AsyncWrite + Send>>;

const MAX_LONG_POLLS: usize = 3;

struct Sending {
    writer: ChannelWriter,
    sequence: u64,
}

struct MultiplexedState {
    capabilities: Vec<String>,
    authority: ChannelAuthority,
    binding: ChannelBinding,
    sending: Mutex<Sending>,
    pending: StdMutex<BTreeMap<u64, mpsc::Sender<Message>>>,
    capacity: Semaphore,
    polls: Arc<Semaphore>,
    global_capacity: Arc<Semaphore>,
    bulk_waiters: Option<Arc<Semaphore>>,
    issued: std::sync::atomic::AtomicU64,
    _permit: Option<OwnedSemaphorePermit>,
}

impl Drop for MultiplexedState {
    fn drop(&mut self) {
        self.authority.close();
    }
}

#[derive(Clone)]
pub struct MultiplexedChannel(Arc<MultiplexedState>);

pub struct ReservedPoll {
    channel: MultiplexedChannel,
    _permit: OwnedSemaphorePermit,
}

impl ReservedPoll {
    pub async fn forward(
        self,
        request: ForwardRequest,
        caller: &VerifiedCaller,
        flushed: tokio::sync::oneshot::Sender<()>,
    ) -> Result<Message> {
        self.channel
            .forward_inner(request, caller, |_| async { Ok(()) }, Some(flushed))
            .await
    }
}

struct PendingRequest {
    state: Arc<MultiplexedState>,
    sequence: u64,
    written: bool,
}
impl Drop for PendingRequest {
    fn drop(&mut self) {
        if !self.written {
            self.state.authority.close();
        }
        if let Ok(mut pending) = self.state.pending.lock() {
            pending.remove(&self.sequence);
        }
    }
}

pub struct ChannelRequests<S> {
    channel: AuthenticatedChannel<S>,
    reader: tokio::io::ReadHalf<TlsStream<S>>,
    writer: Arc<Mutex<ChannelWriter>>,
    last_read: StdMutex<time::Instant>,
}

#[derive(Clone)]
pub struct ChannelResponder {
    writer: Arc<Mutex<ChannelWriter>>,
    authority: ChannelAuthority,
    binding: ChannelBinding,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> AuthenticatedChannel<S> {
    pub fn multiplex(self) -> Result<MultiplexedChannel> {
        self.multiplex_bounded(8, None)
    }

    pub fn multiplex_bulk(mut self, pool: &ChannelPool) -> Result<MultiplexedChannel> {
        self.request_capacity = pool.bulk_requests.clone();
        self.multiplex_bounded(1, Some(pool.bulk_waiters.clone()))
    }

    fn multiplex_bounded(
        mut self,
        limit: usize,
        bulk_waiters: Option<Arc<Semaphore>>,
    ) -> Result<MultiplexedChannel> {
        if !self.outbound
            || !self
                .capabilities
                .iter()
                .any(|capability| capability == "multiplex-v1")
        {
            return Err(Error::Incompatible);
        }
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| Error::Identity)?;
        let (mut reader, writer) = tokio::io::split(self.stream.take().ok_or(Error::Revoked)?);
        let state = Arc::new(MultiplexedState {
            capabilities: self.capabilities.clone(),
            authority: self.authority.clone(),
            binding: self.binding.clone(),
            sending: Mutex::new(Sending {
                writer: Box::pin(writer),
                sequence: self.sequence,
            }),
            pending: StdMutex::new(BTreeMap::new()),
            capacity: Semaphore::new(limit),
            polls: Arc::new(Semaphore::new(MAX_LONG_POLLS)),
            global_capacity: self.request_capacity.clone(),
            bulk_waiters,
            issued: std::sync::atomic::AtomicU64::new(self.sequence),
            _permit: self._permit.take(),
        });
        let weak = Arc::downgrade(&state);
        runtime.spawn(async move {
            loop {
                let message = guard(&self.authority, receive(&mut reader)).await;
                let Some(state) = weak.upgrade() else {
                    break;
                };
                if matches!(message, Ok(ChannelMessage::Ping))
                    && liveness::probes(&state.capabilities)
                {
                    let pong = guard(&state.authority, async {
                        let mut sending = state.sending.lock().await;
                        time::timeout(
                            liveness::PROBE_DEADLINE,
                            send_frame(&mut sending.writer, ChannelMessage::Pong),
                        )
                        .await
                        .map_err(|_| Error::Deadline)?
                    });
                    if pong.await.is_err() {
                        break;
                    }
                    continue;
                }
                let Ok(ChannelMessage::DelegatedReply { sequence, response }) = message else {
                    break;
                };
                let Ok(number) = sequence.parse::<u64>() else {
                    break;
                };
                if number == 0
                    || number.to_string() != sequence
                    || number > state.issued.load(std::sync::atomic::Ordering::Acquire)
                {
                    break;
                }
                let sequence = number;
                let terminal = matches!(response.as_ref(), Message::Reply { .. });
                if !terminal && !matches!(response.as_ref(), Message::Accepted { .. }) {
                    break;
                }
                let sender = match state.pending.lock() {
                    Ok(mut pending) => {
                        if terminal {
                            pending.remove(&sequence)
                        } else {
                            pending.get(&sequence).cloned()
                        }
                    }
                    Err(_) => break,
                };
                if let Some(sender) = sender {
                    match sender.try_send(*response) {
                        Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => break,
                    }
                }
            }
            self.authority.close();
            if let Some(state) = weak.upgrade()
                && let Ok(mut pending) = state.pending.lock()
            {
                pending.clear();
            }
        });
        Ok(MultiplexedChannel(state))
    }

    pub fn requests(mut self) -> Result<(ChannelRequests<S>, ChannelResponder)> {
        if self.outbound
            || !self
                .capabilities
                .iter()
                .any(|capability| capability == "multiplex-v1")
        {
            return Err(Error::Incompatible);
        }
        let (reader, writer) = tokio::io::split(self.stream.take().ok_or(Error::Revoked)?);
        let responder = ChannelResponder {
            writer: Arc::new(Mutex::new(Box::pin(writer))),
            authority: self.authority.clone(),
            binding: self.binding.clone(),
        };
        Ok((
            ChannelRequests {
                channel: self,
                reader,
                writer: responder.writer.clone(),
                last_read: StdMutex::new(time::Instant::now()),
            },
            responder,
        ))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> ChannelRequests<S> {
    pub async fn receive(&mut self) -> Result<DelegatedCaller> {
        let result = guard(&self.channel.authority, async {
            if liveness::probes(&self.channel.capabilities) {
                liveness::receive_idle(&mut self.reader, &self.writer, &self.last_read).await
            } else {
                receive_charged(&mut self.reader).await
            }
        })
        .await;
        let (message, charge) = result.inspect_err(|_| self.channel.close())?;
        let ChannelMessage::DelegatedRequest { request } = message else {
            self.channel.close();
            return Err(Error::Delegation);
        };
        let mut caller = self.channel.admit(*request)?;
        caller._bulk = charge;
        Ok(caller)
    }
}

impl ChannelResponder {
    pub async fn respond(&self, admitted: &DelegatedCaller, response: Message) -> Result<()> {
        if admitted.request.binding != self.binding
            || !matches!(response, Message::Reply { .. } | Message::Accepted { .. })
        {
            return Err(Error::Delegation);
        }
        let result = tokio::time::timeout(
            admitted.expires.saturating_duration_since(Instant::now()),
            guard(&self.authority, async {
                let mut writer = self.writer.lock().await;
                let mut delivery = FrameDelivery {
                    authority: &self.authority,
                    complete: false,
                };
                send(
                    &mut *writer,
                    ChannelMessage::DelegatedReply {
                        sequence: admitted.request.sequence.to_string(),
                        response: Box::new(response),
                    },
                )
                .await?;
                delivery.complete = true;
                Ok(())
            }),
        )
        .await
        .map_err(|_| Error::Deadline)
        .and_then(|result| result);
        if result.is_err() {
            self.authority.close();
        }
        result
    }
}

struct FrameDelivery<'a> {
    authority: &'a ChannelAuthority,
    complete: bool,
}
impl Drop for FrameDelivery<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.authority.close();
        }
    }
}

impl MultiplexedChannel {
    pub fn connection_id(&self) -> &str {
        &self.0.binding.connection_id
    }

    pub fn capabilities(&self) -> &[String] {
        &self.0.capabilities
    }

    pub fn close(&self) {
        self.0.authority.close();
    }

    pub fn revalidate(&self) -> Result<()> {
        self.0.authority.check_binding(&self.0.binding, true)
    }

    pub async fn forward(
        &self,
        request: ForwardRequest,
        caller: &VerifiedCaller,
    ) -> Result<Message> {
        self.forward_observed(request, caller, |_| async { Ok(()) })
            .await
    }

    pub async fn forward_observed<F, Fut>(
        &self,
        request: ForwardRequest,
        caller: &VerifiedCaller,
        accepted: F,
    ) -> Result<Message>
    where
        F: FnMut(Message) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        self.forward_inner(request, caller, accepted, None).await
    }

    pub async fn reserve_poll(&self) -> Result<ReservedPoll> {
        let _permit = guard(&self.0.authority, async {
            self.0
                .polls
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| Error::Capacity)
        })
        .await?;
        Ok(ReservedPoll {
            channel: self.clone(),
            _permit,
        })
    }

    async fn reserve_request(
        &self,
        invocation: &Invocation,
        expires: time::Instant,
    ) -> Result<(SemaphorePermit<'_>, SemaphorePermit<'_>)> {
        let state = &self.0;
        let local = &state.capacity;
        let global = &state.global_capacity;
        if let Ok(peer) = local.try_acquire()
            && let Ok(pool) = global.try_acquire()
        {
            return Ok((peer, pool));
        }
        let waiters = state.bulk_waiters.as_ref().ok_or(Error::Capacity)?;
        if !catalog::find(invocation.command.wire())
            .is_some_and(|spec| spec.effect_for(&invocation.arguments) == catalog::Effect::Read)
        {
            return Err(Error::Capacity);
        }
        let _waiting = waiters.try_acquire().map_err(|_| Error::Capacity)?;
        time::timeout_at(
            expires,
            guard(&state.authority, async {
                let peer = local.acquire().await.map_err(|_| Error::Capacity)?;
                let pool = global.acquire().await.map_err(|_| Error::Capacity)?;
                Ok((peer, pool))
            }),
        )
        .await
        .map_err(|_| Error::Capacity)?
    }

    async fn forward_inner<F, Fut>(
        &self,
        request: ForwardRequest,
        caller: &VerifiedCaller,
        mut accepted: F,
        flushed: Option<tokio::sync::oneshot::Sender<()>>,
    ) -> Result<Message>
    where
        F: FnMut(Message) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        self.revalidate()?;
        let timeout = request.remaining;
        if timeout.is_zero() || timeout > response_limit(&request.invocation)? {
            return Err(Error::Deadline);
        }
        let expires = time::Instant::now()
            .checked_add(timeout)
            .ok_or(Error::Deadline)?;
        let _permits = self.reserve_request(&request.invocation, expires).await?;
        let id = request.request_key.random.clone();
        let command = request.invocation.command.wire();
        let host = &self.0.binding.destination.identity.host;
        time::timeout_at(
            expires,
            guard(&self.0.authority, async {
                let mut request = request;
                request.remaining = expires.saturating_duration_since(time::Instant::now());
                let (mut delegated, mut plan) =
                    prepare_request(&self.0.binding, u64::MAX, request, caller)?;
                let transfer = if plan.is_some() {
                    let slot = time::timeout_at(expires, bulk_slot())
                        .await
                        .map_err(|_| Error::Capacity)?;
                    Some(slot.map_err(|_| Error::Capacity)?)
                } else {
                    None
                };
                let mut sending = self.0.sending.lock().await;
                let sequence = sending.sequence.checked_add(1).ok_or(Error::Replay)?;
                delegated.sequence = sequence;
                let remaining = expires.saturating_duration_since(time::Instant::now());
                delegated.remaining_ms =
                    u64::try_from(remaining.as_millis()).map_err(|_| Error::Deadline)?;
                if delegated.remaining_ms == 0 {
                    return Err(Error::Capacity);
                }
                if let Some(bulk) = &mut plan {
                    let ipc::bulk::Frame::Begin { template, .. } = &mut bulk.begin else {
                        return Err(Error::Codec);
                    };
                    if template.is_null() {
                        plan = request_plan(&delegated)?;
                    } else {
                        let header = template.get_mut("request").ok_or(Error::Codec)?;
                        header["sequence"] = sequence.to_string().into();
                        header["remaining_ms"] = delegated.remaining_ms.into();
                    }
                }
                let bulk = plan.zip(transfer);
                let (tx, mut rx) = mpsc::channel(4);
                self.0
                    .pending
                    .lock()
                    .map_err(|_| Error::Revoked)?
                    .insert(sequence, tx);
                let mut pending = PendingRequest {
                    state: self.0.clone(),
                    sequence,
                    written: false,
                };
                sending.sequence = sequence;
                self.0
                    .issued
                    .store(sequence, std::sync::atomic::Ordering::Release);
                let writer = &mut sending.writer;
                let sent = if let Some((plan, slot)) = bulk {
                    drop(delegated);
                    send_bulk(writer, plan, slot).await
                } else {
                    let request = Box::new(delegated);
                    send_frame(writer, ChannelMessage::DelegatedRequest { request }).await
                };
                if sent.is_err() {
                    self.0.authority.close();
                    return Err(Error::OutcomeUnknown);
                }
                pending.written = true;
                drop(sending);
                if let Some(flushed) = flushed {
                    let _ = flushed.send(());
                }
                loop {
                    match rx.recv().await.ok_or(Error::OutcomeUnknown)? {
                        ref response @ Message::Accepted {
                            id: ref received, ..
                        } if received == &id => accepted(response.clone()).await?,
                        ref response @ Message::Reply {
                            id: ref received,
                            exit,
                            ref envelope,
                            ..
                        } if received == &id
                            && envelope.command == command
                            && &envelope.host == host
                            && exit == envelope.exit_code()
                            && envelope.schema == airship_protocol::SCHEMA
                            && envelope.ok == envelope.error.is_none() =>
                        {
                            return Ok(response.clone());
                        }
                        _ => {
                            self.0.authority.close();
                            return Err(Error::OutcomeUnknown);
                        }
                    }
                }
            }),
        )
        .await
        .map_err(|_| Error::OutcomeUnknown)?
        .map_err(|error| match error {
            Error::Capacity | Error::Delegation | Error::Replay => error,
            _ => Error::OutcomeUnknown,
        })
    }
}
