use super::{
    CallerUnverified, NativeStartIdentity, Principal, ProcessIdentity, Restrictions, VerifiedCaller,
};
use crate::transport::{ChannelAuthority, DelegatedCaller};
use airship_protocol::ipc::{
    CallerBinding, ChannelBinding, DelegatedPrincipal, DelegatedRestrictions, ProcessStart,
    TargetScope,
};
use std::time::Instant;

#[derive(Debug)]
pub enum VerificationEvidence {
    Local(super::PeerEvidence),
    Delegated(DelegatedEvidence),
}

#[derive(Debug)]
pub struct DelegatedEvidence {
    authority: ChannelAuthority,
    binding: ChannelBinding,
    original_evidence_digest: String,
    scope: TargetScope,
    expires: Instant,
}

impl DelegatedEvidence {
    pub fn binding(&self) -> &ChannelBinding {
        &self.binding
    }
    pub fn scope(&self) -> &TargetScope {
        &self.scope
    }
    pub fn original_evidence_digest(&self) -> &str {
        &self.original_evidence_digest
    }
    pub(super) fn revalidate(&self) -> Result<(), CallerUnverified> {
        if Instant::now() >= self.expires {
            return Err(CallerUnverified);
        }
        self.authority
            .check_binding(&self.binding, false)
            .map_err(|_| CallerUnverified)
    }
}

pub fn verify_delegate(
    delegation: &DelegatedCaller,
    local_restrictions: &Restrictions,
) -> Result<VerifiedCaller, CallerUnverified> {
    delegation
        .authority
        .check_binding(&delegation.request.binding, false)
        .map_err(|_| CallerUnverified)?;
    if Instant::now() >= delegation.expires {
        return Err(CallerUnverified);
    }
    let binding = &delegation.request.caller;
    if binding.evidence_digest.len() != 64
        || !binding
            .evidence_digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(CallerUnverified);
    }
    let origin = &delegation.request.binding.origin.identity.host;
    let principal = match &binding.principal {
        DelegatedPrincipal::Unit {
            origin_host,
            unit_id,
            launch_id,
        } if origin_host == origin && !unit_id.is_empty() && !launch_id.is_empty() => {
            Principal::Unit {
                origin_host: origin.clone(),
                unit_id: unit_id.clone(),
                launch_id: launch_id.clone(),
            }
        }
        DelegatedPrincipal::External {
            origin_host,
            boot_id,
            pid,
            uid,
            start,
        } if origin_host == origin && !boot_id.is_empty() && *pid > 0 => Principal::External {
            origin_host: origin.clone(),
            process: ProcessIdentity {
                boot_id: boot_id.clone(),
                pid: *pid,
                uid: *uid,
                start: match start {
                    ProcessStart::Linux { ticks } if *ticks > 0 => {
                        NativeStartIdentity::LinuxTicks(*ticks)
                    }
                    ProcessStart::Macos {
                        seconds,
                        microseconds,
                    } if *seconds > 0 && *microseconds < 1_000_000 => NativeStartIdentity::MacOs {
                        seconds: *seconds,
                        microseconds: *microseconds,
                    },
                    _ => return Err(CallerUnverified),
                },
            },
        },
        _ => return Err(CallerUnverified),
    };
    let restrictions = Restrictions {
        capabilities: binding.restrictions.capabilities.clone(),
        oneshot: binding.restrictions.oneshot,
        read_only: binding.restrictions.read_only,
    }
    .intersect(local_restrictions);
    Ok(VerifiedCaller {
        origin_host: origin.clone(),
        principal,
        restrictions,
        evidence: VerificationEvidence::Delegated(DelegatedEvidence {
            authority: delegation.authority.clone(),
            binding: delegation.request.binding.clone(),
            original_evidence_digest: binding.evidence_digest.clone(),
            scope: delegation.request.scope.clone(),
            expires: delegation.expires,
        }),
        roots: Vec::new(),
        privileged_used: false,
        helper: None,
    })
}

impl VerifiedCaller {
    pub fn verification_evidence(&self) -> &VerificationEvidence {
        &self.evidence
    }

    pub(crate) fn delegation_binding(
        &self,
        origin: &str,
        policy_revision: u64,
    ) -> Result<CallerBinding, CallerUnverified> {
        self.require_verified()?;
        let VerificationEvidence::Local(evidence) = &self.evidence else {
            return Err(CallerUnverified);
        };
        let principal = match &self.principal {
            Principal::Unit {
                origin_host,
                unit_id,
                launch_id,
            } if origin_host == origin => DelegatedPrincipal::Unit {
                origin_host: origin_host.clone(),
                unit_id: unit_id.clone(),
                launch_id: launch_id.clone(),
            },
            Principal::External {
                origin_host,
                process,
            } if origin_host == origin => DelegatedPrincipal::External {
                origin_host: origin_host.clone(),
                boot_id: process.boot_id.clone(),
                pid: process.pid,
                uid: process.uid,
                start: match process.start {
                    NativeStartIdentity::LinuxTicks(ticks) => ProcessStart::Linux { ticks },
                    NativeStartIdentity::MacOs {
                        seconds,
                        microseconds,
                    } => ProcessStart::Macos {
                        seconds,
                        microseconds,
                    },
                },
            },
            _ => return Err(CallerUnverified),
        };
        Ok(CallerBinding {
            principal,
            restrictions: DelegatedRestrictions {
                capabilities: self.restrictions.capabilities.clone(),
                oneshot: self.restrictions.oneshot,
                read_only: self.restrictions.read_only,
            },
            evidence_digest: crate::operations::hash(format!("{evidence:?}").as_bytes()),
            policy_revision,
        })
    }
}
