use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServedUnit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_host: Option<String>,
    pub unit_id: String,
    pub launch_id: String,
    pub parent: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallbackScope {
    pub framework_label: String,
    pub served: Option<ServedUnit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelperRoot {
    pub job_id: String,
    pub process: ProcessIdentity,
    pub restrictions: Restrictions,
    pub scope: CallbackScope,
    pub active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FanOutRefusal {
    Onward,
    Changed,
    Unverified,
}

pub fn verify_local_with_helpers(
    peer: PeerCredentials,
    inspector: &impl ProcessInspector,
    managed: &ManagedRoots<'_>,
    helpers: &[HelperRoot],
) -> Result<VerifiedCaller, CallerUnverified> {
    let mut caller = verify_local(peer, inspector, managed)?;
    if !caller.verified() {
        return Ok(caller);
    }
    let evidence = caller.evidence()?;
    let mut matches = Vec::new();
    for snapshot in &evidence.ancestry {
        for root in helpers
            .iter()
            .filter(|root| root.process.pid == snapshot.identity.pid)
        {
            if !root.active && root.process != snapshot.identity {
                continue;
            }
            if !root.active
                || root.job_id.is_empty()
                || root.scope.framework_label.is_empty()
                || root.process != snapshot.identity
                || root.process.uid != managed.owner_uid
                || inspector
                    .inspect(root.process.pid)
                    .map_or(true, |current| current.identity != root.process)
            {
                caller.invalidate(Refusal::ManagedLaunch);
                return Ok(caller);
            }
            matches.push(root.clone());
        }
    }
    if let Some(root) = matches.first() {
        if matches
            .iter()
            .any(|candidate| candidate.job_id != root.job_id)
        {
            caller.invalidate(Refusal::ManagedLaunch);
            return Ok(caller);
        }
        caller.principal = Principal::Helper {
            job_id: root.job_id.clone(),
        };
        for root in &matches {
            caller.restrictions = caller.restrictions.intersect(&root.restrictions);
        }
        caller.helper = Some(root.clone());
    }
    Ok(caller)
}

impl VerifiedCaller {
    pub fn callback_scope(&self) -> Option<&CallbackScope> {
        if let VerificationEvidence::Delegated(evidence) = &self.evidence {
            return evidence.callback_scope();
        }
        match (&self.principal, &self.helper) {
            (Principal::Helper { job_id }, Some(root)) if root.active && &root.job_id == job_id => {
                Some(&root.scope)
            }
            _ => None,
        }
    }

    pub fn revalidate_with_helpers(
        &mut self,
        inspector: &impl ProcessInspector,
        managed: &ManagedRoots<'_>,
        helpers: &[HelperRoot],
    ) -> Result<(), CallerUnverified> {
        if matches!(self.evidence, VerificationEvidence::Delegated(_)) {
            return self.revalidate(inspector, managed);
        }
        if !matches!(self.principal, Principal::Helper { .. }) {
            let current =
                verify_local_with_helpers(self.evidence()?.peer, inspector, managed, helpers)?;
            if current.principal != self.principal {
                self.invalidate(current.refusal().unwrap_or(Refusal::Changed));
                return Err(CallerUnverified);
            }
            return self.revalidate(inspector, managed);
        }
        let current =
            verify_local_with_helpers(self.evidence()?.peer, inspector, managed, helpers)?;
        if !current.verified()
            || current.principal != self.principal
            || current.helper != self.helper
            || current.roots != self.roots
        {
            self.invalidate(current.refusal().unwrap_or(Refusal::Changed));
            return Err(CallerUnverified);
        }
        self.restrictions = self.restrictions.intersect(&current.restrictions);
        Ok(())
    }

    pub fn fan_out_copy(
        &self,
        inspector: &impl ProcessInspector,
        managed: &ManagedRoots<'_>,
        helpers: &[HelperRoot],
    ) -> Result<VerifiedCaller, FanOutRefusal> {
        let VerificationEvidence::Local(evidence) = &self.evidence else {
            return Err(
                if matches!(self.evidence, VerificationEvidence::Delegated(_)) {
                    FanOutRefusal::Onward
                } else {
                    FanOutRefusal::Unverified
                },
            );
        };
        let mut copy = verify_local_with_helpers(evidence.peer, inspector, managed, helpers)
            .map_err(|_| FanOutRefusal::Unverified)?;
        if copy.principal != self.principal {
            return Err(FanOutRefusal::Changed);
        }
        copy.narrow(&CallerHints {
            restrictions: self.restrictions.clone(),
            ..Default::default()
        });
        Ok(copy)
    }

    pub fn admit_with_helpers(
        &mut self,
        inspector: &impl ProcessInspector,
        managed: &ManagedRoots<'_>,
        helpers: &[HelperRoot],
    ) -> Result<(), CallerUnverified> {
        if self.privileged_used {
            self.invalidate(Refusal::Spent);
            return Err(CallerUnverified);
        }
        let result = self.revalidate_with_helpers(inspector, managed, helpers);
        self.privileged_used = !managed.retrying();
        result
    }
}
