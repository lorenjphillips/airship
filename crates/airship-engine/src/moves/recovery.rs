use super::State;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Peer {
    Missing,
    State(State),
    Unreachable { window_exhausted: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Export,
    Snapshot,
    Transfer,
    Prepare,
    Fence,
    Start,
    WaitDestination,
    Go,
    Release,
    Finalize,
    Abort,
    AbortThenRollback,
    Rollback,
    Cancel,
    Retry,
    Frozen,
    Done,
    Reconcile,
    Anomaly,
}

pub fn next(source: State, destination: Peer, forced_destination_down: bool) -> Action {
    use Action as A;
    use Peer as P;
    use State as S;
    if source.role() != super::Role::Source {
        return A::Anomaly;
    }
    if let P::Unreachable { window_exhausted } = destination {
        if !window_exhausted {
            return A::Retry;
        }
        return match source {
            S::Leased | S::Quiescing => A::Cancel,
            S::Frozen | S::Snapshotted => A::Rollback,
            S::Committing => A::Frozen,
            S::Released | S::RolledBack | S::Cancelled => A::Done,
            S::RollingBack => A::Rollback,
            _ => A::Anomaly,
        };
    }
    if let P::State(state) = destination
        && state.role() != super::Role::Destination
    {
        return A::Anomaly;
    }
    match (source, destination) {
        (S::Leased | S::Quiescing, P::Missing | P::State(S::Reserved)) => A::Export,
        (S::Leased | S::Quiescing, P::State(S::Aborted | S::Expired)) => A::Cancel,
        (S::Frozen, P::Missing | P::State(S::Reserved)) => A::Snapshot,
        (S::Snapshotted, P::Missing | P::State(S::Reserved)) => A::Transfer,
        (S::Frozen | S::Snapshotted, P::State(S::Staged)) => A::Prepare,
        (S::Frozen | S::Snapshotted, P::State(S::Prepared)) => A::Fence,
        (S::Frozen | S::Snapshotted, P::State(S::Starting)) => A::AbortThenRollback,
        (S::Frozen | S::Snapshotted, P::State(S::Aborted | S::Expired)) => A::Rollback,
        (S::Committing, P::Missing | P::State(S::Reserved)) => A::AbortThenRollback,
        (S::Committing, P::State(S::Staged)) => A::Prepare,
        (S::Committing, P::State(S::Prepared)) => A::Start,
        (S::Committing, P::State(S::Starting)) => A::WaitDestination,
        (S::Committing, P::State(S::Verified)) => A::Go,
        (S::Committing, P::State(S::Live | S::Committed)) => A::Release,
        (S::Committing, P::State(S::Aborted | S::Expired)) => A::Rollback,
        (S::Released, P::State(S::Committed)) => A::Done,
        (S::Released, P::Missing | P::State(S::Reserved | S::Verified | S::Live)) => A::Finalize,
        (S::RollingBack, _) => A::Rollback,
        (S::RolledBack, P::Missing | P::State(S::Aborted | S::Expired)) => A::Done,
        (S::RolledBack, P::State(S::Reserved | S::Staged | S::Prepared | S::Starting)) => A::Abort,
        (S::RolledBack, P::State(S::Verified | S::Live)) if forced_destination_down => A::Reconcile,
        (S::Cancelled, P::Missing | P::State(S::Aborted | S::Expired)) => A::Done,
        (S::Cancelled, P::State(S::Reserved)) => A::Abort,
        _ => A::Anomaly,
    }
}
