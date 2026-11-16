use super::{Service, error, storage_error};
use airship_engine::storage::{self, DbReply, DbRequest, Status};
use airship_protocol::public::ErrorRecord;
use std::time::Duration;

const FIRST_WAIT: Duration = Duration::from_millis(5);
const LONGEST_WAIT: Duration = Duration::from_millis(200);

pub(super) struct Backoff {
    wait: Duration,
    remaining: u32,
    revisions: bool,
}

impl Backoff {
    pub(super) fn mutation() -> Self {
        Self {
            wait: FIRST_WAIT,
            remaining: 23,
            revisions: true,
        }
    }

    pub(super) fn writer() -> Self {
        Self {
            wait: FIRST_WAIT,
            remaining: 7,
            revisions: false,
        }
    }

    fn admits(&mut self, failure: &storage::Error) -> bool {
        let transient = match failure {
            storage::Error::StoreBusy => true,
            storage::Error::RevisionChanged => self.revisions,
            _ => false,
        };
        if !transient || self.remaining == 0 {
            return false;
        }
        self.remaining -= 1;
        true
    }

    pub(super) async fn again(&mut self, failure: &storage::Error) -> bool {
        if !self.admits(failure) {
            return false;
        }
        tokio::time::sleep(self.wait).await;
        self.wait = (self.wait * 2).min(LONGEST_WAIT);
        true
    }
}

impl Service {
    pub(super) async fn read_status(&self) -> Result<Status, ErrorRecord> {
        let mut backoff = Backoff::writer();
        loop {
            match self.writer.submit(DbRequest::ReadStatus).await {
                Ok(DbReply::Status(status)) => return Ok(status),
                Ok(_) => return Err(error("internal", "unexpected status reply")),
                Err(failure) => {
                    if !backoff.again(&failure).await {
                        return Err(storage_error(failure));
                    }
                }
            }
        }
    }
}

pub(super) fn conflict(failure: storage::Error) -> ErrorRecord {
    if matches!(failure, storage::Error::RevisionChanged) {
        return error(
            "busy",
            "the unit kept changing while the request was applied; retry once it settles",
        );
    }
    storage_error(failure)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_transient_store_conflicts_are_retried_and_only_a_bounded_number_of_times() {
        let mut mutation = Backoff::mutation();
        assert!(!mutation.admits(&storage::Error::NotFound));
        assert!(mutation.admits(&storage::Error::StoreBusy));
        let mut retried = 1;
        while mutation.admits(&storage::Error::RevisionChanged) {
            retried += 1;
        }
        assert_eq!(retried, 23);
        assert!(!mutation.admits(&storage::Error::StoreBusy));
        let mut writer = Backoff::writer();
        assert!(!writer.admits(&storage::Error::RevisionChanged));
        assert!(writer.admits(&storage::Error::StoreBusy));
        assert_eq!(conflict(storage::Error::RevisionChanged).code, "busy");
        assert_eq!(conflict(storage::Error::StoreBusy).code, "store_busy");
    }
}
