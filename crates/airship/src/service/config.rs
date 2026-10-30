use super::*;
use airship_engine::{
    config::write::{Action, Edit, HostAction, Request},
    operations::{Authorization, RequestKey},
};

pub async fn dispatch(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    caller
        .require_verified()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot change configuration",
        ));
    }
    let key =
        key.ok_or_else(|| error("bad_args", "configuration mutation requires a request key"))?;
    let host = invocation
        .options
        .get("host")
        .and_then(Value::as_str)
        .map(String::from);
    let action = match invocation.command {
        CommandId::ConfigSet | CommandId::ConfigUnset => {
            let value = (invocation.command == CommandId::ConfigSet).then(|| {
                let value = text(invocation, "value");
                serde_json::from_str(value).unwrap_or_else(|_| json!(value))
            });
            Action::Edit(Edit {
                key: text(invocation, "key").into(),
                value,
                host,
            })
        }
        CommandId::ConfigPush => Action::Push { host },
        CommandId::HostAdd | CommandId::HostSet | CommandId::HostRm => {
            if invocation.arguments.contains_key("permissions") {
                external(caller)?;
                return Err(ErrorRecord::not_implemented(
                    "audited host permission apply",
                ));
            }
            if flag(invocation, "uninstall") {
                external(caller)?;
                return Err(ErrorRecord::not_implemented(
                    "host uninstall before removal",
                ));
            }
            let mut fields = serde_json::Map::new();
            for name in [
                "ssh",
                "label",
                "slots",
                "heavy_slots",
                "min_free_pct",
                "min_disk_gb",
                "tags",
                "accepts",
                "evacuate_target",
                "extra_path",
            ] {
                if let Some(value) = invocation
                    .arguments
                    .get(name)
                    .filter(|value| !value.is_null())
                {
                    let value = if ["tags", "accepts", "extra_path"].contains(&name) {
                        json!(
                            value
                                .as_str()
                                .unwrap_or_default()
                                .split(',')
                                .filter(|part| !part.is_empty())
                                .collect::<Vec<_>>()
                        )
                    } else if name == "evacuate_target" {
                        json!(value == "on")
                    } else if ["slots", "heavy_slots", "min_free_pct", "min_disk_gb"]
                        .contains(&name)
                    {
                        let number = value
                            .as_i64()
                            .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
                            .ok_or_else(|| error("invalid_value", "invalid host capacity"))?;
                        json!(number)
                    } else {
                        value.clone()
                    };
                    fields.insert(name.into(), value);
                }
            }
            Action::Host {
                id: text(invocation, "id").into(),
                fields,
                action: match invocation.command {
                    CommandId::HostAdd => HostAction::Add,
                    CommandId::HostSet => HostAction::Set,
                    _ => HostAction::Remove {
                        force: flag(invocation, "force"),
                    },
                },
            }
        }
        _ => return Err(error("bad_args", "unknown configuration mutation")),
    };
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(storage_error)?
        .at_policy(framework::policy(service).await?);
    let reply = service
        .writer
        .submit(DbRequest::ConfigWrite(Request {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            },
            action,
            dry_run: invocation.options.get("dry_run") == Some(&Value::Bool(true)),
        }))
        .await
        .map_err(storage_error)?;
    match reply {
        DbReply::ConfigWritten(result) => Ok((result?, None)),
        _ => Err(error("internal", "unexpected configuration writer reply")),
    }
}
