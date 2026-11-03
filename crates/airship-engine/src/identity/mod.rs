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

pub fn inspect_ancestry(peer: PeerCredentials, inspector: &impl ProcessInspector) -> PeerEvidence {
    inspect_owned_ancestry(peer, inspector, &[])
}

fn inspect_owned_ancestry(
    peer: PeerCredentials,
    inspector: &impl ProcessInspector,
    roots: &[ManagedRoot],
) -> PeerEvidence {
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
        let readable_or_recorded = snapshot.executable.is_some()
            || (!matches!(
                metadata.command.as_str(),
                "sshd" | "sshd-session" | "sshd-auth"
            ) && roots.iter().any(|root| root.process == snapshot.identity));
        if snapshot.executable.is_none()
            && !evidence
                .unavailable_executables
                .iter()
                .any(|row| row.identity.pid == pid)
        {
            evidence.unavailable_executables.push(metadata);
        }
        evidence.ancestry.push(snapshot);
        if parent == 0 || !readable_or_recorded {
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
    let evidence = inspect_owned_ancestry(peer, inspector, managed.roots);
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
    };
    if caller.evidence()?.coverage != Coverage::Complete
        || caller
            .evidence()?
            .ancestry
            .iter()
            .any(|snapshot| snapshot.executable.as_deref().is_some_and(is_system_ssh))
        || caller
            .evidence()?
            .other_accounts
            .iter()
            .chain(caller.evidence()?.boundary.iter())
            .any(|boundary| {
                boundary.executable.as_deref().is_some_and(is_system_ssh)
                    || matches!(
                        boundary.command.as_str(),
                        "sshd" | "sshd-session" | "sshd-auth"
                    )
            })
    {
        return Ok(caller);
    }
    for boundary in caller
        .evidence()?
        .other_accounts
        .iter()
        .chain(caller.evidence()?.boundary.iter())
    {
        if managed.roots.iter().any(|root| {
            root.process.pid == boundary.identity.pid
                || root
                    .known_descendants
                    .iter()
                    .any(|known| known.pid == boundary.identity.pid)
        }) {
            return Ok(caller);
        }
    }
    let mut restrictions = Restrictions::default();
    let VerificationEvidence::Local(local_evidence) = &caller.evidence else {
        return Err(CallerUnverified);
    };
    for snapshot in &local_evidence.ancestry {
        let mut at_depth = Vec::new();
        for root in managed.roots {
            let direct = root.process.pid == snapshot.identity.pid;
            let tracked = root
                .known_descendants
                .iter()
                .filter(|known| known.pid == snapshot.identity.pid);
            let mut detached = false;
            for known in tracked {
                if known != &snapshot.identity {
                    return Ok(caller);
                }
                detached = true;
            }
            if !direct && !detached {
                continue;
            }
            if direct && root.process != snapshot.identity {
                return Ok(caller);
            }
            if root.process.uid != managed.owner_uid
                || root.unit_id.is_empty()
                || root.launch_id.is_empty()
            {
                return Ok(caller);
            }
            let Ok(first) = inspector.inspect(root.process.pid) else {
                return Ok(caller);
            };
            if first.identity != root.process
                || (direct && first != *snapshot)
                || inspector.inspect(root.process.pid).ok().as_ref() != Some(&first)
            {
                return Ok(caller);
            }
            at_depth.push(root);
        }
        if let Some(first) = at_depth.first()
            && at_depth
                .iter()
                .any(|root| root.unit_id != first.unit_id || root.launch_id != first.launch_id)
        {
            return Ok(caller);
        }
        for root in at_depth {
            restrictions = restrictions.intersect(&root.restrictions);
            caller.roots.push(RootBinding {
                process: root.process.clone(),
                unit_id: root.unit_id.clone(),
                launch_id: root.launch_id.clone(),
            });
        }
    }
    caller.principal = if let Some(root) = caller.roots.first() {
        Principal::Unit {
            origin_host: managed.origin_host.into(),
            unit_id: root.unit_id.clone(),
            launch_id: root.launch_id.clone(),
        }
    } else if let Some(peer) = caller.evidence()?.ancestry.first() {
        Principal::External {
            origin_host: managed.origin_host.into(),
            process: peer.identity.clone(),
        }
    } else {
        return Ok(caller);
    };
    caller.restrictions = restrictions;
    Ok(caller)
}

impl VerifiedCaller {
    pub fn unverified_reason(&self) -> Option<&'static str> {
        (!self.verified()
            && self
                .evidence()
                .is_ok_and(|evidence| !evidence.unavailable_executables.is_empty()))
        .then_some("caller executable evidence unavailable outside verified recorded ownership")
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
            self.invalidate();
        }
    }

    fn invalidate(&mut self) {
        let origin_host = self.origin_host.clone();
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
                self.invalidate();
            }
            return valid;
        }
        let current = verify_local(self.evidence()?.peer, inspector, managed);
        match current {
            Ok(current)
                if current.verified()
                    && self.principal == current.principal
                    && self.evidence()? == current.evidence()?
                    && self.roots == current.roots =>
            {
                self.restrictions = self.restrictions.intersect(&current.restrictions);
                Ok(())
            }
            _ => {
                self.invalidate();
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
            self.invalidate();
            return Err(CallerUnverified);
        }
        self.privileged_used = true;
        self.revalidate(inspector, managed)
    }
}

#[cfg(test)]
mod tests;
