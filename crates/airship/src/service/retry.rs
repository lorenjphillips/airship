use super::{Service, error, storage_error};
use airship_engine::storage::{self, DbReply, DbRequest, Status};
use airship_protocol::public::ErrorRecord;
use std::time::Duration;

const FIRST_WAIT: Duration = Duration::from_millis(5);
const LONGEST_WAIT: Duration = Duration::from_millis(200);

pub(super) struct Delay {
    first: Duration,
    next: Duration,
    cap: Duration,
}

impl Delay {
    pub(super) fn new(first: Duration, cap: Duration) -> Self {
        Self {
            first,
            next: first,
            cap: cap.max(first),
        }
    }

    pub(super) fn next(&mut self) -> Duration {
        let wait = self.next;
        self.next = (wait * 2).min(self.cap);
        wait
    }

    pub(super) fn reset(&mut self) {
        self.next = self.first;
    }
}

pub(super) struct Backoff {
    wait: Delay,
    remaining: u32,
    revisions: bool,
}

impl Backoff {
    pub(super) fn mutation() -> Self {
        Self {
            wait: Delay::new(FIRST_WAIT, LONGEST_WAIT),
            remaining: 23,
            revisions: true,
        }
    }

    pub(super) fn writer() -> Self {
        Self {
            wait: Delay::new(FIRST_WAIT, LONGEST_WAIT),
            remaining: 7,
            revisions: false,
        }
    }

    fn read() -> Self {
        Self {
            revisions: true,
            ..Self::writer()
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
        tokio::time::sleep(self.wait.next()).await;
        true
    }
}

pub(super) async fn settled<T, F: Future<Output = storage::Result<T>>>(
    mut read: impl FnMut() -> F,
) -> storage::Result<T> {
    let mut backoff = Backoff::read();
    loop {
        match read().await {
            Err(failure @ storage::Error::RevisionChanged) => {
                if !backoff.again(&failure).await {
                    return Err(failure);
                }
            }
            result => return result,
        }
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

    #[tokio::test(start_paused = true)]
    async fn reads_repeat_only_for_a_changed_revision_and_stop_at_the_writer_bound() {
        let attempts = std::cell::Cell::new(0);
        let read = |conflicts: u32, last: fn() -> storage::Result<u32>| {
            attempts.set(0);
            let attempts = &attempts;
            settled(move || {
                attempts.set(attempts.get() + 1);
                let settled = attempts.get() > conflicts;
                async move {
                    if settled {
                        last()
                    } else {
                        Err(storage::Error::RevisionChanged)
                    }
                }
            })
        };
        assert!(matches!(read(3, || Ok(7)).await, Ok(7)));
        assert_eq!(attempts.get(), 4);
        let busy = read(0, || Err(storage::Error::StoreBusy)).await;
        assert!(matches!(busy, Err(storage::Error::StoreBusy)));
        assert_eq!(attempts.get(), 1);
        let endless = read(u32::MAX, || Ok(7)).await;
        assert!(matches!(endless, Err(storage::Error::RevisionChanged)));
        assert_eq!(attempts.get(), 8);
    }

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
