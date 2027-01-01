use super::*;

pub(in crate::service) async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
) -> DispatchResult {
    if matches!(
        invocation.command,
        CommandId::MoveResume | CommandId::MoveCancel | CommandId::MoveRollback
    ) {
        return Box::pin(mutate(service, caller, invocation, key)).await;
    }
    Box::pin(dispatch_request(service, caller, invocation, key, input)).await
}

pub(super) async fn dispatch_request(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
) -> DispatchResult {
    if invocation.command == CommandId::Evacuate {
        return Box::pin(evacuate(service, caller, invocation, key, input)).await;
    }
    if invocation.command == CommandId::InternalMoveUnits {
        caller
            .require_verified()
            .map_err(|e| error(e.code(), e.to_string()))?;
        let result = movable_units(service).await?;
        return Ok((json!({"units":result}), None));
    }
    if invocation.command == CommandId::InternalMoveCheckSource {
        caller
            .require_verified()
            .map_err(|failure| error(failure.code(), failure.to_string()))?;
        if !matches!(
            caller.verification_evidence(),
            identity::VerificationEvidence::Delegated(_)
        ) {
            return Err(error(
                "delegation_invalid",
                "source inspection requires authenticated delegation",
            ));
        }
        let request: Invocation = serde_json::from_str(
            input.ok_or_else(|| error("bad_args", "source inspection request missing"))?,
        )
        .map_err(|_| error("bad_args", "invalid source inspection request"))?;
        let target = text(&request, "target");
        if !matches!(request.command, CommandId::Move | CommandId::MoveCheck)
            || target
                .split_once(':')
                .is_some_and(|(host, _)| host != service.host)
        {
            return Err(error(
                "delegation_invalid",
                "source inspection cannot forward onward",
            ));
        }
        return Ok((
            Box::pin(inspect_preflight(service, caller, &request))
                .await?
                .value(),
            None,
        ));
    }
    if invocation.command == CommandId::Move {
        if let Some(input) = input {
            if !matches!(
                caller.verification_evidence(),
                identity::VerificationEvidence::Delegated(_)
            ) {
                return Err(error(
                    "delegation_invalid",
                    "move plan requires authenticated delegation",
                ));
            }
            let plan: Value =
                serde_json::from_str(input).map_err(|_| error("bad_args", "invalid move plan"))?;
            return Box::pin(mutate_planned(
                service,
                caller,
                invocation,
                key,
                Some(&plan),
            ))
            .await;
        }
        if text(invocation, "target")
            .split_once(':')
            .is_some_and(|(host, _)| host != service.host)
        {
            let mut resolved = invocation.clone();
            if text(&resolved, "to") == "local" {
                resolved.arguments.insert("to".into(), json!(service.host));
            }
            if text(&resolved, "to") == "auto" {
                let (destination, _) =
                    super::super::placement::move_target(service, caller, &resolved).await?;
                resolved.arguments.insert("to".into(), json!(destination));
            }
            let (saved, _, _, report) = Box::pin(preflight(service, caller, &resolved)).await?;
            let plan = json!({"schema":"airship/move-plan/v1","unit":saved.id,"launch":saved.launch_id,"revision":saved.revision,"request":resolved,"report":report});
            let data = Box::pin(forward_live(
                service,
                caller,
                resolved.clone(),
                &saved.host,
                Some(plan.to_string()),
                key,
            ))
            .await?;
            return Ok((data, None));
        }
    }
    if invocation.command == CommandId::Move && text(invocation, "to") == "auto" {
        let (destination, considered) =
            super::super::placement::move_target(service, caller, invocation).await?;
        let mut resolved = invocation.clone();
        resolved.arguments.insert("to".into(), json!(destination));
        return Box::pin(mutate(service, caller, &resolved, key))
            .await
            .map_err(|mut failure| {
                if !failure.details.is_object() {
                    failure.details = json!({});
                }
                failure.details["destination"] = json!(destination);
                failure.details["considered"] = considered;
                failure
            });
    }
    if invocation.command == CommandId::MoveCheck {
        if let Some(input) = input {
            let request: Value = serde_json::from_str(input)
                .map_err(|_| error("invalid_value", "Invalid move probe request"))?;
            if request["schema"] == "airship/move-probe/v1" {
                caller
                    .require_verified()
                    .map_err(|failure| error(failure.code(), failure.to_string()))?;
                return preflight_probe(service, &request)
                    .await
                    .map(|facts| (facts, None));
            }
            if request["schema"] == conversation::LOG_SCHEMA {
                caller
                    .require_verified()
                    .map_err(|failure| error(failure.code(), failure.to_string()))?;
                return Box::pin(conversation::opening(service, &request))
                    .await
                    .map(|facts| (facts, None));
            }
            if request["schema"] == size::SCHEMA {
                caller
                    .require_verified()
                    .map_err(|failure| error(failure.code(), failure.to_string()))?;
                return Box::pin(size::measure(service, &request))
                    .await
                    .map(|facts| (facts, None));
            }
        }
        if text(invocation, "to") == "auto" {
            let (destination, considered) =
                match super::super::placement::move_target(service, caller, invocation).await {
                    Ok(selected) => selected,
                    Err(failure) if failure.code == "no_capacity" => {
                        let mut local = invocation.clone();
                        local.arguments.insert("to".into(), json!(service.host));
                        let (_, _, _, mut report) =
                            Box::pin(preflight(service, caller, &local)).await?;
                        let mut checks: Vec<_> = report["checks"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|check| check["area"] != "dest")
                            .cloned()
                            .collect();
                        checks.push(moves::options::check(
                            "dest.capacity",
                            "fail",
                            failure.message,
                            "Free a destination slot or choose another configured host",
                        ));
                        moves::options::complete_checks(&mut checks, &json!(invocation.arguments));
                        report["checks"] = json!(checks);
                        report["verdict"] = json!("fail");
                        report["to"] = Value::Null;
                        report["considered"] = failure.details;
                        return Ok((report, None));
                    }
                    Err(failure) => return Err(failure),
                };
            let mut resolved = invocation.clone();
            resolved.arguments.insert("to".into(), json!(destination));
            let (_, _, _, mut report) = Box::pin(preflight(service, caller, &resolved)).await?;
            report["considered"] = considered;
            return Ok((report, None));
        }
        if text(invocation, "to") == "all" {
            if matches!(
                caller.verification_evidence(),
                identity::VerificationEvidence::Delegated(_)
            ) {
                return Err(fan_out_refusal(identity::FanOutRefusal::Onward));
            }
            let source = Box::pin(inspect_preflight(service, caller, invocation)).await?;
            let origin = &*caller;
            let mut destinations = Config::load(&service.home)?.hosts;
            destinations.retain(|host| host != &source.saved.host);
            let permits = tokio::sync::Semaphore::new(8);
            let futures = destinations.into_iter().map(|destination| {
                let permits = &permits;
                let source = &source;
                async move {
                    let _permit = permits.acquire().await.map_err(|failure|error("internal",failure.to_string()))?;
                    let mut caller = service.with_peer(origin.evidence().ok().map(|e| e.peer), true, &service.host, |managed, helpers| {
                        origin.fan_out_copy(&NativeProcessInspector, &managed, helpers).map_err(fan_out_refusal)
                    }).await?;
                    let mut resolved = invocation.clone();
                    resolved.arguments.insert("to".into(),json!(destination));
                    resolved.options.insert("fan_out".into(),json!(true));
                    let report = match tokio::time::timeout(Duration::from_secs(5), preflight_destination(service,&mut caller,&resolved,source)).await {
                        Ok(Ok((_,_,_,report)))=>report,
                        Ok(Err(failure))=>json!({"verdict":"fail","checks":[moves::options::check("dest.reachable","fail",failure.message,"Restore the destination service")]}),
                        Err(_)=>json!({"verdict":"fail","checks":[moves::options::check("dest.reachable","fail","destination did not answer within 5 s","Restore the destination service")]}),
                    };
                    Ok((destination,report))
                }
            }).collect();
            let mut hosts = serde_json::Map::new();
            let mut first_report = None;
            for result in super::super::runtime_cmds::gather(futures).await {
                let (destination, report) = result?;
                if first_report.is_none() {
                    first_report = Some(report.clone());
                }
                hosts.insert(destination,json!({"verdict":report["verdict"],"headline":report["checks"].as_array().into_iter().flatten().find(|check|check["level"]==report["verdict"]).map(|check|check["title"].clone()).unwrap_or_else(||json!("Move preflight complete")),"lands_at":report["plan"]["workspace"]["lands_at"],"checks":report["checks"]}));
            }
            let report = if let Some(report) = first_report {
                report
            } else {
                let mut local = invocation.clone();
                local.arguments.insert("to".into(), json!(service.host));
                preflight_destination(service, caller, &local, &source)
                    .await?
                    .3
            };
            let source_checks = report["checks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|check| {
                    matches!(
                        check["area"].as_str(),
                        Some("unit" | "git" | "ws" | "shared")
                    )
                })
                .cloned()
                .collect::<Vec<_>>();
            return Ok((
                json!({"unit":text(invocation,"target"),"from":source.saved.host,"source":{"checks":source_checks},"hosts":hosts}),
                None,
            ));
        }
        let (_, _, _, report) = Box::pin(preflight(service, caller, invocation)).await?;
        return Ok((report, None));
    }
    if invocation.command == CommandId::MoveWait {
        let timeout = airship_engine::delivery::wait_duration(invocation.arguments.get("timeout"))
            .map_err(storage_error)?;
        return wait_move(
            service,
            text(invocation, "id"),
            if timeout.is_zero() {
                Duration::from_secs(120)
            } else {
                timeout
            },
        )
        .await;
    }
    if !matches!(
        invocation.command,
        CommandId::MoveLs | CommandId::MoveShow | CommandId::InternalMoveShow
    ) {
        return Box::pin(mutate(service, caller, invocation, key)).await;
    }
    let request = if invocation.command == CommandId::MoveLs {
        Request::List { active_only: false }
    } else {
        Request::Inspect {
            id: text(invocation, "id").into(),
        }
    };
    let result = moves::request(&service.writer, request)
        .await
        .map_err(failure)?;
    let data = match result {
        Reply::Records(records) => listing(records, invocation, SystemClock.now()),
        Reply::View(view) if invocation.command == CommandId::InternalMoveShow => {
            json!({"src":view.source,"dst":view.destination,"events":view.events})
        }
        Reply::View(view) => {
            let id = text(invocation, "id");
            let mut data = show(id, *view);
            if let Some(kept) = Box::pin(cleanup::kept(service, id)).await {
                data["kept"] = kept;
            }
            data
        }
        _ => return Err(error("internal", "unexpected move view reply")),
    };
    Ok((data, None))
}
