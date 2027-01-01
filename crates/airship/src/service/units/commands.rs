use super::*;

pub(super) fn launch_id() -> Result<String, ErrorRecord> {
    units::new_launch_id().map_err(unit_error)
}

pub async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    dispatch_settled(service, caller, invocation, key, None).await
}

pub(in crate::service) async fn dispatch_settled(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    settled: Option<&str>,
) -> DispatchResult {
    let mutation = matches!(
        invocation.command,
        CommandId::Start
            | CommandId::Lane
            | CommandId::LaneRun
            | CommandId::Stop
            | CommandId::Restart
            | CommandId::Close
    );
    if mutation && caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot change unit lifecycle",
        ));
    }
    if invocation.command == CommandId::Start && invocation.arguments.contains_key("prompt_file") {
        let mut failure = error(
            "invalid_value",
            "the service does not read prompt files for start",
        );
        failure.hint = Some("Read the file on the calling host and send its text as prompt".into());
        return Err(failure);
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context is unavailable"))?;
    if !mutation {
        let before = service.writer.completed_revision();
        let snapshot = snapshot(service).await?;
        let active = snapshot.units.iter().filter(|unit| unit.closed.is_none());
        let data = match invocation.command {
            CommandId::Ls => {
                let revision = before
                    .filter(|saved| service.writer.completed_revision() == Some(*saved))
                    .map(|saved| saved.all);
                let role = text(invocation, "role");
                let dead = flag(invocation, "dead");
                let selected = active
                    .filter(|unit| {
                        (role.is_empty() || unit.spec.role == role)
                            && (!dead || unit.phase == "stopped")
                    })
                    .collect::<Vec<_>>();
                let rows = list::rows(service, context, &selected, revision).await?;
                let rows = rows
                    .into_iter()
                    .map(|(unit, value)| (unit, Row::List(value)));
                let observed = public_rows(service, &Value::Null, rows).await?;
                let mut data = json!({"other":[]});
                data["stopped"] = super::super::public::count_stopped(&observed);
                data["units"] = Value::Array(observed);
                if !flag(invocation, "all") && !dead {
                    super::super::public::hide_stopped(&mut data);
                }
                data
            }
            CommandId::Show => {
                let name = target(service, text(invocation, "target"))?;
                let unit = units::resolve_target(&snapshot.units, name)
                    .filter(|unit| unit.closed.is_none())
                    .ok_or_else(|| {
                        let mut missing = error("unit_not_found", "unit was not found");
                        missing.details = units::lineage::closed_record(&snapshot.units, name);
                        missing
                    })?;
                let mut observed = super::super::observations::public_unit(service, unit).await?;
                if observed["process_kind"] == "runner"
                    && let Some(result) = super::super::runners::completion(service, unit).await?
                {
                    observed["result"] = result;
                }
                let dir = context.launcher.paths.home().join("units").join(&unit.name);
                let mut spec = serde_json::to_value(&unit.spec.launch)
                    .map_err(|failure| error("internal", failure.to_string()))?;
                let lean = unit.spec.launch.lean;
                let execution = units::steps::request(
                    &service.writer,
                    units::steps::Request::Current {
                        unit: unit.id.clone(),
                    },
                )
                .await
                .map_err(unit_error)?
                .filter(|step| step.launch_id == unit.launch_id);
                let runtime = execution
                    .as_ref()
                    .map_or(unit.spec.runtime.as_str(), |step| step.runtime.as_str());
                let supported = context
                    .runtimes
                    .get(runtime)
                    .is_some_and(|runtime| runtime.read_adapter().lean_supported());
                let lean_status = if !lean {
                    "off"
                } else if supported {
                    "on"
                } else {
                    "unsupported"
                };
                spec["role"] = json!(unit.spec.role);
                spec["runtime"] = observed["runtime"].clone();
                spec["tags"] = json!(unit.spec.tags);
                spec["owns_worktree"] = json!(units::worktree::owned_path(&unit.spec).is_some());
                spec["branch"] = unit
                    .spec
                    .worktree
                    .as_ref()
                    .map(|intent| json!(intent.branch))
                    .or_else(|| {
                        unit.spec
                            .runner
                            .as_ref()
                            .map(|runner| runner.specification["worktree"]["branch"].clone())
                    })
                    .unwrap_or(Value::Null);
                for (key, value) in serde_json::to_value(&unit.spec.inputs)
                    .map_err(|_| error("internal", "launch inputs serialization failed"))?
                    .as_object()
                    .into_iter()
                    .flatten()
                {
                    spec[key] = value.clone();
                }
                super::super::delivery::reconcile(service, unit).await?;
                let status = service.read_status().await?;
                let mut decisions = Vec::new();
                for decision in status.decisions.iter().filter(|decision| matches!(&decision.input.asker,Asker::Unit {unit:asker} if asker==&unit.id || asker==&unit.name)) {
                    decisions.push(super::super::delivery::public_decision(service, decision).await?);
                }
                let history = history_usage(service, Some(name)).await?;
                json!({"lean":lean_status,"unit":observed,"exit":observed["exit"],"finished":observed["finished"],"spec":spec,"decisions":decisions,"exec":{},"result":observed["result"],"paths":{"unit_dir":dir,"state":context.launcher.paths.database(),"handoff":dir.join("handoff.md"),"log":dir.join("log")},"history":history.iter().filter(|row|row.record["name"]==name).take(5).map(|row|&row.record).collect::<Vec<_>>()})
            }
            CommandId::HistoryLs => {
                let name = text(invocation, "name");
                let limit = text(invocation, "limit")
                    .parse::<usize>()
                    .unwrap_or(20)
                    .min(1000);
                let owner = units::lineage::unit_id(text(invocation, "owner"));
                let open: BTreeSet<_> = active
                    .filter(|unit| unit.spec.role == "lane")
                    .map(|unit| &unit.launch_id)
                    .collect();
                let history =
                    history_usage(service, Some(name).filter(|name| !name.is_empty())).await?;
                let shown = history.iter().filter(|row| {
                    let owned = row.record["owner"].as_str().map(units::lineage::unit_id);
                    (name.is_empty() || row.record["name"] == name)
                        && (owner.is_empty() || owned == Some(owner))
                        && !open.contains(&row.launch_id)
                });
                let mut records = Vec::new();
                for row in shown.take(limit) {
                    let mut record = row.record.clone();
                    super::super::lane_run::decorate_history(service, &snapshot.units, &mut record);
                    records.push(record);
                }
                json!({"records":records})
            }
            _ => return Err(error("bad_args", "unknown unit read")),
        };
        return Ok((data, None));
    }
    caller
        .require_verified()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    let key = key.ok_or_else(|| error("bad_args", "mutation requires request key"))?;
    let key = RequestKey {
        random: key.random,
        issued_at: key.issued_at,
    };
    let command = match invocation.command {
        CommandId::Start | CommandId::Lane | CommandId::LaneRun => "start",
        CommandId::Stop => "stop",
        CommandId::Restart => "restart",
        CommandId::Close => "close",
        _ => return Err(error("bad_args", "unknown unit mutation")),
    };
    let policy_revision = super::super::framework::policy(service).await?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(unit_error)?
        .at_policy(policy_revision);
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    if invocation.command == CommandId::Start
        && !dry_run
        && let Some(request) = option(invocation, "request_id")
    {
        if !airship_engine::projects::valid_request(&request) {
            return Err(error(
                "invalid_value",
                "request id must be 8 to 64 letters, digits or hyphens",
            ));
        }
        match units::request(&service.writer, Request::Requested { request })
            .await
            .map_err(unit_error)?
        {
            Reply::Missing => {}
            Reply::Complete {
                operation_id,
                result,
            } => return Ok((result, Some(receipt(service, operation_id).await?))),
            Reply::Accepted { unit, .. } => {
                let mut receipt = receipt(service, unit.operation_id.clone()).await?;
                receipt.job = Some(unit.operation_id.clone());
                return Ok((Value::Null, Some(receipt)));
            }
            _ => return Err(error("internal", "unexpected launch request reply")),
        }
    }
    let payload = serde_json::to_value(invocation)
        .map_err(|failure| error("internal", failure.to_string()))?;
    airship_engine::operations::operation_payload(command, &payload, key.issued_at)
        .map_err(unit_error)?;
    if !dry_run {
        let replay = units::request(
            &service.writer,
            Request::Replay {
                authorization: authorization.clone(),
                generation: service.generation.clone(),
                key: key.clone(),
                command: command.into(),
                payload: payload.clone(),
            },
        )
        .await
        .map_err(unit_error)?;
        match replay {
            Reply::Missing => {}
            Reply::Complete {
                operation_id,
                result,
            } => return Ok((result, Some(receipt(service, operation_id).await?))),
            Reply::Accepted { unit, .. } => {
                let mut receipt = receipt(service, unit.operation_id.clone()).await?;
                receipt.job = Some(unit.operation_id.clone());
                return Ok((Value::Null, Some(receipt)));
            }
            _ => return Err(error("internal", "unexpected replay reply")),
        }
    }
    if command == "restart"
        && (flag(invocation, "fresh") || option(invocation, "message").is_some())
    {
        return Err(error(
            "invalid_value",
            "Restart with --fresh or --message is unavailable; omit these flags.",
        ));
    }
    airship_engine::framework::jobs::request(
        &service.writer,
        airship_engine::framework::jobs::Request::Admission {
            authorization: authorization.clone(),
            generation: service.generation.clone(),
            key: key.clone(),
        },
    )
    .await
    .map_err(unit_error)?;
    let lanes = super::lanes::preview(service, invocation).await?;
    let mut workspace = None;
    let mut resolved_name = None;
    let mut brief = None;
    let mut spec = if invocation.command == CommandId::LaneRun {
        Some(super::super::lane_run::resolve(service, caller, invocation, &key).await?)
    } else if command == "start" {
        let home = context.launcher.paths.home().to_owned();
        let framework = context.framework.clone();
        let runtimes = context.runtimes.clone();
        let host = service.host.clone();
        let invocation = invocation.clone();
        let parent_name = caller_name(service, caller, &invocation).await?;
        let served = served_unit(service, caller).await?;
        let parent = super::lanes::caller_parent(service, caller).await?;
        let authority = ResolverAuthority {
            delegated: matches!(
                caller.verification_evidence(),
                identity::VerificationEvidence::Delegated(_)
            ),
            launcher: context.launcher.clone(),
            scope: identity::CallbackScope {
                framework_label: "framework".into(),
                served,
            },
            restrictions: caller.restrictions().clone(),
            job_id: format!("helper-{}", key.random),
            cancelled: service.stop.subscribe(),
        };
        let resolved = tokio::task::spawn_blocking(move || {
            resolve(
                &home,
                &framework,
                &runtimes,
                &host,
                parent,
                &invocation,
                authority,
            )
        })
        .await
        .map_err(|failure| error("internal", failure.to_string()))??;
        workspace = resolved.workspace;
        resolved_name = resolved.name;
        brief = Some((resolved.framework, resolved.brief_context, resolved.role));
        let mut spec = resolved.spec;
        if let Some(runner) = &mut spec.runner {
            runner.specification["parent_name"] = json!(parent_name);
        }
        Some(spec)
    } else {
        None
    };
    if let Some(spec) = &spec {
        super::lanes::admit_depth(service, caller, spec).await?;
    }
    let start_name = (command == "start").then(|| {
        option(invocation, "name")
            .or(resolved_name)
            .unwrap_or_else(|| {
                format!(
                    "{}-{}",
                    spec.as_ref()
                        .map(|spec| spec.role.as_str())
                        .unwrap_or("unit"),
                    key.random.get(..8).unwrap_or("invalid")
                )
            })
    });
    if let (Some(name), Some(spec), Some(request)) = (&start_name, &spec, workspace.take()) {
        if !units::valid_name(name) {
            return Err(error("invalid_value", "invalid unit name"));
        }
        if snapshot(service)
            .await?
            .units
            .iter()
            .any(|unit| &unit.name == name && unit.closed.is_none())
        {
            return Err(unit_error(storage::Error::InvalidRequest("unit_exists")));
        }
        super::super::placement::admit(service, &spec.role).await?;
        workspace = Some(super::super::worktrees::fetch(service, name, spec, request).await?);
    }
    let _guard = context.gate.lock().await;
    caller
        .revalidate_with_helpers(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
            &super::super::framework::roots(service).await?,
        )
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    if super::super::framework::policy(service).await? != policy_revision {
        return Err(error(
            "busy",
            "authorization policy changed during resolution",
        ));
    }
    if let Some(spec) = &spec {
        super::super::runtime_cmds::launchable(service, spec)?;
    }
    let name = if let Some(name) = start_name {
        name
    } else {
        let requested = target(service, text(invocation, "target"))?;
        let state = snapshot(service).await?;
        let unit = units::resolve_target(&state.units, requested)
            .filter(|unit| unit.closed.is_none())
            .ok_or_else(|| error("unit_not_found", "unit was not found"))?;
        if (invocation.arguments.contains_key("expected_phase")
            || invocation.arguments.contains_key("expected_session"))
            && (unit.spec.oneshot
                || unit.spec.role == "lane"
                || unit.spec.runner.is_some()
                || units::plain::is_plain(&unit.spec)
                || (command == "restart" && !unit.spec.capabilities.contains("restart")))
        {
            return Err(error(
                "invalid_value",
                "This session does not support reviewed lifecycle changes",
            ));
        }
        unit.name.clone()
    };
    if !units::valid_name(&name) {
        return Err(error("invalid_value", "invalid unit name"));
    }
    if (invocation.command == CommandId::Start
        || (invocation.command == CommandId::Lane && workspace.is_some()))
        && let Some(spec) = &mut spec
    {
        super::super::worktrees::resolve(service, invocation, &name, spec, workspace).await?;
    }
    if let Some(spec) = &mut spec {
        spec.socket = match context.launcher.server.socket() {
            Socket::Name(name) => name.clone(),
            Socket::Path(path) => path.display().to_string(),
        };
        spec.launch.unit = name.clone();
        if let Some((framework, mut inputs, role)) = brief.take() {
            inputs["unit"]["dir"] = json!(spec.cwd);
            briefs::worktree_vars(spec, &mut inputs["vars"]);
            let unit_dir = context.launcher.paths.home().join("units").join(&name);
            inputs["unit"]["name"] = json!(name);
            inputs["unit"]["unit_dir"] = json!(unit_dir);
            inputs["unit"]["handoff_path"] = json!(unit_dir.join("handoff.md"));
            inputs["ctx_limit"] = json!(spec.inputs.ctx_limit);
            let saved = spec.clone();
            spec.launch.brief = Some(
                tokio::task::spawn_blocking(move || {
                    briefs::compose(&framework, &role, &saved, &inputs)
                })
                .await
                .map_err(|failure| error("internal", failure.to_string()))??,
            );
        }
        spec.launch.env.insert("AIRSHIP_UNIT".into(), name.clone());
    }
    let launch = launch_id()?;
    if let Some(spec) = &mut spec {
        let runtime = context
            .runtimes
            .get(&spec.runtime)
            .or_else(|| {
                spec.runner
                    .as_ref()
                    .and_then(|_| context.runtimes.values().next())
            })
            .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?;
        if !units::plain::is_plain(spec) {
            runtime.configure_environment(
                &context.launcher.paths.home().join("units").join(&name),
                &mut spec.launch.env,
            );
        }
        let runtime = ConfiguredRuntime {
            runtime: runtime.clone(),
            limits: serde_json::to_value(&spec.inputs)
                .map_err(|_| error("internal", "launch inputs serialization failed"))?,
        };
        let paths = context.launcher.paths.clone();
        let (unit, id, proposed) = (name.clone(), launch.clone(), spec.clone());
        let session_id = tokio::task::spawn_blocking(move || {
            Prepared::validate(
                &paths,
                &unit,
                &id,
                &proposed,
                &runtime,
                proposed.launch.resume_id.is_some(),
            )
        })
        .await
        .map_err(|failure| error("internal", failure.to_string()))?
        .map_err(launch_error)?;
        spec.launch.session_id = session_id;
    }

    let raw = raw_config(context.launcher.paths.home())?;
    let host = &raw["hosts"][&service.host];
    if command == "restart" {
        let current = snapshot(service)
            .await?
            .units
            .iter()
            .find(|unit| unit.name == name && unit.closed.is_none())
            .cloned()
            .ok_or_else(|| error("unit_not_found", "unit was not found"))?;
        if !current.accepts_change(&invocation.arguments) {
            return Err(live_conversation_changed());
        }
        if units::conversation::state(&service.writer, &current.id, &current.launch_id)
            .await
            .map_err(unit_error)?
            .unused_launch()
        {
            if invocation.arguments.contains_key("expected_session") {
                return Err(error("invalid_value", "No saved conversation to restart"));
            }
            unused_native_session(service, &current).await?;
        }
        let origin = super::accounts::Origin {
            unit: current.id.clone(),
            launch: current.launch_id.clone(),
            session: current.session_id.clone(),
        };
        let mut saved = current.spec;
        if let Some(pending) =
            super::super::observations::policy::pending(service, &origin.unit).await?
        {
            if units::change_is_guarded(&invocation.arguments) {
                if pending.outstanding() {
                    return Err(pending_settings_restart());
                }
            } else if pending.armed {
                saved = pending.spec;
            }
        }
        let host_mode = host["permissions"]["mode"].as_str().unwrap_or("ask");
        let requested = saved.permission_override.as_deref().unwrap_or(host_mode);
        let mode = if rank(requested)
            .zip(rank(host_mode))
            .is_some_and(|(unit, host)| unit <= host)
        {
            requested
        } else {
            host_mode
        };
        saved.permissions = mode.into();
        saved.launch.permission = mode.into();
        saved.launch.prompt = None;
        if let Some(selector) = option(invocation, "account") {
            super::account_switch(service, &mut saved, &origin, &selector, dry_run).await?;
        } else {
            super::super::runtime_cmds::launchable(service, &saved)?;
        }
        saved.inputs.runtime_capabilities = context
            .runtimes
            .get(&saved.runtime)
            .map(|runtime| runtime.capabilities())
            .unwrap_or_default();
        spec = Some(saved);
    }
    caller
        .revalidate(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
        )
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(unit_error)?
        .at_policy(policy_revision);
    if command == "start"
        && let Some(spec) = spec.as_ref()
    {
        super::super::placement::admit(service, &spec.role).await?;
    }
    let begin = Begin {
        authorization,
        generation: service.generation.clone(),
        key,
        command: command.into(),
        payload,
        name,
        spec: spec.map(Box::new),
        launch_id: launch.clone(),
        slots: host["slots"].as_u64().unwrap_or(2),
        settled: settled.map(String::from),
        dry_run,
    };
    let mut backoff = super::super::retry::Backoff::writer();
    let accepted = loop {
        match units::request(&service.writer, Request::Begin(Box::new(begin.clone()))).await {
            Err(failure) if backoff.again(&failure).await => {}
            reply => break reply.map_err(unit_error)?,
        }
    };
    match accepted {
        Reply::Complete {
            operation_id,
            result,
        } => Ok((result, Some(receipt(service, operation_id).await?))),
        Reply::Validated => {
            let mut plan = json!({"dry_run":true,"validated":true,"command":command});
            for (key, value) in lanes.as_object().into_iter().flatten() {
                plan[key] = value.clone();
            }
            Ok((plan, None))
        }
        Reply::Accepted { unit, .. } => {
            let mut receipt = receipt(service, unit.operation_id.clone()).await?;
            receipt.job = Some(unit.operation_id.clone());
            Ok((Value::Null, Some(receipt)))
        }
        _ => Err(error("internal", "unexpected unit admission reply")),
    }
}
