use super::*;

const fn session(path: &'static str, group: &'static str, command: CommandId) -> Endpoint {
    Endpoint {
        method: "POST",
        path,
        group: Some(group),
        operation: Operation::Session(command),
    }
}

pub(super) const ENDPOINTS: &[Endpoint] = &[
    session("/v1/session/title", "session-title", CommandId::Title),
    session("/v1/session/restart", "session-restart", CommandId::Restart),
    session("/v1/session/stop", "session-stop", CommandId::Stop),
    session("/v1/session/close", "session-close", CommandId::Close),
];

pub(super) fn arguments(command: CommandId, body: &[u8]) -> Result<Value, Failure> {
    let mut fields = flat_object(body)?;
    let invalid = || Failure::refused(400);
    let target = fields.remove("target").ok_or_else(invalid)?;
    let (launch, revision) = send::guards(&target, &mut fields)?;
    let session = fields.remove("expected_session").ok_or_else(invalid)?;
    if session.chars().count() > 256 || session.chars().any(char::is_control) {
        return Err(invalid());
    }
    let mut args = json!({"target":target,"launch_id":launch,"conversation_revision":revision,"expected_session":session});
    if command == CommandId::Title {
        match (fields.remove("text"), fields.remove("clear").as_deref()) {
            (Some(text), None)
                if !text.trim().is_empty()
                    && text.chars().count() <= 120
                    && !text.chars().any(char::is_control) =>
            {
                args["text"] = json!(text.trim())
            }
            (None, Some("yes")) => args["clear"] = json!(true),
            _ => return Err(invalid()),
        }
    } else {
        let phase = fields.remove("expected_phase").ok_or_else(invalid)?;
        if session.trim().is_empty()
            || fields.remove("confirm").as_deref() != Some(command.wire())
            || !(phase == "live" || (phase == "stopped" && command != CommandId::Stop))
        {
            return Err(invalid());
        }
        args["expected_phase"] = json!(phase);
        if command != CommandId::Restart
            && let Some(lanes) = fields.remove("with_lanes")
        {
            if lanes != "yes" {
                return Err(invalid());
            }
            args["with_lanes"] = json!(true);
        }
    }
    if !fields.is_empty() {
        return Err(invalid());
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::http::tests::request;

    #[test]
    fn separate_permissions_and_bound_reviews() -> Result<(), Box<dyn std::error::Error>> {
        for endpoint in ENDPOINTS {
            let path = endpoint.path;
            let name = path.trim_start_matches("/v1/session/");
            let routes = Routes::from_plan(&json!({"requested_groups":[endpoint.group]}))
                .map_err(|e| e.message)?;
            let mut body = json!({"target":"box-a:u-0123456789abcdef0123456789abcdef",
                "launch_id":"abcdef0123456789abcdef0123456789","conversation_revision":"3",
                "expected_session":"thread"});
            if name == "title" {
                body["text"] = json!("Plan");
            } else {
                body["confirm"] = json!(name);
                body["expected_phase"] = json!("live");
            }
            let post = |data: &Value| request("POST", path, &data.to_string());
            for other in ENDPOINTS.iter().filter(|other| other.path != path) {
                assert_eq!(
                    routes
                        .route(&request("POST", other.path, "{}"))
                        .err()
                        .map(|e| e.status),
                    Some(404)
                );
            }
            let check = |data: &Value| -> Result<(), Box<dyn std::error::Error>> {
                let call = routes.route(&post(data)).map_err(|_| "route")?.invocation;
                let checked = crate::cli::validate_invocation(&call).map_err(|e| e.message)?;
                assert_eq!(checked.command.wire(), name);
                for (key, value) in &call.arguments {
                    assert_eq!(&checked.arguments[key], value);
                }
                Ok(())
            };
            check(&body)?;
            for key in body.as_object().ok_or("body")?.keys() {
                let mut bad = body.clone();
                bad.as_object_mut().ok_or("body")?.remove(key);
                assert!(routes.route(&post(&bad)).is_err());
            }
            for (key, value) in [
                ("target", "box-a:planner"),
                ("account", "stub:team"),
                ("clear", "yes"),
                ("confirm", "all"),
                ("text", "a\nb"),
                ("expected_phase", "unknown"),
                ("with_lanes", "no"),
            ] {
                let mut bad = body.clone();
                bad[key] = json!(value);
                assert!(routes.route(&post(&bad)).is_err());
            }
            if name == "title" {
                body.as_object_mut().ok_or("body")?.remove("text");
                body["expected_session"] = json!("");
                body["clear"] = json!("yes");
                check(&body)?;
            } else {
                body["with_lanes"] = json!("yes");
                assert_eq!(check(&body).is_ok(), name != "restart");
                body.as_object_mut().ok_or("body")?.remove("with_lanes");
                body["expected_phase"] = json!("stopped");
                assert_eq!(check(&body).is_ok(), name != "stop");
            }
        }
        Ok(())
    }
}
