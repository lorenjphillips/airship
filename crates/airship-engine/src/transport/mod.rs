mod channel;
pub mod doctor_scope;
mod identity;
pub mod inventory;
pub mod move_scope;
pub mod provider_input;
pub mod rename;
mod retry;
pub mod ssh;
mod trust;

pub use channel::{
    AuthenticatedChannel, ChannelPool, ChannelRequests, ChannelResponder, DelegatedCaller,
    ForwardRequest, MultiplexedChannel, ReservedPoll, request_hash,
};
pub use identity::{ServiceIdentity, server_name};
pub use trust::{ChannelAuthority, Enrollment, TrustStore};

use std::{fmt, io, time::Duration};
use tokio::sync::{Semaphore, SemaphorePermit};

const BULK_ADMISSION_LIMIT: Duration = Duration::from_secs(30);

pub async fn bulk_slot()
-> std::result::Result<SemaphorePermit<'static>, airship_protocol::ipc::bulk::Error> {
    use airship_protocol::ipc::bulk::Error::TransferCapacity;
    static ACTIVE: Semaphore = Semaphore::const_new(2);
    static WAITING: Semaphore = Semaphore::const_new(16);
    let _waiting = WAITING.try_acquire().map_err(|_| TransferCapacity)?;
    tokio::time::timeout(BULK_ADMISSION_LIMIT, ACTIVE.acquire())
        .await
        .map_err(|_| TransferCapacity)?
        .map_err(|_| TransferCapacity)
}

#[derive(Debug)]
pub enum Error {
    Authentication,
    HandshakeClosed,
    Certificate,
    Refused,
    Incompatible,
    Delegation,
    Generation,
    Replay,
    Revoked,
    Deadline,
    Capacity,
    Identity,
    OutcomeUnknown,
    Unreachable(String),
    Io(io::Error),
    Codec,
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Generation => "idempotency_conflict",
            Self::OutcomeUnknown => "operation_outcome_unknown",
            Self::Capacity => "queue_full",
            Self::Unreachable(_) | Self::HandshakeClosed => "unreachable",
            Self::Identity | Self::Io(_) => "internal",
            _ => "delegation_invalid",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Incompatible => {
                "incompatible service bridge version or required capabilities; upgrade peer service"
            }
            Self::HandshakeClosed => "service peer closed the stream during the handshake. The peer may have no free channel slot",
            Self::Authentication => "service peer authentication failed",
            Self::Certificate => "service peer certificate was refused",
            Self::Refused => "service peer refused this host's certificate",
            Self::Delegation => "delegation binding is invalid",
            Self::Generation => "delegation database generation changed",
            Self::Replay => "delegation sequence was replayed or reordered",
            Self::Revoked => "service channel authority expired or was revoked",
            Self::Deadline => "service channel deadline exceeded",
            Self::Capacity => "service channel capacity exhausted",
            Self::Identity => "service identity is unavailable or invalid",
            Self::OutcomeUnknown => "delegated request outcome is unknown",
            Self::Unreachable(detail) => return write!(f, "host unreachable: {detail}"),
            Self::Io(_) => "service transport IO failure",
            Self::Codec => "invalid authenticated service frame",
        })
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}
pub type Result<T> = std::result::Result<T, Error>;
