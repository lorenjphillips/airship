mod move_job;
pub use move_job::{move_job, revalidate_move_job};
mod helpers;
pub use helpers::{
    CallbackScope, FanOutRefusal, HelperRoot, ServedUnit, verify_local_with_helpers,
};
mod delegated;
pub use delegated::{DelegatedEvidence, VerificationEvidence, verify_delegate};

use std::{collections::BTreeSet, fmt, io};

pub use crate::host::process::{
    BoundaryProcess, NativeStartIdentity, ProcessIdentity, ProcessInspector, ProcessSnapshot,
    PublicProcessIdentity,
};

pub const AUTHORITY_FIELDS: &[&str] = &[
    "caller",
    "operator_identity",
    "pid",
    "unit",
    "caps",
    "forwarded",
];
pub const MAX_ANCESTRY_DEPTH: usize = 64;
const ANCESTRY_ATTEMPTS: u32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    PeerUnavailable,
    AncestryUnreadable,
    RemoteLogin,
    ManagedLaunch,
    Changed,
    Spent,
    Hints,
}

impl Refusal {
    pub fn message(self) -> &'static str {
        match self {
            Self::PeerUnavailable => {
                "the calling process exited or could not be inspected before it was verified; retry the command"
            }
            Self::AncestryUnreadable => {
                "the caller's process ancestry could not be read up to the system launcher; retry, and if it repeats run the command from the app or a local terminal and check `airship whoami`"
            }
            Self::RemoteLogin => {
                "the caller runs inside an SSH login session, which is never operator context; run the command on this host directly, or from your own machine with --host"
            }
            Self::ManagedLaunch => {
                "the caller's process tree overlaps a managed unit launch that is closed, replaced or ambiguous; run the command from outside that unit, or restart the unit"
            }
            Self::Changed => {
                "the caller changed while the request was being admitted because its process or managed launch was replaced; retry the command"
            }
            Self::Spent => {
                "this connection already carried one privileged request; send each mutating command on its own connection"
            }
            Self::Hints => {
                "the unit or launch named by the caller does not match the verified caller; drop the stale AIRSHIP_UNIT or AIRSHIP_LAUNCH value and retry"
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerCredentials {
    pub uid: u32,
    pub gid: u32,
    pub pid: Option<u32>,
}

impl PeerCredentials {
    pub fn from_stream(stream: &tokio::net::UnixStream) -> io::Result<Self> {
        let credentials = stream.peer_cred()?;
        Ok(Self {
            uid: credentials.uid(),
            gid: credentials.gid(),
            pid: credentials
                .pid()
                .and_then(|pid| u32::try_from(pid).ok())
                .filter(|pid| *pid > 0),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    Complete,
    Incomplete,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerEvidence {
    pub peer: PeerCredentials,
    pub ancestry: Vec<ProcessSnapshot>,
    pub boundary: Option<BoundaryProcess>,
    pub other_accounts: Vec<BoundaryProcess>,
    pub unavailable_executables: Vec<BoundaryProcess>,
    pub coverage: Coverage,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Restrictions {
    pub capabilities: Option<BTreeSet<String>>,
    pub oneshot: bool,
    pub read_only: bool,
}

impl Restrictions {
    pub fn intersect(&self, other: &Self) -> Self {
        Self {
            capabilities: match (&self.capabilities, &other.capabilities) {
                (Some(left), Some(right)) => Some(left.intersection(right).cloned().collect()),
                (Some(value), None) | (None, Some(value)) => Some(value.clone()),
                (None, None) => None,
            },
            oneshot: self.oneshot || other.oneshot,
            read_only: self.read_only || other.read_only,
        }
    }

    fn unverified() -> Self {
        Self {
            capabilities: Some(BTreeSet::new()),
            oneshot: true,
            read_only: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedRoot {
    pub process: ProcessIdentity,
    pub unit_id: String,
    pub launch_id: String,
    pub restrictions: Restrictions,
    pub known_descendants: Vec<ProcessIdentity>,
}

pub struct ManagedRoots<'a> {
    pub origin_host: &'a str,
    pub owner_uid: u32,
    pub roots: &'a [ManagedRoot],
    pub lookup: Option<&'a PeerLookup>,
}

impl ManagedRoots<'_> {
    fn retrying(&self) -> bool {
        self.lookup
            .is_some_and(|lookup| lookup.more.get().is_some())
    }
}

pub struct PeerLookup {
    original: Option<ProcessIdentity>,
    pub pids: Vec<u32>,
    more: std::sync::OnceLock<Vec<u32>>,
    remaining: u8,
}

impl PeerEvidence {
    fn pids(&self) -> Vec<u32> {
        let boundaries = self.other_accounts.iter().chain(&self.boundary);
        let ancestry = self.ancestry.iter().map(|p| p.identity.pid);
        ancestry.chain(boundaries.map(|p| p.identity.pid)).collect()
    }
    fn process(&self) -> Option<&ProcessIdentity> {
        self.ancestry.first().map(|p| &p.identity)
    }
}

impl PeerLookup {
    pub fn new(sample: Option<&PeerEvidence>) -> Self {
        Self {
            original: sample.and_then(PeerEvidence::process).cloned(),
            pids: sample.map(PeerEvidence::pids).unwrap_or_default(),
            more: Default::default(),
            remaining: 2,
        }
    }
    fn check(&self, fresh: &PeerEvidence) -> Result<(), Refusal> {
        if self.original.is_none() || fresh.process() != self.original.as_ref() {
            return Err(Refusal::PeerUnavailable);
        }
        let pids = fresh.pids();
        if pids.iter().any(|pid| !self.pids.contains(pid)) {
            if self.remaining > 0 {
                self.more.get_or_init(|| pids);
            }
            return Err(Refusal::Changed);
        }
        Ok(())
    }
    pub fn retry(&mut self) -> bool {
        let Some(more) = self.more.take() else {
            return false;
        };
        self.remaining -= 1;
        self.pids.extend(more);
        self.pids.sort_unstable();
        self.pids.dedup();
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Principal {
    MoveJob {
        scope: airship_protocol::ipc::MoveJobScope,
    },
    Helper {
        job_id: String,
    },
    Unit {
        origin_host: String,
        unit_id: String,
        launch_id: String,
    },
    External {
        origin_host: String,
        process: ProcessIdentity,
    },
    Unverified {
        origin_host: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RootBinding {
    process: ProcessIdentity,
    unit_id: String,
    launch_id: String,
}

#[derive(Default)]
pub struct CallerHints {
    pub unit_id: Option<String>,
    pub launch_id: Option<String>,
    pub restrictions: Restrictions,
}

#[derive(Debug)]
pub struct VerifiedCaller {
    origin_host: String,
    principal: Principal,
    restrictions: Restrictions,
    evidence: VerificationEvidence,
    roots: Vec<RootBinding>,
    privileged_used: bool,
    helper: Option<HelperRoot>,
    served: Option<ServedUnit>,
    refusal: Option<Refusal>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallerUnverified;

impl CallerUnverified {
    pub fn code(self) -> &'static str {
        "caller_unverified"
    }
}

impl fmt::Display for CallerUnverified {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("caller provenance could not be verified")
    }
}

impl std::error::Error for CallerUnverified {}

fn started_before(parent: &NativeStartIdentity, child: &NativeStartIdentity) -> bool {
    match (parent, child) {
        (NativeStartIdentity::LinuxTicks(parent), NativeStartIdentity::LinuxTicks(child)) => {
            parent <= child
        }
        (
            NativeStartIdentity::MacOs {
                seconds: ps,
                microseconds: pu,
            },
            NativeStartIdentity::MacOs {
                seconds: cs,
                microseconds: cu,
            },
        ) => (ps, pu) <= (cs, cu),
        _ => false,
    }
}

fn recorded(record: &ProcessIdentity, live: &ProcessIdentity) -> Option<bool> {
    (record.pid == live.pid && record.boot_id == live.boot_id && record.start == live.start)
        .then_some(record.uid == live.uid)
}

fn crossed_accounts(
    record: &ProcessIdentity,
    boundary: &BoundaryProcess,
    inspector: &impl ProcessInspector,
) -> bool {
    record.pid == boundary.identity.pid
        && record.boot_id == boundary.identity.boot_id
        && !inspector
            .inspect_metadata(record.pid)
            .is_ok_and(|current| current.identity.start != record.start)
}

pub fn inspect_ancestry(peer: PeerCredentials, inspector: &impl ProcessInspector) -> PeerEvidence {
    let mut evidence = sample_ancestry(peer, inspector);
    for attempt in 0..ANCESTRY_ATTEMPTS {
        if evidence.coverage == Coverage::Complete
            || evidence.ancestry.is_empty()
            || evidence.unavailable_executables.iter().any(remote_login)
        {
            break;
        }
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(1 << (attempt - 1)));
        }
        let next = sample_ancestry(peer, inspector);
        if let (Some(before), Some(after)) = (evidence.ancestry.first(), next.ancestry.first())
            && before.identity != after.identity
        {
            break;
        }
        evidence = next;
    }
    evidence
}

fn sample_ancestry(peer: PeerCredentials, inspector: &impl ProcessInspector) -> PeerEvidence {
    let mut evidence = PeerEvidence {
        peer,
        ancestry: Vec::new(),
        boundary: None,
        other_accounts: Vec::new(),
        unavailable_executables: Vec::new(),
        coverage: Coverage::Incomplete,
    };
    let Some(mut pid) = peer.pid.filter(|pid| *pid > 0) else {
        return evidence;
    };
    let mut seen = BTreeSet::new();
    for _ in 0..MAX_ANCESTRY_DEPTH {
        if !seen.insert(pid) {
            break;
        }
        let Ok(metadata) = inspector.inspect_boundary(pid) else {
            break;
        };
        if metadata.identity.pid != pid
            || metadata.identity.boot_id.is_empty()
            || metadata.command.is_empty()
            || metadata
                .executable
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
        {
            break;
        }
        if cfg!(target_os = "macos") && metadata.executable.is_none() {
            evidence.unavailable_executables.push(metadata.clone());
            if pid == 1 || metadata.identity.uid != peer.uid {
                break;
            }
        }
        let boot_matches = evidence
            .ancestry
            .first()
            .is_none_or(|first| first.identity.boot_id == metadata.identity.boot_id);
        if !boot_matches || (seen.len() == 1 && metadata.identity.uid != peer.uid) {
            break;
        }
        if pid == 1 {
            evidence.boundary = Some(metadata);
            evidence.coverage = Coverage::Complete;
            break;
        }
        if metadata.identity.uid != peer.uid {
            pid = metadata.parent_pid;
            evidence.other_accounts.push(metadata);
            if pid == 0 {
                break;
            }
            continue;
        }
        let Ok(snapshot) = inspector.inspect(pid) else {
            break;
        };
        if PublicProcessIdentity::from(&snapshot.identity) != metadata.identity
            || snapshot.parent_pid != metadata.parent_pid
            || snapshot
                .executable
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
            || (evidence.ancestry.is_empty() && snapshot.gid != peer.gid)
        {
            break;
        }
        if let Some(child) = evidence.ancestry.last()
            && child.parent_pid == pid
            && !started_before(&snapshot.identity.start, &child.identity.start)
        {
            break;
        }
        let parent = snapshot.parent_pid;
        let readable_or_local = snapshot.executable.is_some()
            || !matches!(
                metadata.command.as_str(),
                "sshd" | "sshd-session" | "sshd-auth"
            );
        if snapshot.executable.is_none()
            && !evidence
                .unavailable_executables
                .iter()
                .any(|row| row.identity.pid == pid)
        {
            evidence.unavailable_executables.push(metadata);
        }
        evidence.ancestry.push(snapshot);
        if parent == 0 || !readable_or_local {
            break;
        }
        pid = parent;
    }
    for snapshot in &evidence.ancestry {
        match inspector.inspect(snapshot.identity.pid) {
            Ok(current) if current == *snapshot => {}
            _ => evidence.coverage = Coverage::Incomplete,
        }
    }
    for boundary in evidence
        .other_accounts
        .iter()
        .chain(evidence.boundary.iter())
        .chain(evidence.unavailable_executables.iter())
    {
        match inspector.inspect_boundary(boundary.identity.pid) {
            Ok(current) if current == *boundary => {}
            _ => evidence.coverage = Coverage::Incomplete,
        }
    }
    evidence
}

fn is_system_ssh(path: &std::path::Path) -> bool {
    let Some(path) = path.to_str() else {
        return false;
    };
    let path = path.strip_suffix(" (deleted)").unwrap_or(path);
    if matches!(path, "/usr/sbin/sshd" | "/sbin/sshd") {
        return true;
    }
    let path = std::path::Path::new(path);
    matches!(
        path.file_name().and_then(std::ffi::OsStr::to_str),
        Some("sshd-session" | "sshd-auth")
    ) && path.parent().is_some_and(|parent| {
        matches!(
            parent.to_str(),
            Some(
                "/usr/libexec"
                    | "/usr/lib/openssh"
                    | "/usr/libexec/openssh"
                    | "/usr/lib/ssh"
                    | "/usr/libexec/ssh"
                    | "/usr/lib64/ssh"
                    | "/usr/lib64/openssh"
            )
        )
    })
}

pub fn verify_local(
    peer: PeerCredentials,
    inspector: &impl ProcessInspector,
    managed: &ManagedRoots<'_>,
) -> Result<VerifiedCaller, CallerUnverified> {
    if peer.uid != managed.owner_uid {
        return Err(CallerUnverified);
    }
    let evidence = inspect_ancestry(peer, inspector);
    let outcome = match managed.lookup.map(|lookup| lookup.check(&evidence)) {
        Some(Err(_)) if managed.retrying() => return Err(CallerUnverified),
        Some(Err(refusal)) => Err(refusal),
        _ => classify(&evidence, inspector, managed),
    };
    let mut caller = VerifiedCaller {
        origin_host: managed.origin_host.into(),
        principal: Principal::Unverified {
            origin_host: managed.origin_host.into(),
        },
        restrictions: Restrictions::unverified(),
        evidence: VerificationEvidence::Local(evidence),
        roots: Vec::new(),
        privileged_used: false,
        helper: None,
        served: None,
        refusal: None,
    };
    match outcome {
        Ok((principal, roots, restrictions)) => {
            caller.principal = principal;
            caller.roots = roots;
            caller.restrictions = restrictions;
        }
        Err(refusal) => caller.refusal = Some(refusal),
    }
    Ok(caller)
}

fn remote_login(boundary: &BoundaryProcess) -> bool {
    boundary.executable.as_deref().is_some_and(is_system_ssh)
        || matches!(
            boundary.command.as_str(),
            "sshd" | "sshd-session" | "sshd-auth"
        )
}

fn classify(
    evidence: &PeerEvidence,
    inspector: &impl ProcessInspector,
    managed: &ManagedRoots<'_>,
) -> Result<(Principal, Vec<RootBinding>, Restrictions), Refusal> {
    let Some(peer) = evidence.ancestry.first() else {
        return Err(Refusal::PeerUnavailable);
    };
    if evidence
        .ancestry
        .iter()
        .any(|snapshot| snapshot.executable.as_deref().is_some_and(is_system_ssh))
        || evidence
            .other_accounts
            .iter()
            .chain(evidence.boundary.iter())
            .any(remote_login)
        || (evidence.coverage != Coverage::Complete
            && evidence.unavailable_executables.iter().any(remote_login))
    {
        return Err(Refusal::RemoteLogin);
    }
    if evidence.coverage != Coverage::Complete {
        return Err(Refusal::AncestryUnreadable);
    }
    for boundary in evidence
        .other_accounts
        .iter()
        .chain(evidence.boundary.iter())
    {
        if managed.roots.iter().any(|root| {
            std::iter::once(&root.process)
                .chain(root.known_descendants.iter())
                .any(|record| crossed_accounts(record, boundary, inspector))
        }) {
            return Err(Refusal::ManagedLaunch);
        }
    }
    let mut restrictions = Restrictions::default();
    let mut bindings = Vec::new();
    for snapshot in &evidence.ancestry {
        let mut at_depth = Vec::new();
        for root in managed.roots {
            let direct = recorded(&root.process, &snapshot.identity);
            let mut detached = false;
            for known in &root.known_descendants {
                match recorded(known, &snapshot.identity) {
                    Some(true) => detached = true,
                    Some(false) => return Err(Refusal::ManagedLaunch),
                    None => {}
                }
            }
            if direct == Some(false) {
                return Err(Refusal::ManagedLaunch);
            }
            let direct = direct == Some(true);
            if !direct && !detached {
                continue;
            }
            if root.process.uid != managed.owner_uid
                || root.unit_id.is_empty()
                || root.launch_id.is_empty()
            {
                return Err(Refusal::ManagedLaunch);
            }
            let Ok(first) = inspector.inspect(root.process.pid) else {
                return Err(Refusal::ManagedLaunch);
            };
            if first.identity != root.process
                || (direct && first != *snapshot)
                || inspector.inspect(root.process.pid).ok().as_ref() != Some(&first)
            {
                return Err(Refusal::ManagedLaunch);
            }
            at_depth.push(root);
        }
        if let Some(first) = at_depth.first()
            && at_depth
                .iter()
                .any(|root| root.unit_id != first.unit_id || root.launch_id != first.launch_id)
        {
            return Err(Refusal::ManagedLaunch);
        }
        for root in at_depth {
            restrictions = restrictions.intersect(&root.restrictions);
            bindings.push(RootBinding {
                process: root.process.clone(),
                unit_id: root.unit_id.clone(),
                launch_id: root.launch_id.clone(),
            });
        }
    }
    let principal = if let Some(root) = bindings.first() {
        Principal::Unit {
            origin_host: managed.origin_host.into(),
            unit_id: root.unit_id.clone(),
            launch_id: root.launch_id.clone(),
        }
    } else {
        Principal::External {
            origin_host: managed.origin_host.into(),
            process: peer.identity.clone(),
        }
    };
    Ok((principal, bindings, restrictions))
}

impl VerifiedCaller {
    pub fn refusal(&self) -> Option<Refusal> {
        self.refusal.filter(|_| !self.verified())
    }
    pub fn unverified_reason(&self) -> Option<&'static str> {
        self.refusal().map(Refusal::message)
    }
    pub fn principal(&self) -> &Principal {
        &self.principal
    }
    pub fn restrictions(&self) -> &Restrictions {
        &self.restrictions
    }
    pub fn evidence(&self) -> Result<&PeerEvidence, CallerUnverified> {
        match &self.evidence {
            VerificationEvidence::Local(evidence) => Ok(evidence),
            VerificationEvidence::Delegated(_) | VerificationEvidence::MoveJob(_) => {
                Err(CallerUnverified)
            }
        }
    }
    pub fn verified(&self) -> bool {
        !matches!(self.principal, Principal::Unverified { .. })
    }

    pub fn require_verified(&self) -> Result<(), CallerUnverified> {
        if self.verified() {
            Ok(())
        } else {
            Err(CallerUnverified)
        }
    }

    pub fn narrow(&mut self, hints: &CallerHints) {
        let matches = match &self.principal {
            Principal::Unit {
                unit_id, launch_id, ..
            } => {
                hints.unit_id.as_ref().is_none_or(|hint| hint == unit_id)
                    && hints
                        .launch_id
                        .as_ref()
                        .is_none_or(|hint| hint == launch_id)
            }
            _ => hints.unit_id.is_none() && hints.launch_id.is_none(),
        };
        self.restrictions = self.restrictions.intersect(&hints.restrictions);
        if !matches {
            self.invalidate(Refusal::Hints);
        }
    }

    fn invalidate(&mut self, refusal: Refusal) {
        let origin_host = self.origin_host.clone();
        if self.verified() || self.refusal.is_none() {
            self.refusal = Some(refusal);
        }
        self.principal = Principal::Unverified { origin_host };
        self.restrictions = Restrictions::unverified();
    }

    pub fn revalidate(
        &mut self,
        inspector: &impl ProcessInspector,
        managed: &ManagedRoots<'_>,
    ) -> Result<(), CallerUnverified> {
        self.require_verified()?;
        if let VerificationEvidence::Delegated(evidence) = &self.evidence {
            let valid = evidence.revalidate();
            if valid.is_err() {
                self.invalidate(Refusal::Changed);
            }
            return valid;
        }
        let current = verify_local(self.evidence()?.peer, inspector, managed);
        match current {
            _ if managed.retrying() => Err(CallerUnverified),
            Ok(current)
                if current.verified()
                    && self.principal == current.principal
                    && self.roots == current.roots =>
            {
                self.restrictions = self.restrictions.intersect(&current.restrictions);
                Ok(())
            }
            current => {
                self.invalidate(
                    current
                        .ok()
                        .and_then(|current| current.refusal())
                        .unwrap_or(Refusal::Changed),
                );
                Err(CallerUnverified)
            }
        }
    }

    pub fn admit_privileged_mutation(
        &mut self,
        inspector: &impl ProcessInspector,
        managed: &ManagedRoots<'_>,
    ) -> Result<(), CallerUnverified> {
        if self.privileged_used {
            self.invalidate(Refusal::Spent);
            return Err(CallerUnverified);
        }
        let result = self.revalidate(inspector, managed);
        self.privileged_used = !managed.retrying();
        result
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::external_caller;
