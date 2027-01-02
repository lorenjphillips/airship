use super::Error;
use std::time::Duration;
use tokio::time::Instant;

const TIMEOUT_RETRIES: u32 = 3;
const HOLD: Duration = Duration::from_secs(300);
const NETWORK_RETRIES: u32 = 40;
const NETWORK_SLOW: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Network,
    Timeout,
    Certificate,
    Refused,
    Dropped,
}

impl Failure {
    pub(super) fn of(failure: &Error, diagnostic: &str, answered: bool) -> Self {
        if matches!(failure, Error::Certificate)
            || diagnostic.contains("Host key verification failed")
        {
            Self::Certificate
        } else if matches!(failure, Error::Refused) {
            Self::Refused
        } else if ["connect to host", "Could not resolve hostname"]
            .iter()
            .any(|phrase| diagnostic.contains(phrase))
            || matches!(failure, Error::Deadline) && !answered
        {
            Self::Network
        } else if matches!(failure, Error::Deadline) {
            Self::Timeout
        } else {
            Self::Dropped
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hold {
    Wait(Duration),
    Trust,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Retry {
    network: u32,
    timeouts: u32,
    dropped: u32,
    next: Option<Instant>,
    refused: Option<u64>,
    held: bool,
}

impl Retry {
    pub(super) fn failed(&mut self, failure: Failure, trust: u64, now: Instant) {
        self.held = false;
        let delay = match failure {
            Failure::Certificate => {
                self.refused = Some(trust);
                return;
            }
            Failure::Refused => {
                self.held = true;
                HOLD
            }
            Failure::Network if self.network >= NETWORK_RETRIES => NETWORK_SLOW,
            Failure::Network => stepped(&mut self.network),
            Failure::Timeout if self.timeouts >= TIMEOUT_RETRIES => {
                self.timeouts = 0;
                self.held = true;
                HOLD
            }
            Failure::Timeout => stepped(&mut self.timeouts),
            Failure::Dropped => stepped(&mut self.dropped),
        };
        self.next = Some(now + delay);
    }

    pub(super) fn dropped_early(&mut self, now: Instant) -> bool {
        if self.dropped == 0 {
            self.dropped = 1;
            return false;
        }
        self.failed(Failure::Dropped, 0, now);
        true
    }

    pub(super) fn connected(&mut self) {
        self.next = None;
        self.refused = None;
        self.held = false;
    }

    pub(super) fn wake(&mut self) {
        *self = Self {
            refused: self.refused,
            ..Self::default()
        };
    }

    pub(super) fn release(&mut self) {
        if self.held {
            self.next = None;
            self.held = false;
        }
        self.refused = None;
    }

    pub(super) fn hold(&self, trust: u64, now: Instant) -> Option<Hold> {
        if self.refused == Some(trust) {
            return Some(Hold::Trust);
        }
        let remaining = self.next?.saturating_duration_since(now);
        (!remaining.is_zero()).then_some(Hold::Wait(remaining))
    }
}

fn stepped(failures: &mut u32) -> Duration {
    let mut random = [0; 8];
    let _ = getrandom::fill(&mut random);
    let jitter = Duration::from_millis(u64::from_le_bytes(random) % 251);
    let delay = Duration::from_secs(2u64.pow((*failures).min(4))) + jitter;
    *failures = failures.saturating_add(1);
    delay.min(Duration::from_secs(15))
}

pub(super) fn hello_error(error: Error) -> Error {
    match error {
        Error::Io(error) => handshake_error(&error),
        _ => Error::Incompatible,
    }
}

pub(super) fn handshake_error(error: &std::io::Error) -> Error {
    use rustls::AlertDescription as Alert;
    use std::io::ErrorKind;
    match error
        .get_ref()
        .and_then(|error| error.downcast_ref::<rustls::Error>())
    {
        Some(
            rustls::Error::NoApplicationProtocol
            | rustls::Error::AlertReceived(Alert::NoApplicationProtocol),
        ) => Error::Incompatible,
        Some(rustls::Error::AlertReceived(
            Alert::BadCertificate
            | Alert::UnsupportedCertificate
            | Alert::CertificateRevoked
            | Alert::CertificateExpired
            | Alert::CertificateUnknown
            | Alert::UnknownCA
            | Alert::DecryptError
            | Alert::CertificateRequired,
        )) => Error::Refused,
        Some(rustls::Error::InvalidCertificate(_)) => Error::Certificate,
        _ if matches!(
            error.kind(),
            ErrorKind::UnexpectedEof
                | ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::WriteZero
                | ErrorKind::NotConnected
        ) =>
        {
            Error::HandshakeClosed
        }
        _ => Error::Authentication,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(retry: &Retry, now: Instant) -> Option<u64> {
        match retry.hold(1, now) {
            Some(Hold::Wait(wait)) => Some(wait.as_secs()),
            _ => None,
        }
    }

    #[test]
    fn failures_are_classified_by_cause() {
        let refused = "ssh: connect to host box-b port 22: Connection refused";
        let changed = "Host key verification failed.";
        for (failure, diagnostic, answered, expected) in [
            (Error::Authentication, refused, false, Failure::Network),
            (Error::Deadline, refused, false, Failure::Network),
            (Error::Deadline, "", false, Failure::Network),
            (Error::Deadline, "", true, Failure::Timeout),
            (Error::Certificate, "", true, Failure::Certificate),
            (Error::Refused, "", true, Failure::Refused),
            (Error::Authentication, changed, false, Failure::Certificate),
            (Error::Codec, "", true, Failure::Dropped),
        ] {
            assert_eq!(Failure::of(&failure, diagnostic, answered), expected);
        }
    }

    #[test]
    fn unreachable_networks_outlast_the_timeout_budget() {
        let now = Instant::now();
        let mut network = Retry::default();
        let mut waits = Vec::new();
        for _ in 0..42 {
            network.failed(Failure::Network, 1, now);
            waits.push(wait(&network, now));
        }
        assert_eq!(waits[..5], [1, 2, 4, 8, 15].map(Some));
        assert_eq!(waits[39..], [Some(15), Some(60), Some(60)]);
        let mut timeout = network;
        let waits = [(); 5].map(|()| {
            timeout.failed(Failure::Timeout, 1, now);
            wait(&timeout, now)
        });
        assert_eq!(waits, [1, 2, 4, 300, 1].map(Some));
    }

    #[test]
    fn a_timeout_hold_ends_early_only_on_request_or_wake() {
        let now = Instant::now();
        let mut retry = Retry::default();
        retry.failed(Failure::Timeout, 1, now);
        retry.release();
        assert_eq!(wait(&retry, now), Some(1));
        for _ in 0..3 {
            retry.failed(Failure::Timeout, 1, now);
        }
        let mut woken = retry;
        woken.wake();
        assert_eq!(woken.hold(1, now), None);
        assert_eq!(wait(&retry, now + Duration::from_secs(299)), Some(1));
        retry.release();
        assert_eq!(retry.hold(1, now), None);
    }

    #[test]
    fn a_refusal_by_the_other_host_is_retried_slowly_without_new_trust() {
        let now = Instant::now();
        let mut retry = Retry::default();
        for _ in 0..2 {
            retry.failed(Failure::Refused, 1, now);
            assert_eq!(wait(&retry, now), Some(300));
            assert_eq!(retry.hold(1, now + HOLD), None);
        }
        retry.release();
        assert_eq!(retry.hold(1, now), None);
    }

    #[test]
    fn certificate_failures_wait_for_new_trust() {
        let now = Instant::now();
        let later = now + Duration::from_secs(86400);
        let mut retry = Retry::default();
        retry.failed(Failure::Certificate, 1, now);
        retry.wake();
        assert_eq!(retry.hold(1, later), Some(Hold::Trust));
        assert_eq!(retry.hold(2, now), None);
        retry.release();
        assert_eq!(retry.hold(1, now), None);
    }
}
