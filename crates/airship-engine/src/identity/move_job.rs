use super::*;
use crate::{
    moves::{self, Record, Reply, Request, Role},
    storage::Writer,
};
use airship_protocol::{CommandId, ipc::MoveJobScope};

fn scope(record: &Record, role: Role) -> MoveJobScope {
    MoveJobScope {
        move_id: record.binding.id.clone(),
        unit: record.binding.unit.clone(),
        source: record.binding.source.clone(),
        destination: record.binding.destination.clone(),
        source_generation: record.binding.source_generation.clone(),
        destination_generation: record.binding.destination_generation.clone(),
        driver_epoch: record.driver.epoch,
        phase_epoch: record.revision,
        role: if role == Role::Source {
            "source"
        } else {
            "destination"
        }
        .into(),
        manifest_sha256: record.manifest_sha256.clone(),
    }
}

pub async fn move_job(
    writer: &Writer,
    id: &str,
    role: Role,
) -> Result<VerifiedCaller, CallerUnverified> {
    let Reply::Record(record) = moves::request(
        writer,
        Request::Read {
            id: id.into(),
            role: Role::Source,
        },
    )
    .await
    .map_err(|_| CallerUnverified)?
    else {
        return Err(CallerUnverified);
    };
    if record.driver.host != record.binding.source
        || record.driver.service_generation != record.binding.source_generation
    {
        return Err(CallerUnverified);
    }
    let scope = scope(&record, role);
    Ok(VerifiedCaller {
        origin_host: record.driver.host.clone(),
        principal: Principal::MoveJob {
            scope: scope.clone(),
        },
        evidence: VerificationEvidence::MoveJob(scope),
        restrictions: Restrictions::default(),
        roots: Vec::new(),
        privileged_used: false,
        helper: None,
        served: None,
        refusal: None,
    })
}

pub async fn revalidate_move_job(
    writer: &Writer,
    caller: &VerifiedCaller,
    command: CommandId,
    body: Option<&str>,
) -> Result<(), CallerUnverified> {
    let VerificationEvidence::MoveJob(expected) = caller.verification_evidence() else {
        return Err(CallerUnverified);
    };
    if !crate::transport::move_scope::is_host_operation(command) {
        return Err(CallerUnverified);
    }
    let body: crate::transport::move_scope::Body =
        serde_json::from_str(body.ok_or(CallerUnverified)?).map_err(|_| CallerUnverified)?;
    let Reply::Record(record) = moves::request(
        writer,
        Request::Read {
            id: expected.move_id.clone(),
            role: Role::Source,
        },
    )
    .await
    .map_err(|_| CallerUnverified)?
    else {
        return Err(CallerUnverified);
    };
    let role = match expected.role.as_str() {
        "source" => Role::Source,
        "destination" => Role::Destination,
        _ => return Err(CallerUnverified),
    };
    if scope(&record, role) != *expected
        || body.scope != *expected
        || record.driver.host != caller.origin_host
        || record.driver.service_generation != record.binding.source_generation
    {
        return Err(CallerUnverified);
    }
    Ok(())
}
