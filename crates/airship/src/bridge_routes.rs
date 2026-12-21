#[cfg(test)]
use super::remote_tests::account_home;
use super::*;
#[cfg(not(test))]
use airship_engine::paths::account_home;

pub(super) fn map_remote_cwd(invocation: &mut Invocation) -> Result<(), ErrorRecord> {
    if matches!(invocation.command, CommandId::Lane | CommandId::LaneRun)
        && let Some(cwd) = invocation.options.get_mut("caller_cwd")
    {
        let home = account_home().map_err(|failure| error("invalid_value", failure.to_string()))?;
        lane_run::remote_cwd(cwd, &home);
    }
    Ok(())
}

pub(super) async fn attribute_lane(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &mut Invocation,
) -> Result<(), ErrorRecord> {
    if invocation.command != CommandId::Lane {
        return Ok(());
    }
    if invocation
        .arguments
        .get("ref")
        .and_then(Value::as_str)
        .is_some_and(airship_framework_default::native::checkout_relative)
    {
        return Err(error(
            "invalid_value",
            "HEAD names a commit in this checkout; pass a pushed branch, commit or PR number for another host",
        ));
    }
    invocation.options.remove("caller_name");
    if let Some(name) = units::caller_name(service, caller, invocation).await? {
        invocation.options.insert("caller_name".into(), json!(name));
    }
    Ok(())
}

pub(super) async fn resolve(
    service: &Arc<Service>,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> Result<String, ErrorRecord> {
    let selected = selection(service, invocation);
    if selected == "auto"
        && matches!(
            invocation.command,
            CommandId::Start | CommandId::Lane | CommandId::LaneRun
        )
    {
        revalidate(service, caller, invocation).await?;
        return super::super::placement::select(service, caller, invocation).await;
    }
    let spec = catalog::COMMANDS
        .iter()
        .find(|spec| spec.id == invocation.command)
        .ok_or_else(|| error("bad_args", "unknown command"))?;
    if spec.host_flag == HostFlag::Param && invocation.command != CommandId::Search
        || spec.scope == Scope::Controller
    {
        return Ok(service.host.clone());
    }
    let explicit = invocation.options.get("host").and_then(Value::as_str);
    if invocation.command == CommandId::Adopt {
        let pane = text(invocation, "pane");
        if pane.matches(':').count() >= 2
            && let Some((host, _)) = pane.split_once(':')
        {
            if explicit.is_some_and(|selected| selected != host) {
                return Err(error("bad_args", "pane host conflicts with --host"));
            }
            return Ok(host.into());
        }
    }
    let target = text(invocation, "target");
    if let Some((host, _)) = target.split_once(':') {
        if explicit.is_some_and(|selected| selected != host) {
            return Err(error("bad_args", "target host conflicts with --host"));
        }
        return Ok(selected);
    }
    if explicit.is_some() {
        return Ok(selected);
    }
    let decision = matches!(
        invocation.command,
        CommandId::DecisionsGet | CommandId::DecisionsResolve | CommandId::Answer
    ) && !text(invocation, "id").is_empty();
    let unit = !target.is_empty()
        && matches!(
            invocation.command,
            CommandId::Show
                | CommandId::Send
                | CommandId::Stop
                | CommandId::Restart
                | CommandId::Close
                | CommandId::Peek
                | CommandId::Transcript
                | CommandId::Wait
                | CommandId::Attach
                | CommandId::Interrupt
                | CommandId::Refresh
                | CommandId::Rename
                | CommandId::Set
                | CommandId::Auto
                | CommandId::QueueLs
                | CommandId::QueueCancel
                | CommandId::QueueEdit
                | CommandId::QueueReorder
        );
    if !decision && !unit {
        return Ok(selected);
    }
    let argument = if decision {
        text(invocation, "id")
    } else {
        target
    };
    let present = if decision {
        match service
            .writer
            .submit(DbRequest::ReadStatus)
            .await
            .map_err(storage_error)?
        {
            DbReply::Status(status) => status.decisions.iter().any(|row| row.id == argument),
            _ => return Err(error("internal", "unexpected discovery reply")),
        }
    } else {
        airship_engine::units::resolve_target(&units::snapshot(service).await?.units, argument)
            .is_some()
    };
    if present {
        return Ok(service.host.clone());
    }
    revalidate(service, caller, invocation).await?;
    let mut probe = Invocation {
        command: if decision {
            CommandId::DecisionsGet
        } else {
            CommandId::Show
        },
        arguments: Default::default(),
        options: Default::default(),
    };
    probe.arguments.insert(
        if decision { "id" } else { "target" }.into(),
        json!(argument),
    );
    let peer = caller
        .evidence()
        .map_err(|failure| error(failure.code(), failure.to_string()))?
        .peer;
    let principal = caller.principal().clone();
    let mut tasks = JoinSet::new();
    let permits = Arc::new(Semaphore::new(8));
    for host in Config::load(&service.home)?
        .hosts
        .into_iter()
        .filter(|host| host != &service.host)
    {
        let service = service.clone();
        let mut probe = probe.clone();
        let principal = principal.clone();
        let permits = permits.clone();
        probe.options.insert("host".into(), json!(host));
        tasks.spawn(async move {
            let result = async {
                let _permit = permits
                    .acquire_owned()
                    .await
                    .map_err(|failure| error("internal", failure.to_string()))?;
                let mut caller = identity::verify_local_with_helpers(
                    peer,
                    &NativeProcessInspector,
                    &scope(&service.host, service.uid, &service.current_roots().await?),
                    &framework::roots(&service).await?,
                )
                .map_err(|failure| error(failure.code(), failure.to_string()))?;
                if caller.principal() != &principal {
                    return Err(error("caller_unverified", "discovery caller changed"));
                }
                let key = airship_engine::operations::RequestKey::generate(now())
                    .map_err(storage_error)?;
                let (accepted, _unused) = tokio::sync::mpsc::channel(1);
                let response = forward(
                    &service,
                    &mut caller,
                    probe,
                    airship_protocol::ipc::RequestKey {
                        random: key.random,
                        issued_at: key.issued_at,
                    },
                    &host,
                    None,
                    accepted,
                )
                .await?;
                match response {
                    Message::Reply { envelope, .. } if envelope.ok => Ok(true),
                    Message::Reply { envelope, .. } => match envelope.error {
                        Some(failure)
                            if matches!(
                                failure.code.as_str(),
                                "unit_not_found" | "decision_not_found" | "not_found"
                            ) =>
                        {
                            Ok(false)
                        }
                        Some(failure) => Err(failure),
                        None => Err(error("delegation_invalid", "invalid discovery result")),
                    },
                    _ => Err(error("delegation_invalid", "invalid discovery reply")),
                }
            }
            .await;
            (host, result)
        });
    }
    let mut matches = Vec::new();
    let mut errors = BTreeMap::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    while !tasks.is_empty() {
        let result = tokio::time::timeout_at(deadline, tasks.join_next())
            .await
            .map_err(|_| error("service_unavailable", "target discovery timed out"))?
            .ok_or_else(|| error("internal", "discovery result missing"))?
            .map_err(|failure| error("internal", failure.to_string()))?;
        match result {
            (host, Ok(true)) => matches.push(host),
            (_, Ok(false)) => {}
            (host, Err(failure)) => {
                errors.insert(host, failure);
            }
        }
    }
    choose(&service.host, argument, matches, errors)
}

fn choose(
    origin: &str,
    target: &str,
    mut matches: Vec<String>,
    errors: BTreeMap<String, ErrorRecord>,
) -> Result<String, ErrorRecord> {
    matches.sort();
    if matches.len() > 1 {
        let mut failure = error("ambiguous", "target exists on several hosts");
        failure.details = json!({"matches":matches.iter().map(|host|format!("{host}:{target}")).collect::<Vec<_>>()});
        return Err(failure);
    }
    if !errors.is_empty() {
        let mut failure = error("partial", "target discovery did not complete on every host");
        failure.details = json!({"hosts":errors,"matches":matches});
        return Err(failure);
    }
    Ok(matches.pop().unwrap_or_else(|| origin.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_never_selects_through_ambiguity_or_missing_hosts() {
        assert_eq!(
            choose("box-a", "unit", vec!["box-b".into()], BTreeMap::new())
                .ok()
                .as_deref(),
            Some("box-b")
        );
        let ambiguous = choose(
            "box-a",
            "unit",
            vec!["box-c".into(), "box-b".into()],
            BTreeMap::new(),
        )
        .err();
        assert!(ambiguous.is_some_and(|failure| failure.code == "ambiguous"
            && failure.details["matches"] == json!(["box-b:unit", "box-c:unit"])));
        let partial = choose(
            "box-a",
            "unit",
            vec!["box-b".into()],
            BTreeMap::from([("box-c".into(), error("unreachable", "fixture offline"))]),
        )
        .err();
        assert!(partial.is_some_and(|failure| failure.code == "partial"
            && failure.details["hosts"]["box-c"]["code"] == "unreachable"));
    }
}
