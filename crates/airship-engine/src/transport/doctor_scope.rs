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

#[cfg(test)]
mod delegation_tests {
    use super::*;
    use crate::{
        identity::{self, Restrictions},
        paths::Paths,
        transport::{DelegatedCaller, Enrollment, ServiceIdentity, TrustStore},
    };
    use airship_protocol::ipc::{Endpoint, HostHome, ProcessStart, RequestKey, TargetScope};
    use serde_json::json;
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, MetadataExt},
        path::PathBuf,
        time::{Duration, Instant},
    };

    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn verified_worker_can_issue_only_one_terminal_probe_for_the_original_peer()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture(std::env::temp_dir().join(format!(
            "airship-doctor-scope-{}",
            crate::operations::random_hex(12)?
        )));
        fs::DirBuilder::new().mode(0o700).create(&fixture.0)?;
        let uid = fs::metadata(&fixture.0)?.uid();
        let a = ServiceIdentity::generate(
            &Paths::resolve(&fixture.0.join("a"), uid)?,
            "box-a",
            "generation-a",
        )?;
        let b = ServiceIdentity::generate(
            &Paths::resolve(&fixture.0.join("b"), uid)?,
            "box-b",
            "generation-b",
        )?;
        let c = ServiceIdentity::generate(
            &Paths::resolve(&fixture.0.join("c"), uid)?,
            "box-c",
            "generation-c",
        )?;
        let tb = TrustStore::new(&b);
        tb.enroll(Enrollment {
            endpoint: a.endpoint().clone(),
            certificate: a.certificate(),
        })?;
        let authority = tb.lease(&b, &a.endpoint().identity)?;
        let mut request = DelegatedRequest {
            binding: ChannelBinding {
                origin: a.endpoint().clone(),
                destination: b.endpoint().clone(),
                connection_id: "a".repeat(32),
                minor: 0,
            },
            sequence: 1,
            scope: TargetScope {
                host: "box-b".into(),
                unit: None,
            },
            remaining_ms: 5000,
            hop_count: 1,
            caller: CallerBinding {
                principal: DelegatedPrincipal::External {
                    origin_host: "box-a".into(),
                    boot_id: "fixture-boot".into(),
                    pid: 20,
                    uid,
                    start: ProcessStart::Linux { ticks: 1 },
                },
                restrictions: DelegatedRestrictions::default(),
                evidence_digest: "b".repeat(64),
                policy_revision: 0,
            },
            request_key: RequestKey {
                random: "c".repeat(32),
                issued_at: 1,
            },
            invocation: Invocation {
                command: CommandId::HostCheck,
                arguments: serde_json::Map::from_iter([("id".into(), json!("box-c"))]),
                options: Default::default(),
            },
            body: None,
            request_hash: String::new(),
        };
        request.request_hash = crate::transport::request_hash(&request)?;
        let original = DelegatedCaller {
            request,
            authority,
            expires: Instant::now() + Duration::from_secs(5),
        };
        let caller = identity::verify_delegate(&original, &Restrictions::default())?;
        let channel = ChannelBinding {
            origin: b.endpoint().clone(),
            destination: c.endpoint().clone(),
            connection_id: "d".repeat(32),
            minor: 0,
        };
        let mut forward = ForwardRequest {
            invocation: Invocation {
                command: CommandId::Doctor,
                arguments: Default::default(),
                options: Default::default(),
            },
            body: None,
            request_key: RequestKey {
                random: "e".repeat(32),
                issued_at: 1,
            },
            scope: TargetScope {
                host: "box-c".into(),
                unit: None,
            },
            remaining: Duration::from_millis(100),
            policy_revision: 0,
        };
        let scoped = forward_binding(&caller, &channel, &forward)?;
        assert!(
            matches!(&scoped.principal,DelegatedPrincipal::DoctorProbe {origin_host,requester} if origin_host=="box-b" && requester==&a.endpoint().identity)
        );
        forward
            .invocation
            .arguments
            .insert("repair".into(), json!(true));
        assert!(forward_binding(&caller, &channel, &forward).is_err());
        forward.invocation.arguments.clear();
        let wrong = ChannelBinding {
            destination: Endpoint {
                identity: HostHome {
                    host: "box-d".into(),
                    home: "/fixture/d".into(),
                },
                generation: "generation-d".into(),
            },
            ..channel.clone()
        };
        assert!(forward_binding(&caller, &wrong, &forward).is_err());
        let tc = TrustStore::new(&c);
        tc.enroll(Enrollment {
            endpoint: b.endpoint().clone(),
            certificate: b.certificate(),
        })?;
        let terminal = DelegatedCaller {
            request: DelegatedRequest {
                binding: channel,
                sequence: 1,
                scope: forward.scope.clone(),
                remaining_ms: 100,
                hop_count: 1,
                caller: scoped,
                request_key: forward.request_key.clone(),
                invocation: forward.invocation.clone(),
                body: None,
                request_hash: String::new(),
            },
            authority: tc.lease(&c, &b.endpoint().identity)?,
            expires: Instant::now() + Duration::from_secs(1),
        };
        admit(&terminal.request)?;
        let restricted = identity::verify_delegate(&terminal, &Restrictions::default())?;
        assert!(!restricted.verified());
        assert!(restricted.restrictions().read_only);
        assert!(crate::operations::Authorization::for_caller(&restricted, true, None).is_err());
        assert!(forward_binding(&restricted, &wrong, &forward).is_err());
        let mut mutated = terminal.request.clone();
        mutated.invocation.command = CommandId::HostCheck;
        assert!(admit(&mutated).is_err());
        mutated = terminal.request.clone();
        mutated.caller.restrictions.read_only = false;
        assert!(admit(&mutated).is_err());
        mutated = terminal.request.clone();
        mutated.body = Some("{}".into());
        assert!(admit(&mutated).is_err());
        assert!(peer_target(&terminal.request).is_none());
        Ok(())
    }
}
