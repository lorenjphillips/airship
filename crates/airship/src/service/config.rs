use super::*;
use airship_engine::{
    config::write::{Action, Edit, Request},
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
            dry_run: flag(invocation, "dry_run"),
        }))
        .await
        .map_err(storage_error)?;
    match reply {
        DbReply::ConfigWritten(result) => Ok((result?, None)),
        _ => Err(error("internal", "unexpected configuration writer reply")),
    }
}
