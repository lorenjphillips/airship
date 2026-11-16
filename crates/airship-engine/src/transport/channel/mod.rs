mod multiplex;
pub use multiplex::{ChannelRequests, ChannelResponder, MultiplexedChannel};

use super::{
    ChannelAuthority, Error, Result, ServiceIdentity, TrustStore,
    identity::{roots, server_name},
};
use crate::identity::VerifiedCaller;
use airship_protocol::ipc::{
    self, ChannelBinding, ChannelMessage, ChannelRecord, DelegatedRequest, HostHome, Invocation,
    Message, RequestKey, TargetScope,
};
use rustls::{ClientConfig, ServerConfig, server::WebPkiClientVerifier};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{Mutex, OwnedSemaphorePermit, Semaphore, mpsc},
};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};

#[derive(Clone)]
pub struct ChannelPool {
    channels: Arc<Semaphore>,
    pub(crate) peers: Arc<super::ssh::PeerBridges>,
    control_requests: Arc<Semaphore>,
    bulk_requests: Arc<Semaphore>,
}

impl Default for ChannelPool {
    fn default() -> Self {
        Self::new()
    }
}
impl ChannelPool {
    pub fn new() -> Self {
        Self {
            channels: Arc::new(Semaphore::new(8)),
            peers: Arc::default(),
            control_requests: Arc::new(Semaphore::new(32)),
            bulk_requests: Arc::new(Semaphore::new(2)),
        }
    }
    fn reserve(&self) -> Result<OwnedSemaphorePermit> {
        self.channels
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Capacity)
    }
}

pub struct ForwardRequest {
    pub invocation: Invocation,
    pub body: Option<String>,
    pub request_key: RequestKey,
    pub scope: TargetScope,
    pub remaining: Duration,
    pub policy_revision: u64,
}

pub struct DelegatedCaller {
    pub(crate) request: DelegatedRequest,
    pub(crate) authority: ChannelAuthority,
    pub(crate) expires: Instant,
    upload: Option<ipc::bulk::Content>,
    _bulk: Option<ipc::bulk::Reservation>,
}
impl DelegatedCaller {
    #[cfg(test)]
    pub(crate) fn for_test(
        request: DelegatedRequest,
        authority: ChannelAuthority,
        expires: Instant,
    ) -> Self {
        Self {
            request,
            authority,
            expires,
            upload: None,
            _bulk: None,
        }
    }
    pub fn upload(&self) -> Option<&ipc::bulk::Content> {
        self.upload.as_ref()
    }
    pub fn request(&self) -> &DelegatedRequest {
        &self.request
    }
}

pub struct AuthenticatedChannel<S> {
    stream: Option<TlsStream<S>>,
    authority: ChannelAuthority,
    binding: ChannelBinding,
    outbound: bool,
    sequence: u64,
    capabilities: Vec<String>,
    request_capacity: Arc<Semaphore>,
    _permit: Option<OwnedSemaphorePermit>,
}

impl<S> Drop for AuthenticatedChannel<S> {
    fn drop(&mut self) {
        self.authority.close();
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AuthenticatedChannel<S> {
    pub async fn connect(
        stream: S,
        identity: &ServiceIdentity,
        trust: &TrustStore,
        peer: &HostHome,
        pool: &ChannelPool,
    ) -> Result<Self> {
        Self::connect_within(stream, identity, trust, peer, pool, Duration::from_secs(2)).await
    }

    pub async fn connect_within(
        stream: S,
        identity: &ServiceIdentity,
        trust: &TrustStore,
        peer: &HostHome,
        pool: &ChannelPool,
        deadline: Duration,
    ) -> Result<Self> {
        let permit = pool.reserve()?;
        let authority = trust.lease(identity, peer)?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|_| Error::Authentication)?
            .with_root_certificates(roots(&authority.certificate())?)
            .with_client_auth_cert(vec![identity.certificate.clone()], identity.key())
            .map_err(|_| Error::Identity)?;
        config.enable_early_data = false;
        config.resumption = rustls::client::Resumption::disabled();
        config.alpn_protocols = vec![ipc::PROTOCOL.as_bytes().to_vec()];
        let attempt = async {
            let tls = TlsConnector::from(Arc::new(config))
                .connect(server_name(peer)?, stream)
                .await
                .map_err(handshake_error)?;
            if tls.get_ref().1.peer_certificates() != Some(&[authority.certificate()][..])
                || tls.get_ref().1.alpn_protocol() != Some(ipc::PROTOCOL.as_bytes())
            {
                return Err(Error::Authentication);
            }
            let mut stream = TlsStream::Client(tls);
            let ChannelMessage::ChannelHello {
                binding,
                supported_minor,
                capabilities,
            } = receive(&mut stream)
                .await
                .map_err(|_| Error::Incompatible)?
            else {
                return Err(Error::Delegation);
            };
            let (minor, capabilities) = ipc::negotiate_channel(&supported_minor, &capabilities)
                .ok_or(Error::Incompatible)?;
            if minor != binding.minor {
                return Err(Error::Incompatible);
            }
            authority.check_binding(&binding, true)?;
            send(
                &mut stream,
                ChannelMessage::ChannelHello {
                    binding: binding.clone(),
                    supported_minor: ipc::CHANNEL_MINORS.to_vec(),
                    capabilities: capabilities.clone(),
                },
            )
            .await?;
            Ok(Self {
                stream: Some(stream),
                authority: authority.clone(),
                binding,
                outbound: true,
                sequence: 0,
                capabilities,
                request_capacity: pool.control_requests.clone(),
                _permit: Some(permit),
            })
        };
        let result = tokio::time::timeout(deadline, guard(&authority, attempt))
            .await
            .map_err(|_| Error::Deadline)
            .and_then(|value| value);
        if result.is_err() {
            authority.close();
        }
        result
    }

    pub async fn accept(
        stream: S,
        identity: &ServiceIdentity,
        trust: &TrustStore,
        peer: &HostHome,
        pool: &ChannelPool,
    ) -> Result<Self> {
        Self::accept_peers(stream, identity, trust, vec![peer.clone()], pool).await
    }

    pub async fn accept_enrolled(
        stream: S,
        identity: &ServiceIdentity,
        trust: &TrustStore,
        pool: &ChannelPool,
    ) -> Result<Self> {
        Self::accept_peers(stream, identity, trust, trust.peers()?, pool).await
    }

    async fn accept_peers(
        stream: S,
        identity: &ServiceIdentity,
        trust: &TrustStore,
        peers: Vec<HostHome>,
        pool: &ChannelPool,
    ) -> Result<Self> {
        let permit = pool.reserve()?;
        let mut authorities = Vec::new();
        for peer in &peers {
            match trust.lease(identity, peer) {
                Ok(authority) => authorities.push(authority),
                Err(Error::Authentication | Error::Revoked) => continue,
                Err(error) => return Err(error),
            }
        }
        if authorities.is_empty() {
            return Err(Error::Authentication);
        }
        let mut roots = rustls::RootCertStore::empty();
        for authority in &authorities {
            roots
                .add(authority.certificate())
                .map_err(|_| Error::Authentication)?;
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                .build()
                .map_err(|_| Error::Authentication)?;
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|_| Error::Authentication)?
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![identity.certificate.clone()], identity.key())
            .map_err(|_| Error::Identity)?;
        config.max_early_data_size = 0;
        config.send_tls13_tickets = 0;
        config.alpn_protocols = vec![ipc::PROTOCOL.as_bytes().to_vec()];
        let attempt = async {
            let tls = TlsAcceptor::from(Arc::new(config))
                .accept(stream)
                .await
                .map_err(handshake_error)?;
            if tls.get_ref().1.alpn_protocol() != Some(ipc::PROTOCOL.as_bytes()) {
                return Err(Error::Authentication);
            }
            let authority = authorities
                .iter()
                .find(|authority| {
                    tls.get_ref().1.peer_certificates() == Some(&[authority.certificate()][..])
                })
                .ok_or(Error::Authentication)?
                .clone();
            guard(&authority, async {
                let mut stream = TlsStream::Server(tls);
                let binding = ChannelBinding {
                    origin: authority.peer().clone(),
                    destination: authority.local().clone(),
                    connection_id: crate::operations::random_hex(16)
                        .map_err(|_| Error::Identity)?,
                    minor: 0,
                };
                send(
                    &mut stream,
                    ChannelMessage::ChannelHello {
                        binding: binding.clone(),
                        supported_minor: ipc::CHANNEL_MINORS.to_vec(),
                        capabilities: ipc::CHANNEL_CAPABILITIES
                            .iter()
                            .map(|value| (*value).into())
                            .collect(),
                    },
                )
                .await?;
                let ChannelMessage::ChannelHello {
                    binding: received,
                    supported_minor,
                    capabilities,
                } = receive(&mut stream)
                    .await
                    .map_err(|_| Error::Incompatible)?
                else {
                    return Err(Error::Delegation);
                };
                let (minor, negotiated) = ipc::negotiate_channel(&supported_minor, &capabilities)
                    .ok_or(Error::Incompatible)?;
                if minor != binding.minor {
                    return Err(Error::Incompatible);
                }
                if received != binding {
                    return Err(Error::Delegation);
                }
                authority.check_binding(&binding, false)?;
                Ok(Self {
                    stream: Some(stream),
                    authority: authority.clone(),
                    binding,
                    outbound: false,
                    sequence: 0,
                    capabilities: negotiated,
                    request_capacity: pool.control_requests.clone(),
                    _permit: Some(permit),
                })
            })
            .await
        };
        tokio::time::timeout(Duration::from_secs(2), attempt)
            .await
            .map_err(|_| Error::Deadline)
            .and_then(|value| value)
    }

    pub fn capabilities(&self) -> &[String] {
        &self.capabilities
    }

    pub fn binding(&self) -> &ChannelBinding {
        &self.binding
    }
    pub fn authority(&self) -> &ChannelAuthority {
        &self.authority
    }
    pub fn close(&mut self) {
        self.authority.close();
        self.stream.take();
        self._permit.take();
    }

    pub async fn forward(
        &mut self,
        request: ForwardRequest,
        caller: &VerifiedCaller,
    ) -> Result<Message> {
        self.forward_observed(request, caller, |_| async { Ok(()) })
            .await
    }

    pub async fn forward_observed<F, Fut>(
        &mut self,
        request: ForwardRequest,
        caller: &VerifiedCaller,
        mut accepted: F,
    ) -> Result<Message>
    where
        F: FnMut(Message) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        self.forward_content(request, caller, &mut accepted, None)
            .await
    }

    pub async fn forward_upload_observed<F, Fut>(
        &mut self,
        request: ForwardRequest,
        caller: &VerifiedCaller,
        content: ipc::bulk::Content,
        source: &mut (dyn std::io::Read + Send),
        mut accepted: F,
    ) -> Result<Message>
    where
        F: FnMut(Message) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        if !self
            .capabilities
            .iter()
            .any(|capability| capability == "bulk-v1")
        {
            return Err(Error::Incompatible);
        }
        if request.invocation.command != airship_protocol::CommandId::InternalUpload
            || request.body.as_deref()
                != Some(
                    serde_json::to_string(&content)
                        .map_err(|_| Error::Codec)?
                        .as_str(),
                )
        {
            return Err(Error::Delegation);
        }
        content
            .validate(ipc::bulk::BINARY_LIMIT)
            .map_err(|_| Error::Codec)?;
        self.forward_content(request, caller, &mut accepted, Some((content, source)))
            .await
    }

    async fn forward_content<F, Fut>(
        &mut self,
        request: ForwardRequest,
        caller: &VerifiedCaller,
        accepted: &mut F,
        upload: Option<(ipc::bulk::Content, &mut (dyn std::io::Read + Send))>,
    ) -> Result<Message>
    where
        F: FnMut(Message) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        if !self.outbound {
            return Err(Error::Delegation);
        }
        self.authority.check_binding(&self.binding, true)?;
        let remaining = request.remaining;
        let sequence = self.sequence.checked_add(1).ok_or(Error::Replay)?;
        let delegated = prepare_request(&self.binding, sequence, request, caller)?;
        self.sequence = sequence;
        let expected_id = delegated.request_key.random.clone();
        let expected_command = delegated.invocation.command.wire();
        let expected_host = self.binding.destination.identity.host.clone();
        let result = tokio::time::timeout(
            remaining,
            guard(&self.authority, async {
                if let Some((content, source)) = upload {
                    let stream = self.stream.as_mut().ok_or(Error::Revoked)?;
                    send(stream, ChannelMessage::UploadRequest { request: Box::new(delegated), content: content.clone() }).await?;
                    if !matches!(receive(stream).await?, ChannelMessage::UploadReady { sequence: received } if received == sequence.to_string()) { return Err(Error::Delegation); }
                    send_binary(stream, &content, source).await?;
                } else {
                    send(self.stream.as_mut().ok_or(Error::Revoked)?, ChannelMessage::DelegatedRequest { request: Box::new(delegated) }).await?;
                }
                loop {
                match receive(self.stream.as_mut().ok_or(Error::Revoked)?).await? {
                    ChannelMessage::DelegatedReply { sequence: received, response }
                        if received == sequence.to_string() && matches!(response.as_ref(), Message::Accepted { id, .. } if id == &expected_id) => {
                            accepted(*response).await?;
                            continue;
                        }

                    ChannelMessage::DelegatedReply {
                        sequence: received,
                        response,
                    } if received == sequence.to_string()
                        && matches!(response.as_ref(), Message::Reply { id, exit, envelope, .. }
                            if id == &expected_id && envelope.command == expected_command && envelope.host == expected_host
                                && *exit == envelope.exit_code() && envelope.schema == airship_protocol::SCHEMA
                                && envelope.ok == envelope.error.is_none()) =>
                    {
                        return Ok(*response);
                    }
                    _ => return Err(Error::Delegation),
                }
                }
            }),
        )
        .await
        .map_err(|_| Error::OutcomeUnknown)
        .and_then(|value| value.map_err(|_| Error::OutcomeUnknown));
        match result {
            Ok(response) => {
                if self.authority.revalidate().is_err() {
                    self.close();
                    return Err(Error::OutcomeUnknown);
                }
                Ok(response)
            }
            Err(error) => {
                self.close();
                Err(error)
            }
        }
    }

    pub fn admit(&mut self, request: DelegatedRequest) -> Result<DelegatedCaller> {
        let result = self.admit_checked(request);
        if result.is_err() {
            self.close();
        }
        result
    }

    fn admit_checked(&mut self, request: DelegatedRequest) -> Result<DelegatedCaller> {
        if self.outbound {
            return Err(Error::Delegation);
        }
        self.authority.check_binding(&request.binding, false)?;
        if request.binding != self.binding {
            return Err(Error::Delegation);
        }
        if request.sequence != self.sequence.checked_add(1).ok_or(Error::Replay)? {
            return Err(Error::Replay);
        }
        self.sequence = request.sequence;
        if request.hop_count != 1
            || request.remaining_ms == 0
            || Duration::from_millis(request.remaining_ms) > response_limit(&request.invocation)?
        {
            return Err(Error::Delegation);
        }
        validate_scope(&request)?;
        if request.request_hash != request_hash(&request)? {
            return Err(Error::Delegation);
        }
        let admitted = DelegatedCaller {
            expires: Instant::now() + Duration::from_millis(request.remaining_ms),
            upload: None,
            _bulk: None,
            request,
            authority: self.authority.clone(),
        };
        crate::identity::verify_delegate(&admitted, &crate::identity::Restrictions::default())
            .map_err(|_| Error::Delegation)?;
        Ok(admitted)
    }

    pub async fn receive_request(&mut self) -> Result<DelegatedCaller> {
        self.authority.revalidate()?;
        let result = tokio::time::timeout(
            Duration::from_secs(30),
            guard(
                &self.authority,
                receive_charged(self.stream.as_mut().ok_or(Error::Revoked)?),
            ),
        )
        .await
        .map_err(|_| Error::Deadline)
        .and_then(|value| value);
        match result {
            Ok((ChannelMessage::UploadRequest { request, content }, charge)) => {
                content
                    .validate(ipc::bulk::BINARY_LIMIT)
                    .map_err(|_| Error::Codec)?;
                if request.invocation.command != airship_protocol::CommandId::InternalUpload
                    || request.body.as_deref()
                        != Some(
                            serde_json::to_string(&content)
                                .map_err(|_| Error::Codec)?
                                .as_str(),
                        )
                {
                    self.close();
                    return Err(Error::Delegation);
                }
                let mut caller = self.admit(*request)?;
                caller.upload = Some(content);
                caller._bulk = charge;
                Ok(caller)
            }
            Ok((ChannelMessage::DelegatedRequest { request }, charge)) => {
                let mut caller = self.admit(*request)?;
                caller._bulk = charge;
                Ok(caller)
            }
            Ok(_) => {
                self.close();
                Err(Error::Delegation)
            }
            Err(error) => {
                self.close();
                Err(error)
            }
        }
    }

    pub async fn receive_upload(
        &mut self,
        admitted: &DelegatedCaller,
        sink: &mut (impl std::io::Write + Send),
    ) -> Result<()> {
        let content = admitted.upload.as_ref().ok_or(Error::Delegation)?;
        if admitted.request.binding != self.binding || admitted.expires <= Instant::now() {
            return Err(Error::Delegation);
        }
        let _transfer = ipc::bulk::Transfer::new().map_err(|_| Error::Capacity)?;
        let mut verifier = ipc::bulk::Verifier::new(content.clone(), ipc::bulk::BINARY_LIMIT)
            .map_err(|_| Error::Codec)?;
        let result = tokio::time::timeout(
            admitted.expires.saturating_duration_since(Instant::now()),
            guard(&self.authority, async {
                let stream = self.stream.as_mut().ok_or(Error::Revoked)?;
                send(
                    stream,
                    ChannelMessage::UploadReady {
                        sequence: admitted.request.sequence.to_string(),
                    },
                )
                .await?;
                loop {
                    let ChannelMessage::Bulk { frame } = receive_frame(stream).await? else {
                        return Err(Error::Codec);
                    };
                    if frame == ipc::bulk::Frame::End {
                        return verifier.finish().map_err(|_| Error::Codec);
                    }
                    verifier.push(frame, sink).map_err(|_| Error::Codec)?;
                    tokio::task::yield_now().await;
                }
            }),
        )
        .await
        .map_err(|_| Error::Deadline)
        .and_then(|result| result);
        if result.is_err() {
            self.close();
        }
        result
    }

    pub async fn respond(&mut self, admitted: &DelegatedCaller, response: Message) -> Result<()> {
        self.authority.revalidate()?;
        if admitted.request.binding != self.binding
            || admitted.expires <= Instant::now()
            || !matches!(response, Message::Reply { .. } | Message::Accepted { .. })
        {
            return Err(Error::Delegation);
        }
        let result = tokio::time::timeout(
            admitted.expires.saturating_duration_since(Instant::now()),
            guard(
                &self.authority,
                send(
                    self.stream.as_mut().ok_or(Error::Revoked)?,
                    ChannelMessage::DelegatedReply {
                        sequence: admitted.request.sequence.to_string(),
                        response: Box::new(response),
                    },
                ),
            ),
        )
        .await
        .map_err(|_| Error::Deadline)
        .and_then(|value| value);
        if result.is_err() {
            self.close();
        }
        result
    }
}

fn response_limit(invocation: &ipc::Invocation) -> Result<Duration> {
    crate::moves::response_timeout(invocation.command, &invocation.arguments)
        .map(|timeout| timeout.unwrap_or(Duration::from_secs(30)))
        .map_err(|_| Error::Deadline)
}

fn prepare_request(
    binding: &ChannelBinding,
    sequence: u64,
    request: ForwardRequest,
    caller: &VerifiedCaller,
) -> Result<DelegatedRequest> {
    let remaining_ms = u64::try_from(request.remaining.as_millis()).map_err(|_| Error::Deadline)?;
    if remaining_ms == 0 || request.remaining > response_limit(&request.invocation)? {
        return Err(Error::Deadline);
    }
    let caller = if matches!(
        caller.verification_evidence(),
        crate::identity::VerificationEvidence::Delegated(_)
    ) {
        super::doctor_scope::forward_binding(caller, binding, &request)?
    } else {
        caller
            .delegation_binding(&binding.origin.identity.host, request.policy_revision)
            .map_err(|_| Error::Delegation)?
    };
    let mut delegated = DelegatedRequest {
        binding: binding.clone(),
        sequence,
        scope: request.scope,
        remaining_ms,
        hop_count: 1,
        caller,
        request_key: request.request_key,
        invocation: request.invocation,
        body: request.body,
        request_hash: String::new(),
    };
    validate_scope(&delegated)?;
    delegated.request_hash = request_hash(&delegated)?;
    ipc::bulk::Plan::new(
        serde_json::to_value(ChannelRecord::new(ChannelMessage::DelegatedRequest {
            request: Box::new(delegated.clone()),
        }))
        .map_err(|_| Error::Codec)?,
    )
    .map_err(|_| Error::Codec)?;
    Ok(delegated)
}

fn validate_scope(request: &DelegatedRequest) -> Result<()> {
    if matches!(
        request.caller.principal,
        ipc::DelegatedPrincipal::DoctorProbe { .. }
    ) {
        super::doctor_scope::admit(request)?;
    }
    if super::move_scope::is_host_operation(request.invocation.command) {
        super::move_scope::admit(request)?;
    }
    if request.scope.host != request.binding.destination.identity.host
        || request
            .scope
            .unit
            .as_ref()
            .is_some_and(|unit| unit.is_empty())
    {
        return Err(Error::Delegation);
    }
    if request
        .invocation
        .options
        .get("host")
        .is_some_and(|host| host.as_str() != Some(request.scope.host.as_str()))
    {
        return Err(Error::Delegation);
    }
    Ok(())
}

pub fn request_hash(request: &DelegatedRequest) -> Result<String> {
    if request
        .body
        .as_ref()
        .is_some_and(|body| body.len() > ipc::bulk::TEXT_LIMIT)
    {
        return Err(Error::Codec);
    }
    let payload = (
        1u8,
        &request.binding.origin.identity,
        &request.binding.destination.identity,
        &request.scope,
        &request.caller.principal,
        &request.caller.restrictions,
        request.caller.policy_revision,
        &request.invocation,
    );
    let bytes = match &request.body {
        Some(body)
            if matches!(
                request.invocation.command,
                airship_protocol::CommandId::ProvidersAdd
                    | airship_protocol::CommandId::ProvidersKey
            ) =>
        {
            super::provider_input::decode(&request.invocation, Some(body))?;
            serde_json::to_vec(&(3u8, &payload, "secret_input"))
        }
        Some(body) => serde_json::to_vec(&(2u8, &payload, body)),
        None => serde_json::to_vec(&payload),
    }
    .map_err(|_| Error::Codec)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| Error::Codec)?;
    let bytes = match ipc::bulk::Plan::new(value).map_err(|_| Error::Codec)? {
        Some(plan) => serde_json::to_vec(&(4u8, plan.begin)).map_err(|_| Error::Codec)?,
        None => bytes,
    };
    Ok(Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn handshake_error(error: std::io::Error) -> Error {
    match error
        .get_ref()
        .and_then(|error| error.downcast_ref::<rustls::Error>())
    {
        Some(
            rustls::Error::NoApplicationProtocol
            | rustls::Error::AlertReceived(rustls::AlertDescription::NoApplicationProtocol),
        ) => Error::Incompatible,
        _ => Error::Authentication,
    }
}

async fn receive_frame(stream: &mut (impl AsyncRead + Unpin)) -> Result<ChannelMessage> {
    let length = stream.read_u32().await? as usize;
    if length == 0 || length > ipc::MAX_FRAME_LEN {
        return Err(Error::Codec);
    }
    let mut payload = vec![0; length];
    stream.read_exact(&mut payload).await?;
    ipc::decode_authenticated_payload(&payload)
        .map(|record| record.message)
        .map_err(|_| Error::Codec)
}

async fn receive(stream: &mut (impl AsyncRead + Unpin)) -> Result<ChannelMessage> {
    receive_charged(stream).await.map(|(message, _)| message)
}

async fn receive_charged(
    stream: &mut (impl AsyncRead + Unpin),
) -> Result<(ChannelMessage, Option<ipc::bulk::Reservation>)> {
    let message = receive_frame(stream).await?;
    let ChannelMessage::Bulk { frame } = message else {
        return Ok((message, None));
    };
    let mut assembly = ipc::bulk::Assembly::new(frame).map_err(|_| Error::Capacity)?;
    loop {
        let ChannelMessage::Bulk { frame } = receive_frame(stream).await? else {
            return Err(Error::Codec);
        };
        if frame == ipc::bulk::Frame::End {
            let (value, reservation) = assembly.finish().map_err(|_| Error::Codec)?;
            let message = ipc::decode_authenticated_value(value)
                .map_err(|_| Error::Codec)?
                .message;
            if matches!(message, ChannelMessage::Bulk { .. }) {
                return Err(Error::Codec);
            }
            return Ok((message, Some(reservation)));
        }
        assembly.push(frame).map_err(|_| Error::Codec)?;
    }
}

async fn send_frame(stream: &mut (impl AsyncWrite + Unpin), message: ChannelMessage) -> Result<()> {
    let bytes =
        ipc::encode_authenticated(&ChannelRecord::new(message)).map_err(|_| Error::Codec)?;
    stream.write_all(&bytes).await?;
    stream.flush().await?;
    Ok(())
}

async fn send(stream: &mut (impl AsyncWrite + Unpin), message: ChannelMessage) -> Result<()> {
    let value =
        serde_json::to_value(ChannelRecord::new(message.clone())).map_err(|_| Error::Codec)?;
    let Some(plan) = ipc::bulk::Plan::new(value).map_err(|_| Error::Codec)? else {
        return send_frame(stream, message).await;
    };
    let _transfer = ipc::bulk::Transfer::new().map_err(|_| Error::Capacity)?;
    let ipc::bulk::Frame::Begin { contents, .. } = &plan.begin else {
        return Err(Error::Codec);
    };
    let contents = contents.clone();
    send_frame(stream, ChannelMessage::Bulk { frame: plan.begin }).await?;
    for (body, reference) in plan.bodies.iter().zip(contents) {
        for (index, bytes) in body.chunks(ipc::bulk::CHUNK_LEN).enumerate() {
            send_frame(
                stream,
                ChannelMessage::Bulk {
                    frame: ipc::bulk::Frame::chunk(
                        &reference.content,
                        (index * ipc::bulk::CHUNK_LEN) as u64,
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
        ChannelMessage::Bulk {
            frame: ipc::bulk::Frame::End,
        },
    )
    .await
}

async fn send_binary(
    stream: &mut (impl AsyncWrite + Unpin),
    content: &ipc::bulk::Content,
    source: &mut (dyn std::io::Read + Send),
) -> Result<()> {
    let _transfer = ipc::bulk::Transfer::new().map_err(|_| Error::Capacity)?;
    let mut verifier = ipc::bulk::Verifier::new(content.clone(), ipc::bulk::BINARY_LIMIT)
        .map_err(|_| Error::Codec)?;
    let mut buffer = vec![0; ipc::bulk::CHUNK_LEN];
    let mut offset = 0u64;
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let frame = ipc::bulk::Frame::chunk(content, offset, &buffer[..count]);
        verifier
            .push(frame.clone(), &mut std::io::sink())
            .map_err(|_| Error::Codec)?;
        send_frame(stream, ChannelMessage::Bulk { frame }).await?;
        offset += count as u64;
        tokio::task::yield_now().await;
    }
    verifier.finish().map_err(|_| Error::Codec)?;
    send_frame(
        stream,
        ChannelMessage::Bulk {
            frame: ipc::bulk::Frame::End,
        },
    )
    .await
}

async fn guard<T>(
    authority: &ChannelAuthority,
    future: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    authority.revalidate()?;
    let mut cancelled = std::pin::pin!(authority.cancelled());
    let mut future = std::pin::pin!(future);
    std::future::poll_fn(|cx| {
        if cancelled.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(Err(Error::Revoked));
        }
        future.as_mut().poll(cx)
    })
    .await
}
