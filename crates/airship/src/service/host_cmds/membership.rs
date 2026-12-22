use super::*;

pub(super) fn optional_controller_route(
    controller: &str,
    id: &str,
    route: Option<&str>,
    enrolled: bool,
) -> bool {
    !controller.is_empty() && controller == id && route.is_none() && enrolled
}

pub(super) fn config_host(service: &Service, id: &str) -> Result<bool, ErrorRecord> {
    Ok(Config::load(&service.home)?
        .hosts
        .iter()
        .any(|host| host == id))
}

pub(in crate::service) fn check_removal_snapshot(
    id: &str,
    data: &Value,
) -> Result<(), ErrorRecord> {
    let units = data["units"].as_array().ok_or_else(|| {
        error(
            "unreachable",
            "remote unit snapshot is incomplete; inventory retained",
        )
    })?;
    if units.is_empty() {
        return Ok(());
    }
    let names = units
        .iter()
        .map(|unit| {
            unit["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .or_else(|| unit["id"].as_str().filter(|id| !id.is_empty()))
                .map(|name| format!("{id}:{name}"))
                .ok_or_else(|| {
                    error(
                        "unreachable",
                        "remote unit identity is missing; inventory retained",
                    )
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut failure = error(
        "host_has_units",
        format!("host {id} still has managed units: {}", names.join(", ")),
    );
    failure.details = json!({"host":id,"units":units});
    failure.hint = Some(format!(
        "evacuate with airship evacuate {id}, move units with airship move <host:unit> --to <host>, or use airship host rm {id} --force to forget the entry without stopping remote units"
    ));
    Err(failure)
}

const MESH_DEADLINE: Duration = Duration::from_secs(25);
const HOST_DEADLINE: Duration = Duration::from_secs(8);
const PEER_DEADLINE: Duration = Duration::from_secs(12);

pub(in crate::service) async fn mesh(
    service: &Service,
    caller: &VerifiedCaller,
    local: &[Check],
    started: tokio::time::Instant,
) -> Result<Vec<Check>, ErrorRecord> {
    let ids = Config::load(&service.home)?.hosts;
    let peer = caller
        .evidence()
        .map(|evidence| evidence.peer)
        .map_err(|e| error(e.code(), e.to_string()));
    let (peer, principal, restrictions) = (&peer, caller.principal(), caller.restrictions());
    let until = started + MESH_DEADLINE;
    Ok(
        mesh_rows(&service.host, &ids, local, |host, request| async move {
            let limit = if request.command == CommandId::Doctor {
                HOST_DEADLINE
            } else {
                PEER_DEADLINE
            };
            let answer = Box::pin(async {
                let mut caller = identity::verify_local_with_helpers(
                    peer.clone()?,
                    &NativeProcessInspector,
                    &scope(&service.host, service.uid, &service.current_roots().await?),
                    &framework::roots(service).await?,
                )
                .map_err(|e| error(e.code(), e.to_string()))?;
                if caller.principal() != principal {
                    return Err(error("caller_unverified", "mesh caller changed"));
                }
                caller.narrow(&identity::CallerHints {
                    restrictions: restrictions.clone(),
                    ..Default::default()
                });
                remote(service, &mut caller, host, request).await
            });
            tokio::time::timeout_at(until.min(tokio::time::Instant::now() + limit), answer)
                .await
                .unwrap_or_else(|_| {
                    Err(error(
                        "timeout",
                        format!("{host} did not answer before the mesh deadline"),
                    ))
                })
        })
        .await,
    )
}

pub(super) async fn mesh_rows<'a, F, A>(
    origin: &str,
    ids: &'a [String],
    local: &[Check],
    ask: F,
) -> Vec<Check>
where
    F: Fn(&'a str, Invocation) -> A,
    A: std::future::Future<Output = Result<Envelope, ErrorRecord>>,
{
    let ask = &ask;
    let hosts = ids.iter().filter(|host| *host != origin);
    let answers = runtime_cmds::gather(
        hosts
            .map(|host| async move {
                let mut rows = Vec::new();
                let route = format!("mesh.{origin}.{host}");
                let report = ask(host, invocation(CommandId::Doctor))
                    .await
                    .and_then(answered);
                let title = format!("{origin} → {host}");
                let Some(checks) = reached(&mut rows, &route, title, report) else {
                    return (host, rows, Vec::new());
                };
                let peers = ids.iter().filter(|peer| *peer != host);
                let reports = runtime_cmds::gather(
                    peers
                        .map(|peer| async move {
                            let mut request = invocation(CommandId::HostCheck);
                            request.arguments.insert("id".into(), json!(peer));
                            let report = ask(host, request)
                                .await
                                .and_then(|envelope| peer_report(envelope, peer));
                            (format!("mesh.{host}.{peer}"), report)
                        })
                        .collect(),
                )
                .await;
                for (route, report) in reports {
                    reached(&mut rows, &route, route.clone(), report);
                }
                (host, rows, checks)
            })
            .collect(),
    )
    .await;
    let mut versions = airship_engine::doctor::versions::Versions::default();
    versions.collect(origin, local);
    let mut rows = Vec::new();
    for (host, found, checks) in answers {
        rows.extend(found);
        versions.collect(host, &checks);
    }
    rows.extend(versions.rows());
    rows
}

fn peer_report(envelope: Envelope, peer: &str) -> Result<Value, ErrorRecord> {
    let Some(report) = envelope.data["hosts"].get(peer) else {
        return Err(envelope.error.unwrap_or_else(|| {
            error(
                "delegation_invalid",
                "peer omitted the requested host report",
            )
        }));
    };
    match report.get("error") {
        None => Ok(report.clone()),
        Some(failure) => Err(serde_json::from_value(failure.clone())
            .unwrap_or_else(|_| error("delegation_invalid", "invalid peer health error"))),
    }
}

fn reached(
    rows: &mut Vec<Check>,
    route: &str,
    title: String,
    report: Result<Value, ErrorRecord>,
) -> Option<Vec<Check>> {
    let mut found = vec![Check::new(route, Level::Pass, title).detail("Peer is reachable")];
    match report.and_then(|report| append_report(&mut found, route, report)) {
        Ok(checks) => {
            rows.append(&mut found);
            Some(checks)
        }
        Err(failure) => {
            mesh_failure(rows, route, failure);
            None
        }
    }
}

pub(super) fn mesh_failure(rows: &mut Vec<Check>, route: &str, failure: ErrorRecord) {
    if failure.kind == airship_protocol::errors::ExitKind::Unreachable {
        rows.push(
            Check::new(route, Level::Fail, format!("{route}: peer is unreachable"))
                .detail(failure.message)
                .remedy("make the SSH alias resolve on every host"),
        );
    } else {
        rows.push(Check::new(
            route,
            Level::Info,
            format!("{route}: health could not be established"),
        ));
        let mut row = Check::new(
            &format!("{route}.check"),
            Level::Fail,
            "Peer health check could not complete",
        )
        .detail(failure.message);
        row.remedy = failure.hint;
        rows.push(row);
    }
}

pub(super) fn append_report(
    rows: &mut Vec<Check>,
    route: &str,
    report: Value,
) -> Result<Vec<Check>, ErrorRecord> {
    let report: Report = serde_json::from_value(report)
        .map_err(|_| error("delegation_invalid", "invalid peer health report"))?;
    for check in report
        .checks
        .iter()
        .filter(|check| matches!(check.level, Level::Warn | Level::Wait | Level::Fail))
    {
        let mut check = check.clone();
        check.id = format!("{route}.{}", check.id);
        check.title = format!("{route}: {}", check.title);
        check.area = "mesh".into();
        rows.push(check);
    }
    Ok(report.checks)
}

pub(in crate::service) async fn revalidate_mutation(
    service: &Service,
    caller: &mut VerifiedCaller,
) -> Result<(), ErrorRecord> {
    if matches!(
        caller.verification_evidence(),
        identity::VerificationEvidence::Delegated(_)
    ) {
        caller
            .revalidate(
                &NativeProcessInspector,
                &scope(&service.host, service.uid, &[]),
            )
            .map_err(|e| error(e.code(), e.to_string()))?;
    } else {
        caller
            .revalidate_with_helpers(
                &NativeProcessInspector,
                &scope(&service.host, service.uid, &service.current_roots().await?),
                &framework::roots(service).await?,
            )
            .map_err(|e| error(e.code(), e.to_string()))?;
    }
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot change host state",
        ));
    }
    Ok(())
}

pub(super) async fn propose(
    service: &Service,
    caller: &mut VerifiedCaller,
    request: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    caller
        .require_verified()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    if caller.restrictions().oneshot {
        return Err(error(
            "lane_cannot_ask",
            "oneshot units cannot propose machines",
        ));
    }
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot propose machines",
        ));
    }
    let document = Document::load(&service.home)?;
    if !document.controller {
        return Err(error(
            "not_controller",
            "machine proposals require the controller",
        ));
    }
    let id = text(request, "id");
    let alias = text(request, "ssh");
    let label = text(request, "as_");
    let asker = match caller.principal() {
        Principal::External { origin_host, .. } => {
            if label.is_empty() {
                return Err(error(
                    "as_required",
                    "external machine proposals require --as",
                ));
            }
            Asker::External {
                label: label.into(),
                caller_host: origin_host.clone(),
                via_unit: None,
            }
        }
        Principal::Unit { unit_id, .. } => {
            let unit = units::snapshot(service)
                .await?
                .units
                .iter()
                .find(|unit| unit.id == *unit_id && unit.closed.is_none())
                .cloned()
                .ok_or_else(|| error("caller_unverified", "unit is unavailable"))?;
            if unit.spec.oneshot {
                return Err(error(
                    "lane_cannot_ask",
                    "oneshot units cannot propose machines",
                ));
            }
            if unit.spec.capabilities.contains("inbox") {
                Asker::Unit {
                    unit: unit_id.clone(),
                }
            } else if label.is_empty() {
                return Err(error(
                    "as_required",
                    "machine proposals without an inbox require --as",
                ));
            } else {
                Asker::External {
                    label: label.into(),
                    caller_host: service.host.clone(),
                    via_unit: Some(unit_id.clone()),
                }
            }
        }
        _ => return Err(error("operator_only", "caller cannot propose machines")),
    };
    let mut create = CreateDecision {
        authorization: Authorization::for_caller(caller, false, Some(label))
            .map_err(storage_error)?
            .at_policy(framework::policy(service).await?),
        generation: service.generation.clone(),
        key: key
            .map(|key| RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            })
            .ok_or_else(|| error("bad_args", "machine proposal requires a request key"))?,
        expected_policy_revision: framework::policy(service).await?,
        input: DecisionInput {
            asker,
            question: format!("Add {id} (ssh {alias})?"),
            recommendation: "Add machine".into(),
            options: vec!["Not now".into()],
            context: text(request, "note").into(),
            action: Some(
                json!({"kind":"host.add","host_id":id,"ssh":alias,"check":{"verdict":"ok","checks":[]}}),
            ),
        },
    };
    service
        .writer
        .submit(DbRequest::ValidateDecision(create.clone()))
        .await
        .map_err(storage_error)?;
    if config_host(service, id)? {
        return Err(error("already_exists", "host is already in the inventory"));
    }
    let report = preflight(service, alias).await?;
    revalidate_mutation(service, caller).await?;
    create.input.action = Some(json!({"kind":"host.add","host_id":id,"ssh":alias,"check":report}));
    if flag(request, "dry_run") {
        return Ok((
            json!({"dry_run":true,"validated":true,"check":report,"action":create.input.action}),
            None,
        ));
    }
    let reply = service
        .writer
        .submit(DbRequest::CreateDecision(create))
        .await
        .map_err(storage_error)?;
    let DbReply::Committed(receipt) = reply else {
        return Err(error("internal", "unexpected proposal writer reply"));
    };
    let data = json!({"decision":public_decision(&receipt.result),"check":report,"hint":format!("Only the user may approve; poll airship decisions get {} --wait 60 --json",receipt.result.id)});
    Ok((
        data,
        Some(Receipt {
            operation: OperationId::try_from(receipt.operation_id)
                .map_err(|e| error("internal", e.to_string()))?,
            cursor: cursor(receipt.cursor),
            shutdown: false,
            job: None,
            policy: None,
            delivery: None,
            delivery_async: false,
        }),
    ))
}

pub(super) async fn approve(
    service: &Service,
    caller: &mut VerifiedCaller,
    request: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    external(caller)?;
    if !flag(request, "operator") {
        return Err(error(
            "operator_flag_required",
            "host approve requires --operator",
        ));
    }
    if !Document::load(&service.home)?.controller {
        return Err(error(
            "not_controller",
            "machine approval requires the controller",
        ));
    }
    let id = text(request, "id");
    let decision = service
        .status()
        .await?
        .decisions
        .into_iter()
        .find(|decision| decision.id == id)
        .ok_or_else(|| error("decision_not_found", "machine proposal was not found"))?;
    if decision.status == "moving" {
        return Err(error("decision_moving", "machine proposal is moving"));
    }
    if decision.status != "open" {
        return Err(error(
            "already_answered",
            "machine proposal is no longer open",
        ));
    }
    let action = decision
        .input
        .action
        .as_ref()
        .ok_or_else(|| error("invalid_value", "decision is not a machine proposal"))?;
    airship_engine::doctor::proposals::validate(action).map_err(storage_error)?;
    if flag(request, "dry_run") {
        return Ok((
            json!({"decision":public_decision(&decision),"dry_run":true}),
            None,
        ));
    }
    let alias = action["ssh"]
        .as_str()
        .ok_or_else(|| error("invalid_value", "proposal has no SSH alias"))?;
    let key = key.ok_or_else(|| error("bad_args", "machine approval requires a request key"))?;
    let mut checked = None;
    let outcome = async {
        let report = preflight(service, alias).await?;
        checked = Some(report.clone());
        if report["verdict"] == "fail" {
            let mut failure = error(
                "requirement_missing",
                "machine prerequisites need attention",
            );
            failure.hint = Some(format!("airship host check --ssh {alias} --json"));
            return Err(failure);
        }
        revalidate_mutation(service, caller).await?;
        authorized_deployment(caller)?;
        let prepared = service
            .writer
            .submit(DbRequest::HostProposalPrepare(
                airship_engine::doctor::proposals::Prepare {
                    authorization: Authorization::for_caller(caller, true, None)
                        .map_err(storage_error)?
                        .at_policy(framework::policy(service).await?),
                    generation: service.generation.clone(),
                    decision: id.into(),
                    revision: decision.revision,
                },
            ))
            .await
            .map_err(storage_error)?;
        let DbReply::ConfigControlled(prepared) = prepared else {
            return Err(error("internal", "unexpected approval inventory reply"));
        };
        if !prepared["error"].is_null() {
            return Err(serde_json::from_value(prepared["error"].clone())
                .map_err(|_| error("internal", "invalid inventory failure"))?);
        }
        let host = action["host_id"]
            .as_str()
            .ok_or_else(|| error("invalid_value", "proposal has no host identity"))?;
        let deployed = deploy_one(
            service,
            caller,
            host,
            key.clone(),
            false,
            Some((
                id,
                prepared["revision"]
                    .as_u64()
                    .ok_or_else(|| error("internal", "approval revision missing"))?,
            )),
        )
        .await?;
        let report = remote(service, caller, host, invocation(CommandId::Doctor))
            .await
            .and_then(answered)?;
        checked = Some(report.clone());
        revalidate_mutation(service, caller).await?;
        let (mut result, receipt) = super::super::delivery::admit(
            service,
            caller,
            airship_engine::delivery::Action::HostApproved {
                id: id.into(),
                revision: prepared["revision"]
                    .as_u64()
                    .ok_or_else(|| error("internal", "approval revision is missing"))?,
                inventory_key: prepared["inventory_key"]
                    .as_str()
                    .ok_or_else(|| error("internal", "approval inventory binding is missing"))?
                    .into(),
                check: report,
            },
            key.clone(),
            false,
            "cli",
        )
        .await?;
        result["deployment"] = deployed;
        Ok((result, receipt))
    }
    .await;
    let failure = match outcome {
        Ok(result) => return Ok(result),
        Err(failure) => failure,
    };
    revalidate_mutation(service, caller).await?;
    external(caller)?;
    let current = service
        .status()
        .await?
        .decisions
        .into_iter()
        .find(|decision| decision.id == id)
        .ok_or_else(|| error("decision_not_found", "machine proposal is unavailable"))?;
    if current.status != "open" {
        return Err(failure);
    }
    let reply = service
        .writer
        .submit(DbRequest::HostProposalFailure(
            airship_engine::doctor::proposals::Failure {
                authorization: Authorization::for_caller(caller, true, None)
                    .map_err(storage_error)?
                    .at_policy(framework::policy(service).await?),
                generation: service.generation.clone(),
                key: RequestKey {
                    random: key.random,
                    issued_at: key.issued_at,
                },
                decision: id.into(),
                revision: current.revision,
                failure: failure.clone(),
                check: checked,
            },
        ))
        .await
        .map_err(storage_error)?;
    let DbReply::ConfigControlled(data) = reply else {
        return Err(error("internal", "unexpected proposal outcome reply"));
    };
    let mut failure = failure;
    failure.details["data"] = data;
    Err(failure)
}
