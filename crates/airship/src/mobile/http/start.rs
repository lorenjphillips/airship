use super::*;
use airship_engine::{config, runtimes::accounts, secrets};

pub(super) const ENDPOINTS: &[Endpoint] = &[Endpoint {
    group: Some("start"),
    ..Endpoint::base("POST", "/v1/start", Operation::Start)
}];

pub(super) fn arguments(body: &[u8]) -> Result<(String, Value), Failure> {
    let invalid = || Failure::refused(400);
    let mut fields = flat_object(body)?;
    let host = fields.remove("host").ok_or_else(invalid)?;
    let role = fields.remove("role").ok_or_else(invalid)?;
    let cwd = fields.remove("cwd").ok_or_else(invalid)?;
    let id = fields.remove("request_id").ok_or_else(invalid)?;
    if !config::valid_id(&host)
        || !matches!(role.as_str(), "agent" | "orchestrator")
        || !lower_hex(&id, 32)
        || cwd.len() > 512
        || cwd.chars().any(char::is_control)
        || !(cwd == "~" || cwd.starts_with("~/") || cwd.starts_with('/'))
    {
        return Err(invalid());
    }
    let mut args = json!({"name":format!("thread-{id}"),"request_id":id,"role":role,"cwd":cwd});
    match (fields.remove("idle").as_deref(), fields.remove("prompt")) {
        (Some("yes"), None) => args["idle"] = json!(true),
        (None, Some(prompt)) if prompt.len() > 16384 => return Err(Failure::refused(413)),
        (None, Some(prompt)) if !prompt.trim().is_empty() && !prompt.contains('\0') => {
            args["prompt"] = json!(prompt);
        }
        _ => return Err(invalid()),
    }
    if let Some(flag) = fields.remove("worktree") {
        if flag != "yes" {
            return Err(invalid());
        }
        args["worktree"] = json!(true);
    }
    if let Some(runtime) = fields.remove("runtime") {
        if !config::valid_id(&runtime) || runtime == "none" {
            return Err(invalid());
        }
        if let Some(account) = fields.remove("account") {
            if !account
                .split_once(':')
                .is_some_and(|(prefix, name)| prefix == runtime && accounts::valid_name(name))
            {
                return Err(invalid());
            }
            args["account"] = json!(account);
        }
        args["runtime"] = json!(runtime);
    }
    if let Some(tier) = fields.remove("tier") {
        if !config::tiers::valid_name(&tier) {
            return Err(invalid());
        }
        args["tier"] = json!(tier);
    }
    for (key, limit) in [("model", 1024), ("effort", 64)] {
        if let Some(value) = fields.remove(key) {
            args[key] = settings::choice(value, limit)?;
        }
    }
    if let Some(provider) = fields.remove("provider") {
        if args.get("model").is_none() || !provider.is_empty() && !secrets::valid_id(&provider) {
            return Err(invalid());
        }
        args["provider"] = json!(provider);
    }
    if !fields.is_empty() {
        return Err(invalid());
    }
    Ok((host, args))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::http::tests::request;

    #[test]
    fn start_maps_one_reviewed_request() -> Result<(), Box<dyn std::error::Error>> {
        let named = arguments(
            br#"{"host":"local","role":"agent","cwd":"~","idle":"yes","request_id":"0123456789abcdef0123456789abcdef"}"#,
        )
        .map_err(|_| "start")?;
        assert!(airship_engine::titles::placeholder(
            named.1["name"].as_str().unwrap_or_default()
        ));
        let routes =
            Routes::from_plan(&json!({"requested_groups":["start"]})).map_err(|e| e.message)?;
        let reads =
            Routes::from_plan(&json!({"requested_groups":["launch-read","framework-read"]}))
                .map_err(|e| e.message)?;
        let post = |body: &Value| request("POST", "/v1/start", &body.to_string());
        let id = "0123456789abcdef0123456789abcdef";
        let idle = json!({"host":"box-a","request_id":id,"cwd":"~/Garden","role":"agent","idle":"yes","tier":"review"});
        let prompt = " --branch=main\n 🌻 e\u{301}  ";
        let body = json!({"host":"box-a","request_id":id,"cwd":"/花/Blue sky","role":"orchestrator",
            "worktree":"yes","prompt":prompt,"runtime":"stub","account":"stub:team",
            "model":"sample","provider":"lab","effort":"high"});
        for (input, expected) in [
            (
                &idle,
                json!({"request_id":id,"name":format!("thread-{id}"),"role":"agent","cwd":"~/Garden","idle":true,"tier":"review"}),
            ),
            (
                &body,
                json!({"request_id":id,"name":format!("thread-{id}"),"role":"orchestrator","cwd":"/花/Blue sky",
                "worktree":true,"prompt":prompt,"runtime":"stub","account":"stub:team","model":"sample","provider":"lab","effort":"high"}),
            ),
        ] {
            assert_eq!(reads.route(&post(input)).err().map(|e| e.status), Some(404));
            let call = routes.route(&post(input)).map_err(|_| "route")?.invocation;
            assert_eq!(call.command, CommandId::Start);
            assert_eq!(json!(call.options), json!({"client":"app","host":"box-a"}));
            assert_eq!(json!(call.arguments), expected);
            let checked = crate::cli::validate_invocation(&call).map_err(|e| e.message)?;
            for (key, value) in call.arguments {
                assert_eq!(checked.arguments[&key], value);
            }
        }
        for (key, value) in [
            ("host", "auto"),
            ("host", "all"),
            ("role", "lane"),
            ("role", "custom"),
            ("cwd", "."),
            ("cwd", "~/a\n"),
            ("prompt", " \n"),
            ("prompt", "a\0b"),
            ("request_id", "short"),
            ("idle", "yes"),
            ("worktree", "false"),
            ("runtime", "none"),
            ("account", "other:team"),
            ("tier", "bad tier"),
            ("provider", "../lab"),
            ("model", "\n"),
            ("model", "--x"),
            ("effort", "-x"),
            ("effort", "  --x"),
            ("effort", "   "),
            ("model", "x\u{85}"),
            ("name", "other"),
            ("flags", "--force"),
            ("allow_shared_worktree", "yes"),
            ("bootstrap", "script"),
            ("permissions", "auto"),
            ("prompt_file", "/file"),
            ("branch", "other"),
        ] {
            let mut bad = body.clone();
            bad[key] = json!(value);
            assert!(routes.route(&post(&bad)).is_err(), "{key}");
        }
        for key in [
            "request_id",
            "cwd",
            "role",
            "host",
            "prompt",
            "model",
            "runtime",
        ] {
            let mut bad = body.clone();
            bad.as_object_mut().ok_or("body")?.remove(key);
            assert!(routes.route(&post(&bad)).is_err(), "{key}");
        }
        let mut large = body.clone();
        large["prompt"] = json!("🌻".repeat(4097));
        assert_eq!(
            routes.route(&post(&large)).err().map(|e| e.status),
            Some(413)
        );
        assert!(
            routes
                .route(&request("POST", "/v1/start?force=yes", &body.to_string()))
                .is_err()
        );
        Ok(())
    }
}
