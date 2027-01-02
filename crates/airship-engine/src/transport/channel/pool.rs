use super::*;

#[derive(Clone)]
pub struct ChannelPool {
    channels: Arc<Semaphore>,
    inbound: Arc<StdMutex<Vec<Inbound>>>,
    session: Option<[u8; 16]>,
    pub(crate) peers: Arc<crate::transport::ssh::PeerBridges>,
    pub(super) control_requests: Arc<Semaphore>,
    pub(super) bulk_requests: Arc<Semaphore>,
    pub(super) bulk_waiters: Arc<Semaphore>,
}

impl Default for ChannelPool {
    fn default() -> Self {
        Self::new()
    }
}
impl ChannelPool {
    pub fn new() -> Self {
        let mut id = [0; 16];
        Self {
            channels: Arc::new(Semaphore::new(8)),
            inbound: Arc::default(),
            session: getrandom::fill(&mut id).ok().map(|()| id),
            peers: Arc::default(),
            control_requests: Arc::new(Semaphore::new(32)),
            bulk_requests: Arc::new(Semaphore::new(2)),
            bulk_waiters: Arc::new(Semaphore::new(16)),
        }
    }
    pub(super) fn reserve(&self) -> Result<OwnedSemaphorePermit> {
        self.channels
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Capacity)
    }
}

struct Inbound {
    authority: ChannelAuthority,
    id: String,
    session: Option<ChannelSession>,
    permit: OwnedSemaphorePermit,
}

pub(super) struct InboundLease {
    entries: Arc<StdMutex<Vec<Inbound>>>,
    id: String,
}

impl Drop for InboundLease {
    fn drop(&mut self) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.retain(|entry| entry.id != self.id);
        }
    }
}

impl ChannelPool {
    pub(super) fn session(
        &self,
        capabilities: &[String],
        purpose: ChannelPurpose,
    ) -> Result<Option<ChannelSession>> {
        if !probes(capabilities) {
            return Ok(None);
        }
        Ok(Some(ChannelSession {
            id: self.session.ok_or(Error::Identity)?,
            purpose,
        }))
    }

    fn register(
        &self,
        authority: &ChannelAuthority,
        binding: &ChannelBinding,
        session: Option<ChannelSession>,
    ) -> Result<InboundLease> {
        let mut entries = self.inbound.lock().map_err(|_| Error::Revoked)?;
        authority.check_binding(binding, false)?;
        let mut permit = None;
        for old in entries.extract_if(.., |old| {
            old.authority.peer() == authority.peer()
                && !matches!((old.session, session), (Some(a), Some(b)) if a.id == b.id && a.purpose != b.purpose)
        }) {
            old.authority.close();
            permit = Some(old.permit);
        }
        let permit = match permit {
            Some(permit) => permit,
            None => self.reserve()?,
        };
        let lease = InboundLease {
            entries: self.inbound.clone(),
            id: binding.connection_id.clone(),
        };
        entries.push(Inbound {
            authority: authority.clone(),
            id: lease.id.clone(),
            session,
            permit,
        });
        Ok(lease)
    }

    pub(super) async fn admit(
        &self,
        authority: &ChannelAuthority,
        binding: &ChannelBinding,
        capabilities: &[String],
        session: Option<ChannelSession>,
        stream: &mut (impl AsyncWrite + Unpin),
    ) -> Result<InboundLease> {
        if probes(capabilities) != session.is_some() {
            return Err(Error::Delegation);
        }
        let result = self.register(authority, binding, session);
        if session.is_some() {
            match &result {
                Ok(_) => send_frame(stream, ChannelMessage::ChannelReady).await?,
                Err(Error::Capacity) => send_frame(stream, ChannelMessage::ChannelCapacity).await?,
                Err(_) => (),
            }
        }
        result
    }
}
