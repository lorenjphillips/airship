use super::*;

#[derive(Clone)]
pub struct ChannelPool {
    channels: Arc<Semaphore>,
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
        Self {
            channels: Arc::new(Semaphore::new(8)),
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
