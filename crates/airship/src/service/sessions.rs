use super::*;
use airship_engine::sessions::{self, Request, Search, Transcript};

fn failure(failure: storage::Error) -> ErrorRecord {
    let mut record = storage_error(failure);
    if record.code == "timeout" || record.code == "store_busy" {
        record.hint =
            Some("Narrow the unit scope or retry the same cursor to continue indexing.".into());
    }
    record
}

pub(super) async fn dispatch(
    service: &Service,
    invocation: &Invocation,
) -> Result<(Value, Option<Receipt>), ErrorRecord> {
    let target = text(invocation, "target");
    let target = if let Some((host, unit)) = target.split_once(':') {
        if host != service.host {
            return Err(error(
                "host_not_found",
                "search target belongs to another host",
            ));
        }
        unit
    } else {
        target
    };
    let request = match invocation.command {
        CommandId::Search => Request::Search(Search {
            host: service.host.clone(),
            query: text(invocation, "query").into(),
            unit: target.into(),
            limit: invocation
                .arguments
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .unwrap_or(30),
            before: text(invocation, "before").into(),
        }),
        CommandId::Usage => Request::Usage {
            host: service.host.clone(),
        },
        CommandId::Transcript => {
            if flag(invocation, "follow") {
                return Err(error("bad_args", "retained session reads cannot follow"));
            }
            let mut session = text(invocation, "session").to_owned();
            if session.is_empty() {
                session = units::snapshot(service)
                    .await?
                    .units
                    .into_iter()
                    .find(|unit| {
                        (unit.name == target || unit.id == target) && unit.closed.is_none()
                    })
                    .and_then(|unit| unit.session_id)
                    .ok_or_else(|| error("invalid_value", "current session is unknown"))?;
            }
            Request::Transcript(Transcript {
                host: service.host.clone(),
                unit: target.into(),
                session,
                tail: invocation
                    .arguments
                    .get("tail")
                    .and_then(Value::as_u64)
                    .and_then(|value| usize::try_from(value).ok())
                    .unwrap_or(200),
                before: text(invocation, "before").into(),
                full: text(invocation, "full").into(),
                around: text(invocation, "around").into(),
            })
        }
        _ => return Err(error("bad_args", "unexpected session read command")),
    };
    let value = sessions::request(&service.writer, request)
        .await
        .map_err(failure)?;
    Ok((value, None))
}
