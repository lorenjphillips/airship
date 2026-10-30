use super::{Error, Result};
use airship_protocol::{
    CommandId,
    ipc::{Invocation, MAX_SECRET_INPUT, SecretInput},
};

pub fn accepts(invocation: &Invocation) -> bool {
    matches!(
        invocation.command,
        CommandId::ProvidersAdd | CommandId::ProvidersKey
    ) && invocation
        .arguments
        .get("stdin")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
        && invocation
            .options
            .get("dry_run")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
}

pub fn encode(invocation: &Invocation, secret: Option<&SecretInput>) -> Result<Option<String>> {
    secret
        .map(|secret| {
            if !accepts(invocation) {
                return Err(Error::Delegation);
            }
            serde_json::to_string(secret).map_err(|_| Error::Codec)
        })
        .transpose()
}

pub fn decode(invocation: &Invocation, body: Option<&str>) -> Result<Option<SecretInput>> {
    body.map(|body| {
        if !accepts(invocation) || body.len() > MAX_SECRET_INPUT * 6 + 2 {
            return Err(Error::Delegation);
        }
        serde_json::from_str(body).map_err(|_| Error::Codec)
    })
    .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn delegated_provider_input_uses_the_same_bounds_and_debug_redaction() -> Result<()> {
        let mut invocation = Invocation {
            command: CommandId::ProvidersKey,
            arguments: Default::default(),
            options: Default::default(),
        };
        invocation.arguments.insert("stdin".into(), json!(true));
        let secret =
            SecretInput::new("synthetic-private-value".into()).map_err(|_| Error::Codec)?;
        let body = encode(&invocation, Some(&secret))?;
        let decoded = decode(&invocation, body.as_deref())?;
        assert_eq!(decoded, Some(secret));
        assert!(!format!("{decoded:?}").contains("synthetic-private-value"));
        assert!(
            decode(
                &invocation,
                Some(&json!("x".repeat(MAX_SECRET_INPUT + 1)).to_string())
            )
            .is_err()
        );
        assert!(decode(&invocation, Some("\"line\\nbreak\"")).is_err());
        assert!(decode(&invocation, Some("{}")).is_err());
        invocation.options.insert("dry_run".into(), json!(true));
        assert!(decode(&invocation, body.as_deref()).is_err());
        invocation.command = CommandId::Status;
        assert!(decode(&invocation, body.as_deref()).is_err());
        Ok(())
    }
}

#[cfg(test)]
mod hash_tests {
    use super::*;
    use airship_protocol::ipc::*;
    use serde_json::json;

    #[test]
    fn secret_bytes_never_enter_the_request_hash_or_debug_output() -> Result<()> {
        let endpoint = |host: &str| Endpoint {
            identity: HostHome {
                host: host.into(),
                home: format!("/fixture/{host}"),
            },
            generation: format!("generation-{host}"),
        };
        let mut invocation = Invocation {
            command: CommandId::ProvidersKey,
            arguments: Default::default(),
            options: Default::default(),
        };
        invocation.arguments.insert("id".into(), json!("sample"));
        invocation.arguments.insert("stdin".into(), json!(true));
        let mut request = DelegatedRequest {
            binding: ChannelBinding {
                origin: endpoint("box-a"),
                destination: endpoint("box-b"),
                connection_id: "a".repeat(32),
                minor: 1,
            },
            sequence: 1,
            scope: TargetScope {
                host: "box-b".into(),
                unit: None,
            },
            remaining_ms: 30000,
            hop_count: 1,
            caller: CallerBinding {
                principal: DelegatedPrincipal::External {
                    origin_host: "box-a".into(),
                    boot_id: "synthetic-boot".into(),
                    pid: 20,
                    uid: 501,
                    start: ProcessStart::Linux { ticks: 10 },
                },
                restrictions: DelegatedRestrictions::default(),
                evidence_digest: "b".repeat(64),
                policy_revision: 0,
            },
            request_key: RequestKey {
                random: "c".repeat(32),
                issued_at: 1,
            },
            invocation,
            body: Some(json!("synthetic-first-value").to_string()),
            request_hash: String::new(),
        };
        let first = crate::transport::request_hash(&request)?;
        assert!(!format!("{request:?}").contains("synthetic-first-value"));
        request.body = Some(json!("synthetic-second-value").to_string());
        assert_eq!(first, crate::transport::request_hash(&request)?);
        request.body = None;
        assert_ne!(first, crate::transport::request_hash(&request)?);
        request.body = Some(json!("x".repeat(MAX_SECRET_INPUT + 1)).to_string());
        assert!(crate::transport::request_hash(&request).is_err());
        Ok(())
    }
}
