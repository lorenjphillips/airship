use super::*;
use airship_engine::{config, secrets};
use std::path::Path;

pub(super) const ENDPOINT: Endpoint = Endpoint {
    group: Some("lane"),
    ..Endpoint::base("POST", "/v1/lane", Operation::Lane)
};

pub(super) fn arguments(body: &[u8]) -> Result<(String, Value), Failure> {
    let invalid = || Failure::refused(400);
    let mut fields = flat_object(body)?;
    let host = fields.remove("host").ok_or_else(invalid)?;
    let role = fields.remove("role").ok_or_else(invalid)?;
    if !config::valid_id(&host)
        || !config::tiers::valid_name(&role)
        || role.starts_with('-')
        || matches!(role.as_str(), "lane" | "run" | "ls" | "stop" | "reap")
    {
        return Err(invalid());
    }
    let mut args = json!({"role":role});
    for (key, value) in fields {
        let single = || {
            !value.is_empty()
                && value.trim() == value
                && !value
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        };
        let valid = match key.as_str() {
            "ref" => single() && value.len() <= 256 && !value.starts_with('-'),
            "prompt" => !value.trim().is_empty() && value.len() <= 16384 && !value.contains('\0'),
            "tier" => config::tiers::valid_name(&value),
            "model" => single() && value.len() <= 1024 && !value.starts_with('-'),
            "provider" => value.is_empty() || secrets::valid_id(&value),
            _ => false,
        };
        if !valid {
            return Err(invalid());
        }
        args[key] = json!(value);
    }
    if args["model"].is_null() != args["provider"].is_null()
        || (!args["model"].is_null() && args["tier"].is_null())
    {
        return Err(invalid());
    }
    Ok((host, args))
}

async fn catalog(home: &Path, command: CommandId) -> Option<Value> {
    let read = Invocation {
        command,
        arguments: Default::default(),
        options: serde_json::Map::from_iter([("client".into(), json!("app"))]),
    };
    let reply = crate::client::request_envelope(home, read).await.ok()?;
    (reply.ok
        && reply.command == command.wire()
        && reply.schema == "airship/v1"
        && reply.error.is_none())
    .then_some(reply.data)
}

pub(in crate::mobile) async fn advertised(home: &Path, call: &Invocation) -> bool {
    let (Some(roles), Some(tiers)) = (
        catalog(home, CommandId::RoleLs).await,
        catalog(home, CommandId::TiersLs).await,
    ) else {
        return false;
    };
    allowed(&json!(call.arguments), &roles, &tiers)
}

fn named<'a>(rows: &'a Value, name: &Value) -> Option<&'a Value> {
    let mut matches = rows.as_array()?.iter().filter(|row| row["name"] == *name);
    let found = matches.next()?;
    matches.next().is_none().then_some(found)
}

fn allowed(args: &Value, roles: &Value, tiers: &Value) -> bool {
    let Some(role) = named(&roles["roles"], &args["role"]) else {
        return false;
    };
    if role["kind"] != "lane" || role["flags"] != json!([]) {
        return false;
    }
    match (role["ref"]["type"].as_str(), args["ref"].as_str()) {
        (Some("none"), None) => (),
        (Some("issue" | "pr" | "text"), Some(reference)) => {
            if let Some(pattern) = role["ref"]["pattern"].as_str()
                && (pattern.len() > 512
                    || !regex::RegexBuilder::new(pattern)
                        .size_limit(262144)
                        .build()
                        .is_ok_and(|re| re.is_match(reference)))
            {
                return false;
            }
        }
        _ => return false,
    }
    if args["tier"].is_null() {
        return role["default_tier"].is_null();
    }
    let Some(tier) = named(&tiers["tiers"], &args["tier"]) else {
        return false;
    };
    args["model"].is_null()
        || tier["options"].as_array().is_some_and(|options| {
            options.iter().any(|item| {
                item["model"] == args["model"]
                    && item["provider"].as_str().unwrap_or("") == args["provider"]
                    && (role["runtime"].is_null() || role["runtime"] == item["runtime"])
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::http::tests::request;

    #[test]
    fn configured_lane_only() -> Result<(), Box<dyn std::error::Error>> {
        let routes = |groups: Value| {
            Routes::from_plan(&json!({"requested_groups":groups})).map_err(|e| e.message)
        };
        let disabled = routes(json!(["launch-read", "framework-read"]))?;
        let enabled = routes(json!(["lane"]))?;
        let post = |body: &Value| request("POST", "/v1/lane", &body.to_string());
        let mut body = json!({"host":"box-a","role":"inspect","ref":"42","tier":"review",
            "model":"sample","provider":"lab","prompt":"  --set foo\n🌻  "});
        assert!(disabled.route(&post(&body)).is_err());
        let call = enabled.route(&post(&body)).map_err(|_| "lane")?.invocation;
        assert_eq!(call.command, CommandId::Lane);
        assert_eq!(json!(call.options), json!({"host":"box-a","client":"app"}));
        let checked = crate::cli::validate_invocation(&call).map_err(|e| e.message)?;
        for (key, value) in [
            ("host", "auto"),
            ("host", "all"),
            ("role", "run"),
            ("role", "lane"),
            ("ref", "--permissions=auto"),
            ("ref", "  "),
            ("ref", "a\nb"),
            ("ref", &"🌻".repeat(65)),
            ("tier", "bad tier"),
            ("model", "--flag"),
            ("prompt", " \n"),
            ("flags", "draft"),
            ("set", "x=y"),
            ("name", "other"),
            ("permissions", "ask"),
            ("argv", "tool"),
            ("script", "tool"),
            ("runtime", "none"),
            ("operator", "yes"),
        ] {
            let mut bad = body.clone();
            bad[key] = json!(value);
            assert!(enabled.route(&post(&bad)).is_err(), "{key}");
        }
        for path in ["/v1/lane/run", "/v1/lane?force=yes"] {
            assert!(
                enabled
                    .route(&request("POST", path, &body.to_string()))
                    .is_err()
            );
        }
        body.as_object_mut().ok_or("body")?.remove("host");
        assert_eq!(json!(call.arguments), body);
        assert_eq!(json!(checked.arguments), body);
        let mut roles = json!({"roles":[{"name":"inspect","kind":"lane","ref":{"type":"pr","pattern":"^[0-9]+$"},"flags":[]}]});
        let tiers = json!({"tiers":[{"name":"review","options":[{"model":"sample","provider":"lab","runtime":"stub"}]}]});
        assert!(allowed(&body, &roles, &tiers));
        for (key, value) in [
            ("ref", Value::Null),
            ("ref", json!("task")),
            ("model", json!("other")),
            ("tier", json!("missing")),
            ("provider", json!("")),
            ("role", json!("other")),
        ] {
            let mut bad = body.clone();
            bad[key] = value;
            assert!(!allowed(&bad, &roles, &tiers));
        }
        roles["roles"][0]["flags"] = json!([{"name":"extra"}]);
        assert!(!allowed(&body, &roles, &tiers));
        Ok(())
    }
}
