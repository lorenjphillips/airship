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
    MoveJob(airship_protocol::ipc::MoveJobScope),
    Delegated(DelegatedEvidence),
}

#[derive(Debug)]
pub struct DelegatedEvidence {
    authority: ChannelAuthority,
    binding: ChannelBinding,
    original_evidence_digest: String,
    scope: TargetScope,
    expires: Instant,
    callback: Option<Box<super::CallbackScope>>,
    allowed: std::collections::BTreeSet<String>,
    doctor_peer: Option<String>,
}

impl DelegatedEvidence {
    pub fn doctor_peer(&self) -> Result<(&str, std::time::Duration), CallerUnverified> {
        self.revalidate()?;
        Ok((
            self.doctor_peer.as_deref().ok_or(CallerUnverified)?,
            self.expires.saturating_duration_since(Instant::now()),
        ))
    }

    pub(super) fn callback_scope(&self) -> Option<&super::CallbackScope> {
        self.callback.as_deref()
    }
    pub fn allows_callback(&self, command: airship_protocol::CommandId) -> bool {
        self.allowed.contains(command.wire())
    }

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
    let mut callback = None;
    let mut served = None;
    let mut allowed_callbacks = std::collections::BTreeSet::new();
    let principal = match &binding.principal {
        DelegatedPrincipal::DoctorProbe { origin_host, .. } if origin_host == origin => {
            crate::transport::doctor_scope::admit(&delegation.request)
                .map_err(|_| CallerUnverified)?;
            Principal::Unverified {
                origin_host: origin.clone(),
            }
        }
        DelegatedPrincipal::MoveJob { origin_host, scope } if origin_host == origin => {
            let body = crate::transport::move_scope::admit(&delegation.request)
                .map_err(|_| CallerUnverified)?;
            if &body.scope != scope {
                return Err(CallerUnverified);
            }
            Principal::MoveJob {
                scope: scope.clone(),
            }
        }
        DelegatedPrincipal::Helper {
            origin_host,
            job_id,
            framework_label,
            served_unit,
            allowed,
        } if origin_host == origin
            && !job_id.is_empty()
            && job_id.len() <= 128
            && !framework_label.is_empty()
            && framework_label.len() <= 32
            && allowed
                .iter()
                .all(|command| callback_reads().iter().any(|id| id.wire() == command)) =>
        {
            let served = match served_unit {
                Some(unit)
                    if !unit.origin_host.is_empty()
                        && !unit.unit_id.is_empty()
                        && !unit.launch_id.is_empty() =>
                {
                    Some(super::ServedUnit {
                        origin_host: Some(unit.origin_host.clone()),
                        unit_id: unit.unit_id.clone(),
                        launch_id: unit.launch_id.clone(),
                        parent: unit.parent.clone(),
                    })
                }
                None => None,
                _ => return Err(CallerUnverified),
            };
            callback = Some(Box::new(super::CallbackScope {
                framework_label: framework_label.clone(),
                served,
            }));
            allowed_callbacks = allowed.clone();
            Principal::Helper {
                job_id: job_id.clone(),
            }
        }

        DelegatedPrincipal::Unit {
            origin_host,
            unit_id,
            launch_id,
            served_unit,
        } if origin_host == origin && !unit_id.is_empty() && !launch_id.is_empty() => {
            if let Some(unit) = served_unit {
                if &unit.origin_host != origin
                    || &unit.unit_id != unit_id
                    || &unit.launch_id != launch_id
                {
                    return Err(CallerUnverified);
                }
                served = Some(super::ServedUnit {
                    origin_host: Some(unit.origin_host.clone()),
                    unit_id: unit.unit_id.clone(),
                    launch_id: unit.launch_id.clone(),
                    parent: unit.parent.clone(),
                });
            }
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
            callback,
            allowed: allowed_callbacks,
            doctor_peer: crate::transport::doctor_scope::peer_target(&delegation.request),
        }),
        roots: Vec::new(),
        privileged_used: false,
        helper: None,
        served,
        refusal: None,
    })
}

impl VerifiedCaller {
    pub fn bind_served_unit(&mut self, served: super::ServedUnit) -> Result<(), CallerUnverified> {
        self.require_verified()?;
        if !matches!(self.evidence, VerificationEvidence::Local(_))
            || !matches!(&self.principal, Principal::Unit { origin_host, unit_id, launch_id }
                if served.origin_host.as_ref() == Some(origin_host)
                    && &served.unit_id == unit_id && &served.launch_id == launch_id)
        {
            return Err(CallerUnverified);
        }
        self.served = Some(served);
        Ok(())
    }

    pub fn delegated_served_unit(&self) -> Result<&super::ServedUnit, CallerUnverified> {
        self.require_verified()?;
        let VerificationEvidence::Delegated(evidence) = &self.evidence else {
            return Err(CallerUnverified);
        };
        evidence.revalidate()?;
        self.served.as_ref().ok_or(CallerUnverified)
    }

    pub fn verification_evidence(&self) -> &VerificationEvidence {
        &self.evidence
    }

    pub(crate) fn delegation_binding(
        &self,
        origin: &str,
        policy_revision: u64,
    ) -> Result<CallerBinding, CallerUnverified> {
        self.require_verified()?;
        if let VerificationEvidence::MoveJob(scope) = &self.evidence {
            if origin != self.origin_host {
                return Err(CallerUnverified);
            }
            return Ok(CallerBinding {
                principal: DelegatedPrincipal::MoveJob {
                    origin_host: origin.into(),
                    scope: scope.clone(),
                },
                restrictions: DelegatedRestrictions::default(),
                evidence_digest: crate::operations::hash(
                    &serde_json::to_vec(scope).map_err(|_| CallerUnverified)?,
                ),
                policy_revision,
            });
        }
        let VerificationEvidence::Local(evidence) = &self.evidence else {
            return Err(CallerUnverified);
        };
        let principal = match &self.principal {
            Principal::Helper { job_id } => {
                let scope = self.callback_scope().ok_or(CallerUnverified)?;
                let allowed = callback_reads()
                    .iter()
                    .filter(|command| {
                        crate::operations::authorize_callback(
                            self,
                            &airship_protocol::ipc::Invocation {
                                command: **command,
                                arguments: Default::default(),
                                options: Default::default(),
                            },
                            None,
                        )
                        .is_ok()
                    })
                    .map(|command| command.wire().to_string())
                    .collect();
                DelegatedPrincipal::Helper {
                    origin_host: origin.into(),
                    job_id: job_id.clone(),
                    framework_label: scope.framework_label.clone(),
                    served_unit: scope.served.as_ref().map(|unit| {
                        airship_protocol::ipc::DelegatedServedUnit {
                            origin_host: unit.origin_host.clone().unwrap_or_else(|| origin.into()),
                            unit_id: unit.unit_id.clone(),
                            launch_id: unit.launch_id.clone(),
                            parent: unit.parent.clone(),
                        }
                    }),
                    allowed,
                }
            }

            Principal::Unit {
                origin_host,
                unit_id,
                launch_id,
            } if origin_host == origin => DelegatedPrincipal::Unit {
                origin_host: origin_host.clone(),
                unit_id: unit_id.clone(),
                launch_id: launch_id.clone(),
                served_unit: self.served.as_ref().map(|unit| {
                    airship_protocol::ipc::DelegatedServedUnit {
                        origin_host: origin_host.clone(),
                        unit_id: unit.unit_id.clone(),
                        launch_id: unit.launch_id.clone(),
                        parent: unit.parent.clone(),
                    }
                }),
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

pub(crate) fn callback_reads() -> &'static [airship_protocol::CommandId] {
    use airship_protocol::CommandId::*;
    &[
        Status,
        Ls,
        Show,
        Whoami,
        Guide,
        Transcript,
        DecisionsLs,
        DecisionsGet,
    ]
}
