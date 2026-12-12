use super::*;

pub(super) const ENDPOINTS: &[Endpoint] = &[
    Endpoint {
        group: Some("search"),
        ..Endpoint::base("POST", "/v1/search", Operation::Search)
    },
    Endpoint {
        group: Some("history-read"),
        ..Endpoint::base("GET", "/v1/history", Operation::History)
    },
    Endpoint {
        group: Some("history-resume"),
        ..Endpoint::base("POST", "/v1/history/resume", Operation::Resume)
    },
];

pub(super) fn search(body: &[u8]) -> Result<Value, Failure> {
    let invalid = || Failure::refused(400);
    let mut fields = flat_object(body)?;
    let query = fields.remove("query").ok_or_else(invalid)?;
    if query.trim().is_empty() || query.contains('\0') || query.chars().count() > 256 {
        return Err(invalid());
    }
    let mut arguments = json!({"query":query,"limit":"30"});
    if let Some(before) = fields.remove("before") {
        if before.len() > 24576
            || before.trim().is_empty()
            || !before.bytes().all(|byte| (32..=126).contains(&byte))
        {
            return Err(invalid());
        }
        arguments["before"] = json!(before);
    }
    if !fields.is_empty() {
        return Err(invalid());
    }
    Ok(arguments)
}

pub(super) fn resume(body: &[u8]) -> Result<(String, Value), Failure> {
    let invalid = || Failure::refused(400);
    let mut fields = flat_object(body)?;
    let host = fields.remove("host").ok_or_else(invalid)?;
    let id = fields.remove("id").ok_or_else(invalid)?;
    let name = fields.remove("name").ok_or_else(invalid)?;
    if !fields.is_empty()
        || !airship_engine::config::valid_id(&host)
        || !id.strip_prefix("h-").is_some_and(|hex| lower_hex(hex, 12))
        || !airship_engine::units::valid_name(&name)
    {
        return Err(invalid());
    }
    Ok((host, json!({"id":id,"as_":name})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::http::tests::request;

    #[test]
    fn search_is_opt_in_literal_and_bounded() -> Result<(), Box<dyn std::error::Error>> {
        let routes =
            Routes::from_plan(&json!({"requested_groups":["search"]})).map_err(|e| e.message)?;
        let disabled =
            Routes::from_plan(&json!({"requested_groups":["transcript","history-read"]}))
                .map_err(|e| e.message)?;
        let post = |body: &str| request("POST", "/v1/search", body);
        let query = "--host all +?&\ne\u{301}🌱 ";
        let body = json!({"query":query,"before":"abc+?&="}).to_string();
        assert!(disabled.route(&post(&body)).is_err());
        assert!(routes.route(&request("GET", "/v1/search", "")).is_err());
        assert!(
            routes
                .route(&request("POST", "/v1/search?query=x", &body))
                .is_err()
        );
        let call = routes.route(&post(&body)).map_err(|_| "route")?.invocation;
        let checked = crate::cli::validate_invocation(&call).map_err(|e| e.message)?;
        assert_eq!(checked.arguments, call.arguments);
        assert_eq!(call.command, CommandId::Search);
        assert_eq!(json!(call.options), json!({"host":"all","client":"app"}));
        assert_eq!(
            json!(call.arguments),
            json!({"query":query,"before":"abc+?&=","limit":"30"})
        );
        assert!(
            routes
                .route(&post(&json!({"query":"🌱".repeat(256)}).to_string()))
                .is_ok()
        );
        for bad in [
            r#"{"query":" "}"#,
            r#"{"query":"x\u0000"}"#,
            r#"{"query":"x","query":"y"}"#,
            r#"{"query":"x","limit":"100"}"#,
            r#"{"query":"x","host":"box"}"#,
            r#"{"query":"x","before":""}"#,
            r#"{"query":"x","before":1}"#,
            r#"{"query":"x","before":"é"}"#,
            &json!({"query":"🌱".repeat(257)}).to_string(),
            &json!({"query":"x","before":"a".repeat(24577)}).to_string(),
        ] {
            assert!(routes.route(&post(bad)).is_err());
        }
        Ok(())
    }

    #[test]
    fn one_host_fixed_limit_and_independent_resume() -> Result<(), Box<dyn std::error::Error>> {
        let routes = |groups: Value| {
            Routes::from_plan(&json!({"requested_groups":groups})).map_err(|e| e.message)
        };
        let read = routes(json!(["history-read"]))?;
        let write = routes(json!(["history-resume"]))?;
        let get = |host: &str| request("GET", &format!("/v1/history?host={host}"), "");
        let post = |body: &Value| request("POST", "/v1/history/resume", &body.to_string());
        let body = json!({"host":"box-a","id":"h-123456abcdef","name":"new_name"});
        for (enabled, disabled, req, cmd, args) in [
            (
                &read,
                &write,
                get("box-a"),
                CommandId::HistoryLs,
                json!({"limit":"100"}),
            ),
            (
                &write,
                &read,
                post(&body),
                CommandId::HistoryResume,
                json!({"id":"h-123456abcdef","as_":"new_name"}),
            ),
        ] {
            assert!(routes(json!([]))?.route(&req).is_err());
            assert!(disabled.route(&req).is_err());
            let call = enabled.route(&req).map_err(|_| "route")?.invocation;
            crate::cli::validate_invocation(&call).map_err(|e| e.message)?;
            assert_eq!(call.command, cmd);
            assert_eq!(json!(call.options), json!({"host":"box-a","client":"app"}));
            assert_eq!(json!(call.arguments), args);
        }
        for bad in ["", "auto", "all", "box-a&limit=101", "box-a&host=box-b"] {
            assert!(read.route(&get(bad)).is_err());
        }
        for (key, bad) in [
            ("host", "all"),
            ("host", "auto"),
            ("id", "planner"),
            ("id", "h-123456abcdeg"),
            ("name", "a:b"),
            ("force", "yes"),
        ] {
            let mut fields = body.clone();
            fields[key] = json!(bad);
            assert!(write.route(&post(&fields)).is_err());
        }
        assert!(
            write
                .route(&request("POST", "/v1/history/forget", &body.to_string()))
                .is_err()
        );
        Ok(())
    }
}
