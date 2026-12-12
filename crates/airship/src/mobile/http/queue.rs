use super::*;

impl Endpoint {
    const fn queue(path: &'static str, command: CommandId) -> Self {
        Self {
            method: "POST",
            path,
            group: Some("queue-write"),
            operation: Operation::Queue(command),
        }
    }
}

pub(super) const ENDPOINTS: &[Endpoint] = &[
    Endpoint::queue("/v1/queue/edit", CommandId::QueueEdit),
    Endpoint::queue("/v1/queue/cancel", CommandId::QueueCancel),
    Endpoint::queue("/v1/queue/reorder", CommandId::QueueReorder),
];

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Reorder {
    target: String,
    revision: String,
    message_ids: Vec<String>,
}

fn valid_message(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

pub(super) fn arguments(command: CommandId, body: &[u8]) -> Result<Value, Failure> {
    let invalid = || Failure::refused(400);
    let (name, revision, mut args) = if command == CommandId::QueueReorder {
        if body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
            return Err(invalid());
        }
        let order: Reorder = serde_json::from_slice(body).map_err(|_| invalid())?;
        let ids = order.message_ids;
        if !(2..=20).contains(&ids.len())
            || ids.iter().any(|id| !valid_message(id))
            || ids.iter().collect::<BTreeSet<_>>().len() != ids.len()
        {
            return Err(invalid());
        }
        (order.target, order.revision, json!({"message_ids":ids}))
    } else {
        let mut fields = flat_object(body)?;
        let name = fields.remove("target").ok_or_else(invalid)?;
        let revision = fields.remove("revision").ok_or_else(invalid)?;
        let id = fields.remove("message_id").ok_or_else(invalid)?;
        let mut args = json!({"message_id":id});
        if command == CommandId::QueueEdit {
            let text = fields.remove("text").ok_or_else(invalid)?;
            if text.len() > 16384 {
                return Err(Failure::refused(413));
            }
            if text.trim().is_empty() || text.contains('\0') {
                return Err(invalid());
            }
            args["text"] = json!(text);
        }
        if !fields.is_empty() || !valid_message(&id) {
            return Err(invalid());
        }
        (name, revision, args)
    };
    target(&name)?;
    let id = name.split_once(":u-").ok_or_else(invalid)?.1;
    if id.len() != 32
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || revision.len() > 20
        || revision.parse::<u64>().is_err()
        || !revision.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(invalid());
    }
    args["target"] = json!(name);
    args["revision"] = json!(revision);
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::http::tests::request;

    #[test]
    fn queue_writes_are_opt_in_and_exact() -> Result<(), Box<dyn std::error::Error>> {
        let base = Routes::from_plan(&json!({})).map_err(|e| e.message)?;
        let routes = Routes::from_plan(&json!({"requested_groups":["queue-write"]}))
            .map_err(|e| e.message)?;
        assert_eq!(routes.capabilities(), &BTreeSet::from(["queue-write"]));
        let target = "box-a:u-0123456789abcdef0123456789abcdef";
        for (path, fields) in [
            ("edit", json!({"message_id":"m-1","text":"  --keep λ\n "})),
            ("cancel", json!({"message_id":"m-1"})),
            ("reorder", json!({"message_ids":["m-2","m-1"]})),
        ] {
            let mut body = fields;
            body["target"] = json!(target);
            body["revision"] = json!("7");
            let mut request = request("POST", &format!("/v1/queue/{path}"), &body.to_string());
            assert_eq!(base.route(&request).err().map(|e| e.status), Some(404));
            let invocation = routes.route(&request).map_err(|_| "route")?.invocation;
            assert_eq!(invocation.command.wire(), format!("queue {path}"));
            assert_eq!(json!(invocation.options), json!({"client":"app"}));
            let checked = crate::cli::validate_invocation(&invocation).map_err(|e| e.message)?;
            for (key, value) in body.as_object().ok_or("body")? {
                assert_eq!(checked.arguments[key], *value);
            }
            for (key, value) in [
                ("target", json!("box-a:planner")),
                ("target", json!(target.replace("box-a", "all"))),
                ("revision", json!("-1")),
                ("revision", json!("18446744073709551616")),
                ("revision", json!(1)),
                ("attachments", json!([])),
                ("message_id", json!("")),
                ("message_ids", json!(["a", "a"])),
                (
                    "message_ids",
                    json!((0..21).map(|n| n.to_string()).collect::<Vec<_>>()),
                ),
                ("text", json!("\0")),
                ("text", json!("λ".repeat(8193))),
            ] {
                let mut bad = body.clone();
                bad[key] = value;
                request.body = serde_json::to_vec(&bad)?;
                assert!(routes.route(&request).is_err(), "{path} {key}");
            }
            request.body = format!(r#"{{"revision":"5",{}"#, &body.to_string()[1..]).into_bytes();
            assert!(routes.route(&request).is_err());
        }
        Ok(())
    }
}
