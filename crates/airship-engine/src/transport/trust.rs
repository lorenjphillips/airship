use super::{
    Error, Result,
    identity::{ServiceIdentity, verify_certificate},
};
use airship_protocol::ipc::{ChannelBinding, Endpoint, HostHome};
use rustls::pki_types::CertificateDer;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Enrollment {
    pub endpoint: Endpoint,
    pub certificate: Vec<u8>,
}

impl Enrollment {
    pub fn validate(&self) -> Result<()> {
        verify_certificate(
            &CertificateDer::from(self.certificate.clone()),
            &self.endpoint.identity,
        )
    }
}

struct State {
    revision: u64,
    local: Endpoint,
    local_certificate: Vec<u8>,
    peers: BTreeMap<HostHome, Enrollment>,
}

#[derive(Clone)]
pub struct TrustStore(Arc<RwLock<State>>, Arc<tokio::sync::Notify>);

impl TrustStore {
    pub fn new(identity: &ServiceIdentity) -> Self {
        Self(
            Arc::new(RwLock::new(State {
                revision: 0,
                local: identity.endpoint().clone(),
                local_certificate: identity.certificate(),
                peers: BTreeMap::new(),
            })),
            Arc::new(tokio::sync::Notify::new()),
        )
    }

    pub fn enroll(&self, enrollment: Enrollment) -> Result<()> {
        if enrollment.certificate.is_empty() || enrollment.certificate.len() > 65536 {
            return Err(Error::Authentication);
        }
        verify_certificate(
            &CertificateDer::from(enrollment.certificate.clone()),
            &enrollment.endpoint.identity,
        )?;
        if enrollment.endpoint.generation.is_empty() {
            return Err(Error::Delegation);
        }
        let mut state = self.0.write().map_err(|_| Error::Revoked)?;
        state.revision = state.revision.checked_add(1).ok_or(Error::Revoked)?;
        state
            .peers
            .insert(enrollment.endpoint.identity.clone(), enrollment);
        self.1.notify_waiters();
        Ok(())
    }

    pub(crate) fn restore(&self, enrollment: Enrollment) -> Result<()> {
        if enrollment.certificate.is_empty()
            || enrollment.certificate.len() > 65536
            || enrollment.endpoint.generation.is_empty()
        {
            return Err(Error::Authentication);
        }
        super::server_name(&enrollment.endpoint.identity)?;
        super::identity::roots(&CertificateDer::from(enrollment.certificate.clone()))?;
        let mut state = self.0.write().map_err(|_| Error::Revoked)?;
        state.revision = state.revision.checked_add(1).ok_or(Error::Revoked)?;
        state
            .peers
            .insert(enrollment.endpoint.identity.clone(), enrollment);
        self.1.notify_waiters();
        Ok(())
    }

    pub(crate) fn transition<T>(
        &self,
        peer: &HostHome,
        enrollment: Option<Enrollment>,
        persist: impl FnOnce() -> crate::storage::Result<T>,
    ) -> crate::storage::Result<T> {
        if let Some(document) = &enrollment {
            if &document.endpoint.identity != peer
                || document.endpoint.generation.is_empty()
                || document.certificate.len() > 65536
            {
                return Err(crate::storage::Error::InvalidRequest("peer enrollment"));
            }
            verify_certificate(&CertificateDer::from(document.certificate.clone()), peer)
                .map_err(|_| crate::storage::Error::Refused)?;
        }
        let mut state = self.0.write().map_err(|_| crate::storage::Error::Closed)?;
        let revision = state
            .revision
            .checked_add(1)
            .ok_or(crate::storage::Error::Closed)?;
        let result = match persist() {
            Ok(result) => result,
            Err(failure) => {
                state.peers.remove(peer);
                state.revision = revision;
                self.1.notify_waiters();
                return Err(failure);
            }
        };
        if let Some(document) = enrollment {
            state.peers.insert(peer.clone(), document);
        } else {
            state.peers.remove(peer);
        }
        state.revision = revision;
        self.1.notify_waiters();
        Ok(result)
    }

    pub(crate) fn transition_generation(
        &self,
        persist: impl FnOnce() -> crate::storage::Result<String>,
    ) -> crate::storage::Result<String> {
        let mut state = self.0.write().map_err(|_| crate::storage::Error::Closed)?;
        let revision = state
            .revision
            .checked_add(1)
            .ok_or(crate::storage::Error::Closed)?;
        let result = persist();
        if let Ok(generation) = &result {
            state.local.generation = generation.clone();
        }
        state.revision = revision;
        self.1.notify_waiters();
        result
    }

    pub fn enrollment(&self, host: &str) -> Result<Enrollment> {
        let state = self.0.read().map_err(|_| Error::Revoked)?;
        let mut peers = state
            .peers
            .values()
            .filter(|peer| peer.endpoint.identity.host == host);
        let peer = peers.next().ok_or(Error::Authentication)?.clone();
        if peers.next().is_some() {
            return Err(Error::Authentication);
        }
        Ok(peer)
    }

    pub fn revoke(&self, peer: &HostHome) -> Result<()> {
        let mut state = self.0.write().map_err(|_| Error::Revoked)?;
        state.revision = state.revision.checked_add(1).ok_or(Error::Revoked)?;
        state.peers.remove(peer);
        self.1.notify_waiters();
        Ok(())
    }

    pub fn rotate_identity(&self, identity: &ServiceIdentity) -> Result<()> {
        verify_certificate(&identity.certificate, &identity.endpoint().identity)?;
        let mut state = self.0.write().map_err(|_| Error::Revoked)?;
        if state.local.identity != identity.endpoint().identity {
            return Err(Error::Identity);
        }
        state.revision = state.revision.checked_add(1).ok_or(Error::Revoked)?;
        state.local = identity.endpoint().clone();
        state.local_certificate = identity.certificate();
        self.1.notify_waiters();
        Ok(())
    }

    pub fn set_generation(&self, generation: String) -> Result<()> {
        if generation.is_empty() {
            return Err(Error::Generation);
        }
        let mut state = self.0.write().map_err(|_| Error::Revoked)?;
        state.revision = state.revision.checked_add(1).ok_or(Error::Revoked)?;
        state.local.generation = generation;
        self.1.notify_waiters();
        Ok(())
    }

    pub(crate) fn revision(&self) -> Result<u64> {
        Ok(self.0.read().map_err(|_| Error::Revoked)?.revision)
    }

    pub(crate) fn peers(&self) -> Result<Vec<HostHome>> {
        Ok(self
            .0
            .read()
            .map_err(|_| Error::Revoked)?
            .peers
            .keys()
            .cloned()
            .collect())
    }

    pub(crate) fn lease(
        &self,
        identity: &ServiceIdentity,
        peer: &HostHome,
    ) -> Result<ChannelAuthority> {
        let state = self.0.read().map_err(|_| Error::Revoked)?;
        if state.local != *identity.endpoint() || state.local_certificate != identity.certificate()
        {
            return Err(Error::Generation);
        }
        let enrollment = state.peers.get(peer).ok_or(Error::Authentication)?.clone();
        let cert = CertificateDer::from(enrollment.certificate.clone());
        verify_certificate(&cert, peer)?;
        Ok(ChannelAuthority(Arc::new(Authority {
            store: self.clone(),
            revision: state.revision,
            local: state.local.clone(),
            local_certificate: state.local_certificate.clone(),
            peer: enrollment,
            live: AtomicBool::new(true),
        })))
    }
}

struct Authority {
    store: TrustStore,
    revision: u64,
    local: Endpoint,
    local_certificate: Vec<u8>,
    peer: Enrollment,
    live: AtomicBool,
}

#[derive(Clone)]
pub struct ChannelAuthority(Arc<Authority>);

impl std::fmt::Debug for ChannelAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelAuthority")
            .field("local", &self.0.local)
            .field("peer", &self.0.peer.endpoint)
            .finish()
    }
}

impl ChannelAuthority {
    pub fn revalidate(&self) -> Result<()> {
        let state = self.0.store.0.read().map_err(|_| Error::Revoked)?;
        if !self.0.live.load(Ordering::Acquire)
            || state.revision != self.0.revision
            || state.local != self.0.local
        {
            return Err(Error::Revoked);
        }
        let peer = state
            .peers
            .get(&self.0.peer.endpoint.identity)
            .ok_or(Error::Revoked)?;
        if peer.endpoint != self.0.peer.endpoint || peer.certificate != self.0.peer.certificate {
            return Err(Error::Revoked);
        }
        verify_certificate(
            &CertificateDer::from(self.0.local_certificate.clone()),
            &self.0.local.identity,
        )?;
        verify_certificate(
            &CertificateDer::from(peer.certificate.clone()),
            &peer.endpoint.identity,
        )
    }
    pub(crate) async fn cancelled(&self) {
        loop {
            let mut changed = std::pin::pin!(self.0.store.1.notified());
            changed.as_mut().enable();
            if self.revalidate().is_err() {
                return;
            }
            changed.await;
        }
    }

    pub fn close(&self) {
        self.0.live.store(false, Ordering::Release);
        self.0.store.1.notify_waiters();
    }
    pub(crate) fn local(&self) -> &Endpoint {
        &self.0.local
    }
    pub(crate) fn peer(&self) -> &Endpoint {
        &self.0.peer.endpoint
    }
    pub(crate) fn certificate(&self) -> CertificateDer<'static> {
        CertificateDer::from(self.0.peer.certificate.clone())
    }
    pub(crate) fn check_binding(&self, binding: &ChannelBinding, outbound: bool) -> Result<()> {
        self.revalidate()?;
        let (origin, destination) = if outbound {
            (&binding.origin, &binding.destination)
        } else {
            (&binding.destination, &binding.origin)
        };
        if origin.identity != self.local().identity || destination.identity != self.peer().identity
        {
            return Err(Error::Delegation);
        }
        if origin.generation != self.local().generation
            || destination.generation != self.peer().generation
        {
            return Err(Error::Generation);
        }
        if binding.minor != 0
            || binding.connection_id.len() != 32
            || !binding
                .connection_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::Delegation);
        }
        Ok(())
    }
}
