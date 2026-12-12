use super::*;
use airship_engine::{config, runtimes::accounts, secrets};

pub(super) const ENDPOINTS: &[Endpoint] = &[
    Endpoint {
        method: "POST",
        path: "/v1/refresh",
        group: Some("refresh"),
        operation: Operation::Settings(CommandId::Refresh),
    },
    Endpoint {
        method: "POST",
        path: "/v1/auto",
        group: Some("auto"),
        operation: Operation::Settings(CommandId::Auto),
    },
    Endpoint {
        method: "POST",
        path: "/v1/set",
        group: Some("live-settings"),
        operation: Operation::Settings(CommandId::Set),
    },
    Endpoint {
        method: "POST",
        path: "/v1/restart",
        group: Some("live-settings"),
        operation: Operation::Settings(CommandId::Restart),
    },
];

pub(super) fn arguments(
    command: CommandId,
    mut fields: BTreeMap<String, String>,
) -> Result<Value, Failure> {
    let invalid = || Failure::refused(400);
    let name = fields.remove("target").ok_or_else(invalid)?;
    let (launch, revision) = send::guards(&name, &mut fields)?;
    let mut args = json!({"target":name,"launch_id":launch,"conversation_revision":revision});
    if matches!(command, CommandId::Refresh | CommandId::Auto) {
        if command == CommandId::Auto {
            let state = fields.remove("state").ok_or_else(invalid)?;
            if !matches!(state.as_str(), "on" | "off") {
                return Err(invalid());
            }
            args["state"] = json!(state);
        }
        return fields.is_empty().then_some(args).ok_or_else(invalid);
    }
    let interrupt = fields.remove("interrupt");
    let now = if command == CommandId::Restart {
        let account = fields.remove("account").ok_or_else(invalid)?;
        let (runtime, id) = account.split_once(':').ok_or_else(invalid)?;
        if !config::valid_id(runtime) || !accounts::valid_name(id) {
            return Err(invalid());
        }
        args["account"] = json!(account);
        true
    } else {
        let apply = fields.remove("apply").ok_or_else(invalid)?;
        if !matches!(apply.as_str(), "idle" | "now") || fields.is_empty() {
            return Err(invalid());
        }
        args["apply"] = json!(apply);
        if let Some(model) = fields.remove("model") {
            let provider = fields.remove("provider").ok_or_else(invalid)?;
            if !provider.is_empty() && !secrets::valid_id(&provider) {
                return Err(invalid());
            }
            args["model"] = choice(model, 256)?;
            args["provider"] = json!(provider);
        }
        if let Some(effort) = fields.remove("effort") {
            args["effort"] = choice(effort, 256)?;
        }
        if let Some(limit) = fields.remove("ctx_limit") {
            config::models::Limit::parse(&limit).map_err(|_| invalid())?;
            args["ctx_limit"] = json!(limit);
        }
        apply == "now"
    };
    if !fields.is_empty() || interrupt.as_deref() != now.then_some("yes") {
        return Err(invalid());
    }
    Ok(args)
}

pub(super) fn choice(value: String, limit: usize) -> Result<Value, Failure> {
    if value.trim().is_empty()
        || value.trim_start().starts_with('-')
        || value.len() > limit
        || value.chars().any(char::is_control)
    {
        return Err(Failure::refused(400));
    }
    Ok(json!(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::http::tests::request;

    #[test]
    fn context_changes_require_separate_groups_and_exact_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        for (command, state) in [
            ("refresh", None),
            ("auto", Some("on")),
            ("auto", Some("off")),
        ] {
            let routes =
                Routes::from_plan(&json!({"requested_groups":[command]})).map_err(|e| e.message)?;
            let mut body = json!({"target":"box-b:u-0123456789abcdef0123456789abcdef",
                "launch_id":"abcdef0123456789abcdef0123456789","conversation_revision":"2"});
            if let Some(state) = state {
                body["state"] = json!(state);
            }
            let post = |name: &str, data: &Value| {
                request("POST", &format!("/v1/{name}"), &data.to_string())
            };
            let call = routes
                .route(&post(command, &body))
                .map_err(|_| "route")?
                .invocation;
            let checked = crate::cli::validate_invocation(&call).map_err(|e| e.message)?;
            assert_eq!(checked.command.wire(), command);
            assert_eq!(json!(call.arguments), body);
            assert_eq!(json!(call.options), json!({"client":"app"}));
            for other in ["auto", "refresh", "set", "restart"]
                .into_iter()
                .filter(|name| *name != command)
            {
                assert_eq!(
                    routes.route(&post(other, &body)).err().map(|e| e.status),
                    Some(404)
                );
            }
            for key in body.as_object().ok_or("body")?.keys() {
                let mut bad = body.clone();
                bad.as_object_mut().ok_or("body")?.remove(key);
                assert!(routes.route(&post(command, &bad)).is_err());
            }
            for (key, value) in [
                ("target", "box-b:planner"),
                ("state", "toggle"),
                ("queue", "yes"),
                ("interrupt", "yes"),
            ] {
                let mut bad = body.clone();
                bad[key] = json!(value);
                assert!(routes.route(&post(command, &bad)).is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn changes_are_guarded_and_interruption_requires_consent()
    -> Result<(), Box<dyn std::error::Error>> {
        let guards = ["launch_id", "conversation_revision", "interrupt"];
        let choices = ["account", "model", "provider", "apply"];
        let routes = Routes::from_plan(&json!({"requested_groups":["live-settings"]}))
            .map_err(|e| e.message)?;
        let disabled = Routes::from_plan(&json!({})).map_err(|e| e.message)?;
        for (path, fields) in [
            ("/v1/set", json!({"model":"m","provider":"","apply":"idle"})),
            (
                "/v1/set",
                json!({"effort":"high","ctx_limit":"70%","apply":"now","interrupt":"yes"}),
            ),
            (
                "/v1/restart",
                json!({"account":"stub:team","interrupt":"yes"}),
            ),
        ] {
            let mut body = json!({"target":"box-a:u-0123456789abcdef0123456789abcdef",
                "launch_id":"abcdef0123456789abcdef0123456789","conversation_revision":"3"});
            body.as_object_mut()
                .ok_or("body")?
                .extend(fields.as_object().ok_or("fields")?.clone());
            let post = |data: &Value| request("POST", path, &data.to_string());
            assert_eq!(
                disabled.route(&post(&body)).err().map(|e| e.status),
                Some(404)
            );
            let invocation = routes.route(&post(&body)).map_err(|_| "route")?.invocation;
            let checked = crate::cli::validate_invocation(&invocation).map_err(|e| e.message)?;
            assert_eq!(checked.command.wire(), &path[4..]);
            assert_eq!(json!(invocation.options), json!({"client":"app"}));
            let mut expected = body.clone();
            expected.as_object_mut().ok_or("body")?.remove("interrupt");
            assert_eq!(json!(invocation.arguments), expected);
            for (key, value) in expected.as_object().ok_or("fields")? {
                assert_eq!(checked.arguments[key], *value);
            }
            for (key, value) in [
                ("target", "box-a:agent"),
                ("launch_id", "bad"),
                ("conversation_revision", "-1"),
                ("fresh", "true"),
                ("apply", "next-restart"),
                ("interrupt", "no"),
                ("account", "other"),
                ("ctx_limit", "0"),
                ("model", "--x"),
                ("effort", "-x"),
            ] {
                let mut bad = body.clone();
                bad[key] = json!(value);
                assert!(routes.route(&post(&bad)).is_err());
            }
            for key in guards.into_iter().chain(choices) {
                let mut bad = body.clone();
                if bad.as_object_mut().ok_or("body")?.remove(key).is_some() {
                    assert!(routes.route(&post(&bad)).is_err());
                }
            }
        }
        Ok(())
    }
}
