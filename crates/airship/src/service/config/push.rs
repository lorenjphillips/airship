use super::*;

pub(super) fn stale_message(
    prefix: &str,
    reasons: &std::collections::BTreeMap<String, ErrorRecord>,
) -> String {
    format!(
        "{prefix}; {}",
        reasons
            .iter()
            .map(|(host, failure)| format!("{host}: {} ({})", failure.message, failure.code))
            .collect::<Vec<_>>()
            .join("; ")
    )
}

pub(in crate::service) async fn push_pending(
    service: &Service,
    caller: &mut VerifiedCaller,
    retry: bool,
) -> Result<(Vec<String>, Vec<String>), ErrorRecord> {
    let (pushed, stale, _) = push_pending_detailed(service, caller, retry, None).await?;
    Ok((pushed, stale))
}

pub(in crate::service) async fn push_approved(
    service: &Service,
    caller: &mut VerifiedCaller,
    limit: Duration,
) -> Result<Vec<String>, ErrorRecord> {
    let deadline = tokio::time::Instant::now() + limit;
    let mut own = None;
    let caller = if settings::delegated(caller) {
        own.insert(settings::service_caller(service).await?)
    } else {
        caller
    };
    let (pushed, _, _) = push_pending_detailed(service, caller, false, Some(deadline)).await?;
    Ok(pushed)
}

pub(super) async fn push_pending_detailed(
    service: &Service,
    caller: &mut VerifiedCaller,
    retry: bool,
    deadline: Option<tokio::time::Instant>,
) -> Result<
    (
        Vec<String>,
        Vec<String>,
        std::collections::BTreeMap<String, ErrorRecord>,
    ),
    ErrorRecord,
> {
    let delegated = settings::delegated(caller);
    let rows = control(
        service,
        if retry {
            airship_engine::config::control::Request::RetryPush
        } else {
            airship_engine::config::control::Request::PendingPush
        },
    )
    .await?;
    let mut pushed = Vec::new();
    let mut stale = Vec::new();
    let mut reasons = std::collections::BTreeMap::new();
    for row in rows
        .as_array()
        .into_iter()
        .flatten()
        .take(if retry { 1 } else { 64 })
    {
        let host = row["host"]
            .as_str()
            .ok_or_else(|| error("internal", "pending push host missing"))?;
        let digest = row["digest"]
            .as_str()
            .ok_or_else(|| error("internal", "pending push digest missing"))?;
        let deferred = if delegated {
            Some(error(
                "delegation_invalid",
                "a delegated request cannot push to other hosts; the controller will retry",
            ))
        } else if deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
            Some(error("timeout", "push deferred to the controller's retry"))
        } else {
            None
        };
        if let Some(failure) = deferred {
            reasons.insert(host.into(), failure);
            stale.push(host.into());
            continue;
        }
        let attempt = control(
            service,
            airship_engine::config::control::Request::PushAttempt {
                host: host.into(),
                digest: digest.into(),
            },
        )
        .await;
        if let Err(failure) = attempt {
            reasons.insert(host.into(), failure);
            stale.push(host.into());
            continue;
        }
        let invocation = Invocation {
            command: CommandId::InternalHostApply,
            arguments: Default::default(),
            options: Default::default(),
        };
        let body = row["body"].as_str().map(String::from);
        let sent = remote(service, caller, invocation, host, body);
        let result = match deadline {
            Some(deadline) => tokio::time::timeout_at(deadline, sent)
                .await
                .unwrap_or_else(|_| Err(error("timeout", "host did not confirm in time"))),
            None => sent.await,
        };
        let result = match result {
            Ok(data) if data["digest"] == digest => {
                control(
                    service,
                    airship_engine::config::control::Request::PushAcknowledged {
                        host: host.into(),
                        digest: digest.into(),
                    },
                )
                .await
            }
            Ok(_) => Err(error(
                "delegation_invalid",
                "host publication digest was not acknowledged",
            )),
            Err(failure) => Err(failure),
        };
        match result {
            Ok(_) => pushed.push(host.into()),
            Err(failure) => {
                reasons.insert(host.into(), failure);
                stale.push(host.into());
            }
        }
    }
    Ok((pushed, stale, reasons))
}
