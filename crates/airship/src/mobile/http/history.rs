use super::*;

pub(super) const ENDPOINTS: &[Endpoint] = &[
    Endpoint {
        group: Some("history-read"),
        ..Endpoint::base("GET", "/v1/history", Operation::History)
    },
    Endpoint {
        group: Some("history-resume"),
        ..Endpoint::base("POST", "/v1/history/resume", Operation::Resume)
    },
];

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
