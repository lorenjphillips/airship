use super::{Error, ForwardRequest, Result};
use crate::identity::{VerificationEvidence, VerifiedCaller};
use airship_protocol::{
    CommandId,
    ipc::{
        CallerBinding, ChannelBinding, DelegatedPrincipal, DelegatedRequest, DelegatedRestrictions,
        Invocation,
    },
};

pub fn plain(invocation: &Invocation, target: &str) -> bool {
    invocation.command == CommandId::Doctor
        && invocation.arguments.is_empty()
        && invocation
            .options
            .iter()
            .all(|(key, value)| match key.as_str() {
                "host" => value.as_str() == Some(target),
                "json" => value == true,
                _ => false,
            })
}

pub fn peer_target(request: &DelegatedRequest) -> Option<String> {
    if request.invocation.command != CommandId::HostCheck
        || request.hop_count != 1
        || request.body.is_some()
        || matches!(
            request.caller.principal,
            DelegatedPrincipal::DoctorProbe { .. }
        )
        || request.invocation.arguments.keys().any(|key| key != "id")
        || request
            .invocation
            .options
            .keys()
            .any(|key| !["host", "json"].contains(&key.as_str()))
    {
        return None;
    }
    request
        .invocation
        .arguments
        .get("id")
        .and_then(serde_json::Value::as_str)
        .filter(|target| {
            crate::config::valid_id(target) && *target != request.binding.destination.identity.host
        })
        .map(String::from)
}

pub fn forward_binding(
    caller: &VerifiedCaller,
    binding: &ChannelBinding,
    request: &ForwardRequest,
) -> Result<CallerBinding> {
    let VerificationEvidence::Delegated(evidence) = caller.verification_evidence() else {
        return Err(Error::Delegation);
    };
    let (target, remaining) = evidence.doctor_peer().map_err(|_| Error::Delegation)?;
    if evidence.binding().destination != binding.origin
        || target != binding.destination.identity.host
        || request.scope.unit.is_some()
        || request.scope.host != target
        || request.body.is_some()
        || request.remaining > remaining
        || !plain(&request.invocation, target)
    {
        return Err(Error::Delegation);
    }
    Ok(CallerBinding {
        principal: DelegatedPrincipal::DoctorProbe {
            origin_host: binding.origin.identity.host.clone(),
            requester: evidence.binding().origin.identity.clone(),
        },
        restrictions: DelegatedRestrictions {
            capabilities: Some(Default::default()),
            oneshot: true,
            read_only: true,
        },
        evidence_digest: evidence.original_evidence_digest().into(),
        policy_revision: request.policy_revision,
    })
}

pub fn admit(request: &DelegatedRequest) -> Result<()> {
    let DelegatedPrincipal::DoctorProbe {
        origin_host,
        requester,
    } = &request.caller.principal
    else {
        return Err(Error::Delegation);
    };
    if origin_host != &request.binding.origin.identity.host
        || !crate::config::valid_id(&requester.host)
        || !std::path::Path::new(&requester.home).is_absolute()
        || request.hop_count != 1
        || request.scope.unit.is_some()
        || request.scope.host != request.binding.destination.identity.host
        || request.body.is_some()
        || !request.caller.restrictions.read_only
        || !request.caller.restrictions.oneshot
        || request
            .caller
            .restrictions
            .capabilities
            .as_ref()
            .is_none_or(|caps| !caps.is_empty())
        || !plain(&request.invocation, &request.scope.host)
    {
        return Err(Error::Delegation);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn terminal_probe_rejects_every_doctor_effect_and_recursion_flag() {
        let mut invocation = Invocation {
            command: CommandId::Doctor,
            arguments: Default::default(),
            options: Default::default(),
        };
        invocation.options.insert("host".into(), json!("box-c"));
        assert!(plain(&invocation, "box-c"));
        for flag in ["mesh", "repair", "canary", "live", "strict", "dry_run"] {
            invocation.arguments.insert(flag.into(), json!(true));
            assert!(!plain(&invocation, "box-c"));
            invocation.arguments.clear();
            invocation.options.insert(flag.into(), json!(true));
            assert!(!plain(&invocation, "box-c"));
            invocation.options.remove(flag);
        }
        invocation.command = CommandId::HostCheck;
        assert!(!plain(&invocation, "box-c"));
    }
}
