use super::*;
use airship_engine::units::{
    self as engine_units,
    session_ops::{self, Action, Mutation, Reply, Request},
};

fn failure(failure: storage::Error) -> ErrorRecord {
    match failure {
        storage::Error::NotFound => {
            error("unit_not_found", "session or history record was not found")
        }
        storage::Error::RevisionChanged => {
            error("busy", "unit changed; inspect it before retrying")
        }
        storage::Error::InvalidRequest("unit_exists") => {
            error("already_exists", "unit name is already in use")
        }
        storage::Error::InvalidRequest("unit_moving") => {
            error("unit_moving", "unit has an active move lease")
        }
        storage::Error::InvalidRequest("not_adoptable") => error(
            "not_adoptable",
            "only in-place adopted units can be released",
        ),
        storage::Error::InvalidRequest("session_outcome_unknown") => error(
            "operation_outcome_unknown",
            "session effect outcome is unknown; inspect operation ls before retrying",
        ),
        other => storage_error(other),
    }
}

async fn unit(service: &Service, target: &str) -> Result<engine_units::Unit, ErrorRecord> {
    let target = if let Some((host, name)) = target.split_once(':') {
        if host != service.host {
            return Err(error("host_not_found", "target belongs to another host"));
        }
        name
    } else {
        target
    };
    units::snapshot(service)
        .await?
        .units
        .into_iter()
        .find(|unit| unit.closed.is_none() && (unit.name == target || unit.id == target))
        .ok_or_else(|| error("unit_not_found", "unit was not found"))
}

pub(super) async fn state(
    service: &Service,
    unit: &str,
) -> Result<session_ops::State, ErrorRecord> {
    match session_ops::request(&service.writer, Request::Read(unit.into()))
        .await
        .map_err(failure)?
    {
        Reply::State(state) => Ok(state),
        _ => Err(error("internal", "unexpected session state reply")),
    }
}

pub(super) async fn decorate(
    service: &Service,
    unit: &engine_units::Unit,
    value: &mut Value,
) -> Result<(), ErrorRecord> {
    let state = state(service, &unit.id).await?;
    value["auto"] = json!(!state.disabled);
    if let Some(origin) = state.origin {
        value["origin"] = json!(origin);
    }
    if let Some(phase) = state.refresh {
        value["refresh"]["phase"] = json!(phase);
    }
    Ok(())
}

pub async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot change sessions",
        ));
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
    let policy = super::framework::policy(service).await?;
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
                let socket = if original.spec.socket.starts_with('/') {
                    airship_engine::host::tmux::Socket::Path(original.spec.socket.clone().into())
                } else {
                    airship_engine::host::tmux::Socket::Name(original.spec.socket.clone())
                };
                if let Some(pane) = &original.pane {
                    context
                        .launcher
                        .server
                        .read()
                        .at_socket(socket)
                        .map_err(|e| error("operation_outcome_unknown", e.to_string()))?
                        .release_tags(pane, &original.name, &original.launch_id)
                        .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
                }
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

fn remap(value: &mut Value, old: &str, new: &str) {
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rename_remaps_nested_launch_paths() {
        let mut value = json!({"argv":["/fixture/units/old/launch/runner"],"env":{"AIRSHIP_UNIT_DIR":"/fixture/units/old/launch"},"other":4});
        remap(&mut value, "/fixture/units/old", "/fixture/units/new");
        assert_eq!(value["argv"][0], "/fixture/units/new/launch/runner");
        assert_eq!(
            value["env"]["AIRSHIP_UNIT_DIR"],
            "/fixture/units/new/launch"
        );
        assert_eq!(value["other"], 4);
    }
}
