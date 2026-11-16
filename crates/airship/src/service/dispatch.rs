use super::*;

pub(super) async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
) -> ReplyResult {
    dispatch_secret(service, caller, invocation, key, input, None).await
}

pub(super) async fn dispatch_secret(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
    secret_input: Option<airship_protocol::ipc::SecretInput>,
) -> ReplyResult {
    let result = dispatch_inner(service, caller, invocation, key, input, secret_input)
        .await
        .map_err(|mut failure| {
            if failure.code == "caller_unverified"
                && let Some(reason) = caller.unverified_reason()
            {
                failure.message = reason.into();
            }
            failure
        });
    let mut reply = DispatchReply::from_result(result)?;
    if framework_cmds::is_read(invocation.command) {
        let home = service.home.clone();
        let host = service.host.clone();
        let invocation = invocation.clone();
        reply.warnings = tokio::task::spawn_blocking(move || {
            framework_cmds::warnings(&home, &host, &invocation)
        })
        .await
        .map_err(|failure| error("internal", failure.to_string()))?;
    }
    Ok(reply)
}

async fn dispatch_inner(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
    secret_input: Option<airship_protocol::ipc::SecretInput>,
) -> DispatchResult {
    if input.is_some()
        && invocation.command != CommandId::InternalHostApply
        && invocation.command != CommandId::Evacuate
        && !matches!(
            invocation.command,
            CommandId::Move | CommandId::MoveCheck | CommandId::InternalMoveCheckSource
        )
        && !airship_engine::transport::move_scope::is_host_operation(invocation.command)
    {
        return Err(error(
            "delegation_invalid",
            "command does not accept delegated input",
        ));
    }
    wire::validate_content(
        &serde_json::to_value(invocation).map_err(|e| error("internal", e.to_string()))?,
    )?;
    let invocation = &crate::cli::validate_invocation(invocation)?;
    if invocation
        .options
        .get("host")
        .and_then(Value::as_str)
        .is_some_and(|host| host != service.host)
        && !matches!(
            invocation.command,
            CommandId::ConfigGet
                | CommandId::ConfigSet
                | CommandId::ConfigUnset
                | CommandId::ConfigPush
                | CommandId::FrameworkUse
                | CommandId::ProvidersAdd
                | CommandId::ProvidersRm
                | CommandId::ModelsUse
                | CommandId::ModelsCtx
        )
    {
        return Err(error(
            "host_not_found",
            "requested host is not this service",
        ));
    }
    if secret_input.is_some()
        && (!matches!(
            invocation.command,
            CommandId::ProvidersAdd | CommandId::ProvidersKey
        ) || !flag(invocation, "stdin")
            || flag(invocation, "dry_run"))
    {
        return Err(error(
            "bad_args",
            "secret input is only accepted for provider stdin writes",
        ));
    }
    let spec = catalog::COMMANDS
        .iter()
        .find(|spec| spec.id == invocation.command)
        .ok_or_else(|| error("bad_args", "unknown command"))?;
    let operator = flag(invocation, "operator");
    let requires_operator = spec.operator_only
        || operator
        || spec.args.iter().any(|arg| {
            (arg.operator_only
                && invocation
                    .arguments
                    .get(arg.name)
                    .is_some_and(|v| v != &Value::Bool(false)))
                || arg
                    .operator_only_values
                    .contains(&text(invocation, arg.name))
        });
    let _authority_guard = if matches!(
        invocation.command,
        CommandId::Ask | CommandId::Answer | CommandId::ServiceStop
    ) && let Some(context) = &service.units
    {
        Some(context.gate.lock().await)
    } else {
        None
    };
    if matches!(caller.principal(), Principal::MoveJob { .. }) {
        caller
            .revalidate(
                &NativeProcessInspector,
                &scope(&service.host, service.uid, &[]),
            )
            .map_err(|e| error(e.code(), e.to_string()))?;
        return Box::pin(moves::host_operation(service, caller, invocation, input)).await;
    }
    let delegated = matches!(
        caller.verification_evidence(),
        identity::VerificationEvidence::Delegated(_)
    );
    if caller.verified()
        || requires_operator
        || matches!(
            invocation.command,
            CommandId::OperationShow | CommandId::OperationLs
        )
    {
        if delegated {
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
    }
    if matches!(caller.principal(), Principal::Helper { .. }) {
        let target = if invocation.command == CommandId::Send {
            let name = text(invocation, "target");
            let name = name
                .strip_prefix(&format!("{}:", service.host))
                .unwrap_or(name);
            airship_engine::units::resolve_target(&units::snapshot(service).await?.units, name)
                .filter(|unit| unit.closed.is_none())
                .map(|unit| unit.id.clone())
        } else {
            None
        };
        airship_engine::operations::authorize_callback(caller, invocation, target.as_deref())
            .map_err(storage_error)?;
    }
    let policy_revision = framework::policy(service).await?;
    if requires_operator {
        external(caller)?;
    }
    if spec.operator_flag
        && !operator
        && (invocation.command != CommandId::Dialog || requires_operator)
    {
        return Err(error(
            if matches!(
                invocation.command,
                CommandId::Answer | CommandId::DecisionsResolve | CommandId::Dialog
            ) {
                "operator_flag_required"
            } else {
                "operator_only"
            },
            "--operator is required",
        ));
    }
    let mutation = matches!(
        invocation.command,
        CommandId::CheckpointCapture
            | CommandId::CheckpointSync
            | CommandId::CheckpointRestore
            | CommandId::Init
            | CommandId::InternalHostApply
            | CommandId::Uninstall
            | CommandId::HostAdd
            | CommandId::HostSet
            | CommandId::HostRm
            | CommandId::HostPropose
            | CommandId::HostApprove
            | CommandId::HostDeploy
            | CommandId::ConfigSet
            | CommandId::ConfigUnset
            | CommandId::ConfigPush
            | CommandId::FrameworkUse
            | CommandId::FrameworkNew
            | CommandId::FrameworkEject
            | CommandId::Ask
            | CommandId::ServerEnsure
            | CommandId::ServerRehost
            | CommandId::SkillInstall
            | CommandId::Tour
            | CommandId::MobileServe
            | CommandId::RepoTrust
            | CommandId::RepoUntrust
            | CommandId::ServiceStop
            | CommandId::Answer
            | CommandId::Start
            | CommandId::Lane
            | CommandId::Stop
            | CommandId::Restart
            | CommandId::Close
            | CommandId::Rename
            | CommandId::Tick
            | CommandId::Reap
            | CommandId::LaneStop
            | CommandId::LaneReap
            | CommandId::HistoryResume
            | CommandId::Refresh
            | CommandId::InternalClear
            | CommandId::InternalRehydrate
            | CommandId::Auto
            | CommandId::Release
            | CommandId::HistoryForget
            | CommandId::Hook
            | CommandId::Set
            | CommandId::ProvidersAdd
            | CommandId::ProvidersKey
            | CommandId::ProvidersRm
            | CommandId::ModelsUse
            | CommandId::ModelsCtx
            | CommandId::InternalProviderExec
            | CommandId::RuntimesSignIn
            | CommandId::InternalSignIn
            | CommandId::AccountsAdd
            | CommandId::AccountsDefault
            | CommandId::AccountsRm
            | CommandId::AccountsSignIn
            | CommandId::Send
            | CommandId::QueueEdit
            | CommandId::QueueCancel
            | CommandId::QueueReorder
            | CommandId::DecisionsResolve
            | CommandId::Interrupt
    ) || spec.effect_for(&invocation.arguments) != spec.effects;
    let upgrade_resume = service
        .upgrade_maintenance
        .load(std::sync::atomic::Ordering::Acquire)
        && ((invocation.command == CommandId::HostDeploy
            && text(invocation, "id") == service.host)
            || (invocation.command == CommandId::InternalHostApply
                && input
                    .and_then(|body| serde_json::from_str::<Value>(body).ok())
                    .is_some_and(|body| {
                        body["schema"] == "airship/host-upgrade/v1" && body["phase"] == "finish"
                    })));
    if mutation
        && !upgrade_resume
        && !(service.maintenance_owner
            && matches!(
                invocation.command,
                CommandId::Uninstall | CommandId::InternalHostApply
            ))
        && !(service
            .identity_maintenance
            .load(std::sync::atomic::Ordering::Acquire)
            && matches!(invocation.command, CommandId::Init | CommandId::HostAdd))
        && service
            .maintenance
            .load(std::sync::atomic::Ordering::Acquire)
    {
        return Err(error(
            "busy",
            "installation maintenance has stopped mutation admission",
        ));
    }
    if mutation {
        if delegated {
            caller
                .admit_privileged_mutation(
                    &NativeProcessInspector,
                    &scope(&service.host, service.uid, &[]),
                )
                .map_err(|e| error(e.code(), e.to_string()))?;
        } else {
            caller
                .admit_with_helpers(
                    &NativeProcessInspector,
                    &scope(&service.host, service.uid, &service.current_roots().await?),
                    &framework::roots(service).await?,
                )
                .map_err(|e| error(e.code(), e.to_string()))?;
        }
    }
    if matches!(
        invocation.command,
        CommandId::CheckpointLs
            | CommandId::CheckpointCapture
            | CommandId::CheckpointSync
            | CommandId::CheckpointRestore
            | CommandId::InternalCheckpointExport
    ) {
        return checkpoints::dispatch(service, caller, invocation).await;
    }
    if invocation.command == CommandId::InternalHostApply {
        return config::apply_host(service, caller, invocation, key, input).await;
    }
    if matches!(
        invocation.command,
        CommandId::ServerStatus
            | CommandId::ServerEnsure
            | CommandId::ServerRehost
            | CommandId::SkillInstall
            | CommandId::Tour
            | CommandId::MobileServe
    ) {
        return server_cmds::dispatch(service, caller, invocation).await;
    }
    if invocation.command == CommandId::Uninstall {
        return install::uninstall(service, caller, invocation).await;
    }
    if matches!(
        invocation.command,
        CommandId::RepoLs | CommandId::RepoTrust | CommandId::RepoUntrust
    ) {
        return repo_cmds::dispatch(service, caller, invocation).await;
    }
    if invocation.command == CommandId::Folders {
        return repo_cmds::folders(service, invocation).await;
    }
    if invocation.command == CommandId::Projects {
        return launch::projects(service, invocation).await;
    }
    if invocation.command == CommandId::LaunchOptions {
        return launch::options(service).await;
    }
    if invocation.command == CommandId::Init {
        return install::dispatch(service, caller, invocation).await;
    }
    if invocation.command == CommandId::InternalRehydrate
        && matches!(caller.principal(), Principal::Unit { .. })
    {
        return runners::dispatch(service, caller, invocation).await;
    }
    if matches!(
        invocation.command,
        CommandId::Adopt
            | CommandId::Rename
            | CommandId::Auto
            | CommandId::Release
            | CommandId::HistoryForget
            | CommandId::HistoryResume
            | CommandId::Refresh
            | CommandId::InternalClear
            | CommandId::InternalRehydrate
            | CommandId::Tick
            | CommandId::Reap
            | CommandId::LaneLs
            | CommandId::LaneStop
            | CommandId::LaneReap
    ) {
        return session_cmds::dispatch(service, caller, invocation, key).await;
    }
    if invocation.command == CommandId::LaneRun {
        return lane_run::dispatch(service, caller, invocation, key).await;
    }
    if matches!(
        invocation.command,
        CommandId::Start
            | CommandId::Lane
            | CommandId::Stop
            | CommandId::Restart
            | CommandId::Close
            | CommandId::Ls
            | CommandId::Show
            | CommandId::HistoryLs
    ) {
        return units::dispatch(service, caller, invocation, key).await;
    }
    if matches!(
        invocation.command,
        CommandId::Exec
            | CommandId::InternalFinish
            | CommandId::InternalRehydrate
            | CommandId::InternalProviderExec
    ) {
        return runners::dispatch(service, caller, invocation).await;
    }
    if matches!(
        invocation.command,
        CommandId::ProvidersKey
            | CommandId::ProvidersLs
            | CommandId::ProvidersModels
            | CommandId::ProvidersAdd
            | CommandId::ProvidersRm
            | CommandId::ProvidersTest
    ) {
        return runtime_cmds::providers(service, caller, invocation, key, secret_input).await;
    }
    if matches!(
        invocation.command,
        CommandId::Peek | CommandId::Wait | CommandId::Attach
    ) {
        return terminal::dispatch(service, invocation).await;
    }
    if matches!(
        invocation.command,
        CommandId::ModelsUse | CommandId::ModelsCtx
    ) {
        return runtime_cmds::model_write(service, caller, invocation, key).await;
    }
    if matches!(
        invocation.command,
        CommandId::RuntimesSignInStatus | CommandId::RuntimesSignIn | CommandId::InternalSignIn
    ) {
        return runtime_cmds::sign_in(service, caller, invocation, key).await;
    }
    if matches!(
        invocation.command,
        CommandId::AccountsLs
            | CommandId::AccountsAdd
            | CommandId::AccountsDefault
            | CommandId::AccountsRm
            | CommandId::AccountsSignIn
    ) {
        return runtime_cmds::accounts(service, caller, invocation, key).await;
    }
    if matches!(
        invocation.command,
        CommandId::RuntimesLs | CommandId::ModelsLs
    ) {
        return runtime_cmds::runtime_reads(service, invocation).await;
    }
    if invocation.command == CommandId::UnitCommands {
        return runtime_cmds::unit_commands(service, invocation).await;
    }
    if invocation.command == CommandId::ModelsDefaults {
        return runtime_cmds::dispatch(service).await;
    }
    let retained = invocation.command == CommandId::Transcript
        && (!text(invocation, "around").is_empty()
            || !text(invocation, "session").is_empty()
                && text(invocation, "after").is_empty()
                && !airship_engine::delivery::transcript::owns(text(invocation, "before")));
    if retained
        && !text(invocation, "full").is_empty()
        && text(invocation, "around").is_empty()
        && let Ok(found) = delivery::dispatch(service, caller, invocation, key.clone()).await
        && found.0.get("reason").is_none()
    {
        return Ok(found);
    }
    if matches!(invocation.command, CommandId::Search | CommandId::Usage) || retained {
        return sessions::dispatch(service, invocation).await;
    }
    if matches!(
        invocation.command,
        CommandId::Send
            | CommandId::QueueLs
            | CommandId::QueueEdit
            | CommandId::QueueCancel
            | CommandId::QueueReorder
            | CommandId::Answer
            | CommandId::DecisionsLs
            | CommandId::DecisionsGet
            | CommandId::DecisionsResolve
            | CommandId::Transcript
            | CommandId::Dialog
            | CommandId::Interrupt
    ) {
        return delivery::dispatch(service, caller, invocation, key).await;
    }
    if invocation.command == CommandId::Set {
        return observations::policy::queue(service, caller, invocation, key).await;
    }
    if invocation.command == CommandId::Hook {
        return observations::hook(service, caller, invocation)
            .await
            .inspect_err(|failure| {
                crate::redacted::record(crate::redacted::RuntimeFailure::Hook, failure);
            });
    }
    if matches!(
        invocation.command,
        CommandId::ConfigSet
            | CommandId::ConfigUnset
            | CommandId::ConfigPush
            | CommandId::HostAdd
            | CommandId::HostSet
            | CommandId::HostRm
    ) {
        return config::dispatch(service, caller, invocation, key).await;
    }
    if matches!(
        invocation.command,
        CommandId::TiersLs
            | CommandId::RoleLs
            | CommandId::FrameworkLs
            | CommandId::FrameworkShow
            | CommandId::FrameworkDescribe
            | CommandId::FrameworkUse
            | CommandId::FrameworkNew
            | CommandId::FrameworkEject
            | CommandId::FrameworkDiff
            | CommandId::FrameworkValidate
            | CommandId::FrameworkSettings
    ) {
        return framework_cmds::dispatch(service, caller, invocation, key).await;
    }
    if matches!(
        invocation.command,
        CommandId::Move
            | CommandId::MoveCheck
            | CommandId::MoveLs
            | CommandId::MoveShow
            | CommandId::MoveWait
            | CommandId::MoveResume
            | CommandId::MoveCancel
            | CommandId::MoveRollback
            | CommandId::Evacuate
            | CommandId::InternalMoveShow
            | CommandId::InternalMoveUnits
            | CommandId::InternalMoveCheckSource
    ) {
        return Box::pin(moves::dispatch(service, caller, invocation, key, input)).await;
    }
    if invocation.command == CommandId::Doctor {
        return doctor::dispatch(service, caller, invocation).await;
    }
    if matches!(
        invocation.command,
        CommandId::HostSetupPrompt
            | CommandId::HostPermissions
            | CommandId::HostCheck
            | CommandId::HostPropose
            | CommandId::HostApprove
            | CommandId::HostDeploy
    ) {
        return host_cmds::dispatch(service, caller, invocation, key).await;
    }
    if invocation.command == CommandId::HostShow {
        return config::show(service, invocation).await;
    }
    let result = match invocation.command {
        CommandId::ConfigGet | CommandId::ConfigValidate | CommandId::HostLs => {
            let home = service.home.clone();
            let invocation = invocation.clone();
            tokio::task::spawn_blocking(move || {
                if invocation.command == CommandId::ConfigValidate {
                    return Ok(airship_engine::config::document::validation(&home));
                }
                let document = airship_engine::config::document::Document::load(&home)?;
                let operator = std::env::var("USER").unwrap_or_default();
                if invocation.command == CommandId::HostLs {
                    airship_engine::config::document::host_list(&document, &operator, &home)
                } else {
                    document.get(
                        invocation.arguments.get("key").and_then(Value::as_str),
                        invocation.options.get("host").and_then(Value::as_str),
                        flag(&invocation, "resolved"),
                        &operator,
                        &home,
                    )
                }
            })
            .await
            .map_err(|failure| error("internal", failure.to_string()))??
        }
        CommandId::Status => {
            session_cmds::watched_notifications(service).await?;
            if invocation.options.get("client").and_then(Value::as_str) == Some("app") {
                airship_engine::notifications::request(
                    &service.writer,
                    airship_engine::notifications::Request::AppSeen,
                )
                .await
                .map_err(storage_error)?;
            }
            let status = service.status().await?;
            let mut host =
                delivery::host_status(service, &status, flag(invocation, "brief")).await?;
            if flag(invocation, "no_history")
                && let Some(rows) = host.as_object_mut().and_then(|host| host.remove("history"))
            {
                host["history_count"] = json!(rows.as_array().map_or(0, Vec::len));
            }
            json!({"hosts": [host]})
        }
        CommandId::Whoami => {
            let mut whoami = public_whoami(caller, &service.host)?;
            whoami["service"] = service.gauges().await;
            whoami
        }
        CommandId::Guide => server_cmds::guide(service, caller, invocation)?,
        CommandId::Ask => {
            if caller.restrictions().oneshot {
                return Err(error("lane_cannot_ask", "oneshot units cannot ask"));
            }
            if caller.restrictions().read_only {
                return Err(error("operator_only", "read-only caller cannot ask"));
            }
            let label = text(invocation, "as_");
            if matches!(caller.principal(), Principal::External { .. }) && label.is_empty() {
                return Err(error("as_required", "external ask requires --as"));
            }
            let asker = match caller.principal() {
                Principal::Helper { .. } => {
                    let scope =
                        airship_engine::operations::authorize_callback(caller, invocation, None)
                            .map_err(storage_error)?;
                    if let Some(served) = &scope.served {
                        Asker::Unit {
                            unit: served.unit_id.clone(),
                        }
                    } else {
                        Asker::External {
                            label: scope.framework_label.clone(),
                            caller_host: service.host.clone(),
                            via_unit: None,
                        }
                    }
                }
                Principal::External { origin_host, .. } => Asker::External {
                    label: label.into(),
                    caller_host: origin_host.clone(),
                    via_unit: None,
                },
                Principal::Unit { unit_id, .. } => {
                    let unit = units::snapshot(service)
                        .await?
                        .units
                        .iter()
                        .find(|unit| unit.id == *unit_id && unit.closed.is_none())
                        .cloned()
                        .ok_or_else(|| error("caller_unverified", "unit unavailable"))?;
                    if unit.spec.oneshot {
                        return Err(error("lane_cannot_ask", "oneshot units cannot ask"));
                    }
                    if unit.spec.capabilities.contains("inbox") {
                        Asker::Unit {
                            unit: unit_id.clone(),
                        }
                    } else if label.is_empty() {
                        return Err(error("as_required", "ask without inbox requires --as"));
                    } else {
                        Asker::External {
                            label: label.into(),
                            caller_host: service.host.clone(),
                            via_unit: Some(unit_id.clone()),
                        }
                    }
                }
                _ => {
                    return Err(error(
                        "operator_only",
                        "--as requires verified external caller",
                    ));
                }
            };
            let authorization = Authorization::for_caller(caller, false, Some(label))
                .map_err(storage_error)?
                .at_policy(policy_revision);
            let key = key.ok_or_else(|| error("invalid_value", "mutation requires request key"))?;
            let input = DecisionInput {
                action: None,
                asker,
                question: text(invocation, "question").into(),
                recommendation: text(invocation, "rec").into(),
                context: text(invocation, "context").into(),
                options: invocation
                    .arguments
                    .get("option")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
            };
            let request = CreateDecision {
                authorization,
                generation: service.generation.clone(),
                key: RequestKey {
                    random: key.random,
                    issued_at: key.issued_at,
                },
                expected_policy_revision: policy_revision,
                input,
            };
            if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
                service
                    .writer
                    .submit(DbRequest::ValidateDecision(request))
                    .await
                    .map_err(storage_error)?;
                return Ok((
                    json!({"dry_run": true, "validated": true, "command": "ask"}),
                    None,
                ));
            }
            let reply = service
                .writer
                .submit(DbRequest::CreateDecision(request))
                .await
                .map_err(storage_error)?;
            let DbReply::Committed(receipt) = reply else {
                return Err(error("internal", "unexpected decision reply"));
            };
            let operation = OperationId::try_from(receipt.operation_id.clone())
                .map_err(|e| error("internal", e.to_string()))?;
            return Ok((
                json!({"decision": delivery::public_decision(service, &receipt.result).await?,"delivery":receipt.result.delivery,"hint":if receipt.result.delivery=="poll" {format!("airship decisions get {} --wait 3600",receipt.result.id)}else{format!("the answer arrives as a message starting with [answer {}]",receipt.result.id)}}),
                Some(Receipt {
                    operation,
                    cursor: cursor(receipt.cursor),
                    shutdown: false,
                    job: None,
                    policy: None,
                    delivery: None,
                    delivery_async: false,
                }),
            ));
        }
        CommandId::ServiceStop => {
            let key = key.ok_or_else(|| error("invalid_value", "mutation requires request key"))?;
            let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
            let reply = service
                .writer
                .submit(DbRequest::ServiceStop(storage::ServiceStop {
                    authorization: Authorization::for_caller(caller, true, None)
                        .map_err(storage_error)?
                        .at_policy(policy_revision),
                    generation: service.generation.clone(),
                    key: RequestKey {
                        random: key.random,
                        issued_at: key.issued_at,
                    },
                    dry_run,
                }))
                .await
                .map_err(storage_error)?;
            let DbReply::ServiceStopped { receipt, shutdown } = reply else {
                return Err(error("internal", "unexpected stop reply"));
            };
            if dry_run {
                return Ok((
                    json!({"dry_run": true, "validated": true, "command": "service stop", "would_stop": true, "generation": service.generation}),
                    None,
                ));
            }
            let receipt = receipt.ok_or_else(|| error("internal", "missing stop receipt"))?;
            let operation = OperationId::try_from(receipt.operation_id)
                .map_err(|e| error("internal", e.to_string()))?;
            return Ok((
                receipt.result,
                Some(Receipt {
                    operation,
                    cursor: cursor(receipt.cursor),
                    shutdown,
                    job: None,
                    policy: None,
                    delivery: None,
                    delivery_async: false,
                }),
            ));
        }
        CommandId::OperationShow => {
            let authorization =
                Authorization::for_caller(caller, operator, None).map_err(storage_error)?;
            let reply = service
                .writer
                .submit(DbRequest::LookupOperation {
                    authorization,
                    operation_id: text(invocation, "operation_id").into(),
                })
                .await
                .map_err(storage_error)?;
            let DbReply::Operation(operation) = reply else {
                return Err(error("internal", "unexpected operation reply"));
            };
            json!({"operation": public_operation(operation)?})
        }
        CommandId::OperationLs => {
            let authorization =
                Authorization::for_caller(caller, operator, None).map_err(storage_error)?;
            let state = match text(invocation, "state") {
                "all" => OperationState::All,
                "running" => OperationState::Running,
                _ => OperationState::Unknown,
            };
            let unit = text(invocation, "unit");
            let reply = service
                .writer
                .submit(DbRequest::ListOperations {
                    authorization,
                    state,
                    unit: (!unit.is_empty()).then(|| unit.into()),
                })
                .await
                .map_err(storage_error)?;
            let DbReply::Operations(operations) = reply else {
                return Err(error("internal", "unexpected operation list reply"));
            };
            json!({"operations": operations.into_iter().map(public_operation).collect::<Result<Vec<_>, _>>()?, "state": text(invocation, "state")})
        }
        _ => return Err(ErrorRecord::not_implemented(invocation.command.wire())),
    };
    Ok((result, None))
}
