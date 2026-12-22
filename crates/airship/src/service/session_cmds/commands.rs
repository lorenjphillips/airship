use super::*;

pub(in crate::service) async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    if caller.restrictions().read_only && invocation.command != CommandId::LaneLs {
        return Err(error(
            "operator_only",
            "read-only callers cannot change sessions",
        ));
    }
    if matches!(
        invocation.command,
        CommandId::Adopt
            | CommandId::Title
            | CommandId::Rename
            | CommandId::Auto
            | CommandId::Release
            | CommandId::HistoryForget
            | CommandId::InternalRehydrate
            | CommandId::Refresh
    ) && invocation.options.get("dry_run") != Some(&Value::Bool(true))
        && let Some(replayed) = replay(service, caller, invocation, key.as_ref()).await?
    {
        return Ok(replayed);
    }
    match invocation.command {
        CommandId::LaneLs | CommandId::LaneStop => {
            let mut alias = invocation.clone();
            alias.command = if invocation.command == CommandId::LaneLs {
                CommandId::Ls
            } else {
                CommandId::Stop
            };
            if invocation.command == CommandId::LaneLs {
                alias.arguments.insert("role".into(), json!("lane"));
            }
            return boxed(|| units::dispatch(service, caller, &alias, key)).await;
        }
        CommandId::Reap | CommandId::LaneReap => {
            return boxed(|| reap(service, caller, invocation, key)).await;
        }
        CommandId::Adopt => {
            return boxed(|| admit_adoption(service, caller, invocation, key)).await;
        }
        CommandId::HistoryResume => {
            return boxed(|| resume(service, caller, invocation, key)).await;
        }
        CommandId::Refresh => return boxed(|| refresh(service, caller, invocation, key)).await,
        CommandId::InternalRehydrate => {
            return boxed(|| rehydrate(service, caller, invocation, key)).await;
        }
        CommandId::InternalClear => {
            let unit = unit(service, text(invocation, "unit")).await?;
            if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
                return Ok((json!({"unit":unit.name,"result":"planned"}), None));
            }
            boxed(|| refresh_pass(service, &unit)).await?;
            return Ok((
                json!({"unit":unit.name,"phase":state(service,&unit.id).await?.refresh.map(|cycle|cycle.phase)}),
                None,
            ));
        }
        CommandId::Tick => {
            return Ok((
                boxed(|| {
                    health(
                        service,
                        flag(invocation, "fast"),
                        invocation.options.get("dry_run") == Some(&Value::Bool(true)),
                    )
                })
                .await?,
                None,
            ));
        }
        _ => {}
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let _guard = context.gate.lock().await;
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    let saved = if invocation.command == CommandId::HistoryForget {
        None
    } else {
        Some(unit(service, text(invocation, "target")).await?)
    };
    let mut renamed = saved.clone();
    let action = match invocation.command {
        CommandId::Title => {
            let seen = |name: &str| {
                invocation
                    .arguments
                    .get(name)
                    .filter(|seen| !seen.is_null())
            };
            let conversation = seen("conversation_revision")
                .map(|seen| {
                    seen.as_u64()
                        .or_else(|| seen.as_str().and_then(|text| text.parse().ok()))
                        .ok_or_else(|| {
                            error("invalid_value", "conversation revision must be nonnegative")
                        })
                })
                .transpose()?;
            let fence = airship_engine::titles::Fence {
                launch: seen("launch_id").and_then(Value::as_str).map(String::from),
                conversation,
                session: seen("expected_session")
                    .and_then(Value::as_str)
                    .map(String::from),
            };
            let title = text(invocation, "text").trim();
            if flag(invocation, "clear") {
                if !title.is_empty() {
                    return Err(error("bad_args", "use a title or --clear"));
                }
                Action::Title { title: None, fence }
            } else {
                if title.is_empty()
                    || title.chars().count() > 120
                    || title.chars().any(char::is_control)
                {
                    return Err(error(
                        "invalid_value",
                        "title must contain 1 to 120 characters on one line",
                    ));
                }
                Action::Title {
                    title: Some(title.into()),
                    fence,
                }
            }
        }
        CommandId::Auto => Action::Auto(text(invocation, "state") == "on"),
        CommandId::Release => Action::Release,
        CommandId::HistoryForget => Action::Forget(text(invocation, "id").into()),
        CommandId::Rename => {
            let name = text(invocation, "new");
            if !engine_units::valid_name(name) {
                return Err(error("invalid_value", "invalid unit name"));
            }
            let unit = renamed
                .as_mut()
                .ok_or_else(|| error("unit_not_found", "unit was not found"))?;
            let old = context.launcher.paths.home().join("units").join(&unit.name);
            let new = context.launcher.paths.home().join("units").join(name);
            if name != unit.name
                && (new.symlink_metadata().is_ok()
                    || context
                        .launcher
                        .server
                        .read()
                        .sessions()
                        .map_err(|e| error("internal", e.to_string()))?
                        .iter()
                        .any(|session| session.name == name))
            {
                return Err(error(
                    "already_exists",
                    "unit directory or session name is already in use",
                ));
            }
            let mut spec =
                serde_json::to_value(&unit.spec).map_err(|e| error("internal", e.to_string()))?;
            remap(&mut spec, &old.to_string_lossy(), &new.to_string_lossy());
            unit.spec =
                serde_json::from_value(spec).map_err(|e| error("internal", e.to_string()))?;
            unit.name = name.into();
            unit.spec.launch.unit = name.into();
            unit.spec
                .launch
                .env
                .insert("AIRSHIP_UNIT".into(), name.into());
            Action::Rename {
                name: name.into(),
                spec: Box::new(unit.spec.clone()),
            }
        }
        _ => return Err(ErrorRecord::not_implemented(invocation.command.wire())),
    };
    let key = key.ok_or_else(|| error("idempotency_conflict", "request key is required"))?;
    let policy = super::super::framework::policy(service).await?;
    caller
        .revalidate(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
        )
        .map_err(|e| error(e.code(), e.to_string()))?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(failure)?
        .at_policy(policy);
    let reply = session_ops::request(
        &service.writer,
        Request::Mutate(Box::new(Mutation {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            },
            command: invocation.command.wire().into(),
            payload: serde_json::to_value(invocation)
                .map_err(|e| error("internal", e.to_string()))?,
            unit: saved.as_ref().map(|unit| unit.id.clone()),
            revision: saved.as_ref().map_or(0, |unit| unit.revision),
            action,
            dry_run,
        })),
    )
    .await
    .map_err(failure)?;
    match reply {
        Reply::Validated => Ok((json!({"dry_run":true,"validated":true}), None)),
        Reply::Complete { operation, result } => {
            Ok((result, Some(units::receipt(service, operation).await?)))
        }
        Reply::Intent(operation) => {
            let original = saved.ok_or_else(|| error("internal", "unit missing"))?;
            let result = if invocation.command == CommandId::Rename {
                let renamed = renamed.ok_or_else(|| error("internal", "renamed unit missing"))?;
                if original.name != renamed.name {
                    if state(service, &original.id).await?.in_place {
                        server(service, &original)
                            .await?
                            .rename_adoption(&original.name, &original.launch_id, &renamed.name)
                            .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
                    } else {
                        context
                            .launcher
                            .server
                            .rename_session(
                                original.pane.as_deref(),
                                &original.name,
                                &original.launch_id,
                                &renamed.name,
                            )
                            .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
                    }
                    let old = context
                        .launcher
                        .paths
                        .home()
                        .join("units")
                        .join(&original.name);
                    let new = context
                        .launcher
                        .paths
                        .home()
                        .join("units")
                        .join(&renamed.name);
                    if old.exists() {
                        std::fs::rename(&old, &new)
                            .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
                        std::os::unix::fs::symlink(&new, &old)
                            .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
                    }
                }
                json!({"unit":engine_units::public_unit(&renamed)})
            } else {
                server(service, &original)
                    .await?
                    .on_blocking_pool({
                        let original = original.clone();
                        move |server| server.release_adoption(&original.name, &original.launch_id)
                    })
                    .await
                    .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
                json!({"released":format!("{}:{}",original.host,original.name),"pane":original.pane})
            };
            let Reply::Complete { operation, result } =
                session_ops::request(&service.writer, Request::Finish { operation, result })
                    .await
                    .map_err(failure)?
            else {
                return Err(error("internal", "session completion missing"));
            };
            Ok((result, Some(units::receipt(service, operation).await?)))
        }
        _ => Err(error("internal", "unexpected session mutation reply")),
    }
}

pub(super) fn remap(value: &mut Value, old: &str, new: &str) {
    match value {
        Value::String(text) => *text = text.replace(old, new),
        Value::Array(values) => {
            for value in values {
                remap(value, old, new);
            }
        }
        Value::Object(values) => {
            for value in values.values_mut() {
                remap(value, old, new);
            }
        }
        _ => {}
    }
}
