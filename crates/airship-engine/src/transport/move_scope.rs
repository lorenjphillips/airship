use super::{Error, Result};
use airship_protocol::{CommandId, ipc::DelegatedRequest};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use airship_protocol::ipc::MoveJobScope as MoveScope;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chunk {
    pub offset: u64,
    pub total: u64,
    pub sha256: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Body {
    pub scope: MoveScope,
    pub payload: Value,
    pub chunk: Option<Chunk>,
}

fn token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn is_host_operation(command: CommandId) -> bool {
    matches!(
        command,
        CommandId::InternalMoveReserve
            | CommandId::InternalMoveExport
            | CommandId::InternalMoveSend
            | CommandId::InternalMoveRecv
            | CommandId::InternalMovePrepare
            | CommandId::InternalMoveFence
            | CommandId::InternalMoveCommit
            | CommandId::InternalMoveRelease
            | CommandId::InternalMoveFinalize
            | CommandId::InternalMoveAbort
            | CommandId::InternalMoveRollback
            | CommandId::InternalMoveCancel
            | CommandId::InternalMoveGc
    )
}

pub fn admit(request: &DelegatedRequest) -> Result<Body> {
    if !is_host_operation(request.invocation.command) {
        return Err(Error::Delegation);
    }
    let text = request.body.as_deref().ok_or(Error::Delegation)?;
    if text.len() > airship_protocol::ipc::bulk::TEXT_LIMIT {
        return Err(Error::Codec);
    }
    let body: Body = serde_json::from_str(text).map_err(|_| Error::Codec)?;
    let scope = &body.scope;
    if let airship_protocol::ipc::DelegatedPrincipal::MoveJob {
        scope: job,
        origin_host,
    } = &request.caller.principal
    {
        if job != scope
            || origin_host != &request.binding.origin.identity.host
            || origin_host != &scope.source
            || request.binding.origin.generation != scope.source_generation
        {
            return Err(Error::Delegation);
        }
    }
    if [
        &scope.move_id,
        &scope.unit,
        &scope.source,
        &scope.destination,
        &scope.source_generation,
        &scope.destination_generation,
    ]
    .iter()
    .any(|value| !token(value))
        || scope.driver_epoch == 0
        || scope.phase_epoch == 0
        || scope.driver_epoch > i64::MAX as u64
        || scope.phase_epoch > i64::MAX as u64
        || request
            .invocation
            .arguments
            .get("id")
            .and_then(Value::as_str)
            != Some(scope.move_id.as_str())
        || request
            .scope
            .unit
            .as_ref()
            .is_some_and(|unit| unit != &scope.unit)
    {
        return Err(Error::Delegation);
    }
    let required_role = match request.invocation.command {
        CommandId::InternalMoveExport
        | CommandId::InternalMoveSend
        | CommandId::InternalMoveFence
        | CommandId::InternalMoveRelease
        | CommandId::InternalMoveRollback
        | CommandId::InternalMoveCancel => Some("source"),
        CommandId::InternalMoveReserve
        | CommandId::InternalMoveRecv
        | CommandId::InternalMovePrepare
        | CommandId::InternalMoveCommit
        | CommandId::InternalMoveFinalize
        | CommandId::InternalMoveAbort => Some("destination"),
        _ => None,
    };
    if required_role.is_some_and(|role| role != scope.role) {
        return Err(Error::Delegation);
    }
    let (host, generation) = match scope.role.as_str() {
        "source" => (&scope.source, &scope.source_generation),
        "destination" => (&scope.destination, &scope.destination_generation),
        _ => return Err(Error::Delegation),
    };
    if host != &request.scope.host
        || host != &request.binding.destination.identity.host
        || generation != &request.binding.destination.generation
    {
        return Err(Error::Generation);
    }
    if scope
        .manifest_sha256
        .as_ref()
        .is_some_and(|value| !digest(value))
    {
        return Err(Error::Delegation);
    }
    if matches!(
        request.invocation.command,
        CommandId::InternalMoveSend
            | CommandId::InternalMoveRecv
            | CommandId::InternalMovePrepare
            | CommandId::InternalMoveFence
            | CommandId::InternalMoveCommit
            | CommandId::InternalMoveRelease
            | CommandId::InternalMoveFinalize
    ) && scope.manifest_sha256.is_none()
    {
        return Err(Error::Delegation);
    }
    if let Some(chunk) = &body.chunk {
        if !matches!(
            request.invocation.command,
            CommandId::InternalMoveSend | CommandId::InternalMoveRecv
        ) || (chunk.bytes.is_empty() && (chunk.total != 0 || chunk.offset != 0))
            || chunk.bytes.len() > 128 * 1024
            || chunk.total > 500 * 1024 * 1024
            || chunk
                .offset
                .checked_add(chunk.bytes.len() as u64)
                .is_none_or(|end| end > chunk.total)
            || !digest(&chunk.sha256)
            || crate::operations::hash(&chunk.bytes) != chunk.sha256
        {
            return Err(Error::Delegation);
        }
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use airship_protocol::ipc::{
        CallerBinding, ChannelBinding, DelegatedPrincipal, DelegatedRestrictions, Endpoint,
        HostHome, Invocation, ProcessStart, RequestKey, TargetScope,
    };
    use serde_json::json;

    fn request() -> DelegatedRequest {
        let body = Body {
            scope: MoveScope {
                move_id: "mv-fixture".into(),
                unit: "unit-fixture".into(),
                source: "source".into(),
                destination: "destination".into(),
                source_generation: "source-generation".into(),
                destination_generation: "destination-generation".into(),
                driver_epoch: 1,
                phase_epoch: 1,
                role: "destination".into(),
                manifest_sha256: Some("a".repeat(64)),
            },
            payload: json!({}),
            chunk: Some(Chunk {
                offset: 0,
                total: 3,
                sha256: crate::operations::hash(b"abc"),
                bytes: b"abc".to_vec(),
            }),
        };
        DelegatedRequest {
            binding: ChannelBinding {
                origin: Endpoint {
                    identity: HostHome {
                        host: "source".into(),
                        home: "source-home".into(),
                    },
                    generation: "source-generation".into(),
                },
                destination: Endpoint {
                    identity: HostHome {
                        host: "destination".into(),
                        home: "destination-home".into(),
                    },
                    generation: "destination-generation".into(),
                },
                connection_id: "connection".into(),
                minor: 0,
            },
            sequence: 1,
            scope: TargetScope {
                host: "destination".into(),
                unit: Some("unit-fixture".into()),
            },
            remaining_ms: 1000,
            hop_count: 1,
            caller: CallerBinding {
                principal: DelegatedPrincipal::External {
                    origin_host: "source".into(),
                    boot_id: "fixture".into(),
                    pid: 1,
                    uid: 1,
                    start: ProcessStart::Linux { ticks: 1 },
                },
                restrictions: DelegatedRestrictions::default(),
                evidence_digest: "evidence".into(),
                policy_revision: 1,
            },
            request_key: RequestKey {
                random: "c".repeat(32),
                issued_at: 1000,
            },
            invocation: Invocation {
                command: CommandId::InternalMoveRecv,
                arguments: json!({"id":"mv-fixture"})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
                options: Default::default(),
            },
            body: serde_json::to_string(&body).ok(),
            request_hash: String::new(),
        }
    }

    #[test]
    fn scopes_bind_the_role_generation_manifest_and_transfer_bytes() -> Result<()> {
        let mut request = request();
        admit(&request)?;
        request.binding.destination.generation = "restored-generation".into();
        assert!(admit(&request).is_err());
        request.binding.destination.generation = "destination-generation".into();
        let mut body: Body = serde_json::from_str(request.body.as_deref().ok_or(Error::Codec)?)
            .map_err(|_| Error::Codec)?;
        if let Some(chunk) = &mut body.chunk {
            chunk.bytes[0] = b'x';
        }
        request.body = Some(serde_json::to_string(&body).map_err(|_| Error::Codec)?);
        assert!(admit(&request).is_err());
        body.chunk = None;
        body.scope.manifest_sha256 = None;
        request.body = Some(serde_json::to_string(&body).map_err(|_| Error::Codec)?);
        assert!(admit(&request).is_err());
        Ok(())
    }
}
