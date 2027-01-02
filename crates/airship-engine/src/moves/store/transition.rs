use super::*;

fn destination_proof(
    transaction: &Transaction<'_>,
    record: &Record,
    proof: &DestinationProof,
    abort: bool,
) -> Result<()> {
    if proof.binding != record.binding
        || record.manifest_sha256.as_ref() != Some(&proof.manifest_sha256)
        || proof.destination_revision == 0
    {
        return Err(Error::Refused);
    }
    let destination = authoritative(transaction, &record.binding.id, Role::Destination)?;
    if destination.binding != record.binding
        || destination.revision < proof.destination_revision
        || destination.manifest_sha256 != record.manifest_sha256
    {
        return Err(Error::Refused);
    }
    if abort {
        if !matches!(proof.state, State::Aborted | State::Expired)
            || destination.state != proof.state
            || !proof.process_stopped
        {
            return Err(Error::Refused);
        }
    } else if !matches!(
        proof.state,
        State::Verified | State::Live | State::Committed
    ) || !matches!(
        destination.state,
        State::Verified | State::Live | State::Committed
    ) {
        return Err(Error::Refused);
    }
    Ok(())
}

pub(super) fn transition(
    transaction: &Transaction<'_>,
    record: &mut Record,
    step: &Step,
) -> Result<()> {
    if !record.state.permits(step.to) || step.to.role() != record.role {
        return Err(Error::InvalidRequest("move_transition"));
    }
    if matches!(
        step.to,
        State::Frozen | State::Snapshotted | State::Committing
    ) {
        crate::units::move_conversation::capture(transaction, record, true)?;
    }
    match (step.to, &step.evidence) {
        (State::Frozen, Evidence::Frozen(proof)) if frozen(proof, &record.binding) => {
            record.freeze = Some(proof.clone());
        }
        (State::Snapshotted | State::Staged, Evidence::Manifest { sha256, freeze })
            if digest(sha256) && frozen(freeze, &record.binding) =>
        {
            if step.to == State::Snapshotted && record.freeze.as_ref() != Some(freeze) {
                return Err(Error::Refused);
            }
            record.freeze = Some(freeze.clone());
            record.manifest_sha256 = Some(sha256.clone());
        }
        (
            State::Prepared,
            Evidence::Prepared {
                workspace_digest,
                created,
            },
        ) if digest(workspace_digest)
            && created.len() <= 10000
            && record.freeze.is_some()
            && record.manifest_sha256.is_some() => {}
        (State::Committing, Evidence::None) => {
            let manifest = record.manifest_sha256.clone().ok_or(Error::Refused)?;
            if record.freeze.is_none() {
                return Err(Error::Refused);
            }
            record.fence = Some(FenceProof {
                binding: record.binding.clone(),
                manifest_sha256: manifest,
                source_revision: record.revision + 1,
                driver_epoch: record.driver.epoch,
            });
        }
        (State::Starting, Evidence::Fence(proof)) => {
            let reserved: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM move_reservations WHERE move_id=?1 AND expires_at>?2)",
                params![record.binding.id, db(record.updated)?],
                |row| row.get(0),
            )?;
            if !reserved {
                return Err(Error::Refused);
            }
            let source = authoritative(transaction, &record.binding.id, Role::Source)?;
            if source.state != State::Committing
                || source.binding != record.binding
                || source.fence.as_ref() != Some(proof)
                || record.manifest_sha256.as_ref() != Some(&proof.manifest_sha256)
            {
                return Err(Error::Refused);
            }
            record.fence = Some(proof.clone());
            let launch = step
                .launch_id
                .as_ref()
                .filter(|id| token(id))
                .ok_or(Error::InvalidRequest("move_launch"))?;
            record.destination_launch = Some(launch.clone());
        }
        (
            State::Verified,
            Evidence::Verified {
                launch,
                session_id,
                receipt,
            },
        ) if token(launch)
            && record.destination_launch.as_ref() == Some(launch)
            && token(receipt)
            && record.fence.is_some()
            && session_id.as_ref().is_none_or(|id| token(id)) =>
        {
            let expected = record
                .spec
                .get("destination_session_id")
                .or_else(|| record.spec.get("session_id"))
                .and_then(Value::as_str);
            if expected.is_some() && expected != session_id.as_deref() {
                return Err(Error::Refused);
            }
            record.verified_launch = Some(launch.clone());
            record.session_id = session_id.clone();
        }
        (
            State::Live,
            Evidence::Continuation {
                launch,
                session,
                attempt: input_id,
                receipt,
                reason,
            },
        ) => {
            let saved = attempt(transaction, &step.key)?.ok_or(Error::Refused)?;
            let source = authoritative(transaction, &record.binding.id, Role::Source)?;
            let live = transaction.query_row(
    "SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND session_id=?3 AND phase='live' AND closed IS NULL)",
    params![record.binding.unit, launch, session], |row| row.get::<_, bool>(0))?;
            if record.role != Role::Destination
                || record.state != State::Verified
                || step.key.phase != Phase::Go
                || record.verified_launch.as_ref() != Some(launch)
                || record.session_id.as_ref() != Some(session)
                || source.state != State::Committing
                || source.binding != record.binding
                || source.fence.is_none()
                || source.fence != record.fence
                || !matches!(&saved.step.evidence, Evidence::GoPrepared { launch: original, session: id, .. } if original == launch && id == session)
                || !live
            {
                return Err(Error::Refused);
            }
            let input = crate::delivery::store::move_attempt(transaction, &step.key)?;
            if input.as_ref().map(|input| &input.id) != input_id.as_ref() {
                return Err(Error::Refused);
            }
            if let Some(receipt) = receipt {
                let native = transaction.query_row(
    "SELECT EXISTS(SELECT 1 FROM delivery_native_receipts WHERE attempt=?1 AND native_id=?2 AND session=?3)",
    params![input_id, receipt, session], |row| row.get::<_, bool>(0))?;
                if reason.is_some()
                    || !token(receipt)
                    || input.as_ref().is_none_or(|input| !input.confirmed)
                    || !native
                {
                    return Err(Error::Refused);
                }
            } else if reason
                .as_ref()
                .is_none_or(|reason| reason.is_empty() || reason.len() > 4096)
                || input
                    .as_ref()
                    .is_some_and(|input| input.confirmed || !input.receipt_closed)
            {
                return Err(Error::Refused);
            }
            record.report["continuation"] = serde_json::json!({"status":if receipt.is_some() {"delivered"} else if input.as_ref().is_some_and(|input| input.input_stage == Some(crate::delivery::InputStage::NotAttempted)) {"not_attempted"} else {"unknown"},"attempt":input_id,"receipt":receipt,"reason":reason});
        }
        (State::Live, Evidence::Delivered { attempt, receipt })
            if token(attempt) && token(receipt) => {}
        (State::Released, Evidence::Destination(proof)) => {
            destination_proof(transaction, record, proof, false)?
        }
        (State::RollingBack, Evidence::Destination(proof)) if record.state == State::Committing => {
            destination_proof(transaction, record, proof, true)?;
        }
        (State::RollingBack, Evidence::ForcedDestinationDown { host })
            if matches!(
                record.state,
                State::Frozen | State::Snapshotted | State::Committing
            ) && host == &record.binding.destination
                && record.binding.source != record.binding.destination =>
        {
            record.report["forced_dest_down"] = Value::String(host.clone());
            record.report["losing_copy"] = Value::String(host.clone());
            record.report["reconciliation"] = serde_json::json!({"status":"pending"});
        }
        (State::RollingBack, Evidence::None)
            if matches!(record.state, State::Frozen | State::Snapshotted) => {}
        (State::RolledBack, Evidence::Restored { launch, receipt })
            if token(launch) && token(receipt) => {}
        (
            State::Aborted,
            Evidence::Stopped {
                launch,
                process_identity,
            },
        ) if record.state == State::Starting
            && record.destination_launch.as_ref() == Some(launch)
            && token(launch)
            && token(process_identity) => {}
        (State::Aborted, Evidence::None) if record.state != State::Starting => {}
        (State::Expired, Evidence::None)
            if record
                .expires
                .is_some_and(|expires| expires <= record.updated) => {}
        (State::Quiescing, Evidence::Delivered { attempt, receipt })
            if token(attempt) && token(receipt) => {}
        (State::Quiescing | State::Cancelled | State::Committed, Evidence::None) => {}
        _ => return Err(Error::InvalidRequest("move_proof")),
    }
    if step.to == State::RollingBack
        && let Ok(destination) = authoritative(transaction, &record.binding.id, Role::Destination)
        && destination.failed_phase.is_some()
    {
        record.failed_phase = destination.failed_phase;
        record.error = destination.error;
        record.hint = destination.hint;
    }
    record.state = step.to;
    record.wait_reason = None;
    Ok(())
}

pub(crate) fn finish(transaction: &Transaction<'_>, record: &Record, now: u64) -> Result<()> {
    use crate::units::move_hooks;

    if record.role == Role::Source && record.state.terminal() {
        crate::units::steps::release_hold(
            transaction,
            &record.binding.unit,
            &record.binding.id,
            now,
        )?;
    }
    match record.state {
        State::Released => move_hooks::release_source(transaction, record, now)?,
        State::Committed if record.binding.source != record.binding.destination => {
            move_hooks::imports::commit(transaction, &record.binding, now)?;
        }
        State::Aborted | State::Expired if record.role == Role::Destination => {
            move_hooks::abort_destination(transaction, record, now)?;
        }
        _ => {}
    }
    transaction.execute(
        "DELETE FROM move_unit_leases WHERE move_id=?1 AND role=?2",
        params![record.binding.id, record.role.key()],
    )?;
    if record.role == Role::Destination {
        transaction.execute(
            "DELETE FROM move_reservations WHERE move_id=?1",
            [&record.binding.id],
        )?;
    }
    Ok(())
}
