use super::*;

impl Endpoint {
    const fn report(path: &'static str, group: &'static str, command: CommandId) -> Self {
        Self {
            method: "GET",
            path,
            group: Some(group),
            operation: Operation::Report(command),
        }
    }
}

pub(super) const ENDPOINTS: &[Endpoint] = &[
    Endpoint::report("/v1/usage", "usage", CommandId::Usage),
    Endpoint::report("/v1/usage/accounts", "usage", CommandId::AccountsLs),
    Endpoint::report("/v1/providers", "providers", CommandId::ProvidersLs),
    Endpoint::report(
        "/v1/providers/roster",
        "providers",
        CommandId::LaunchOptions,
    ),
];

pub(super) fn host(query: &str) -> Result<&str, Failure> {
    query
        .strip_prefix("host=")
        .filter(|id| airship_engine::config::valid_id(id))
        .ok_or_else(|| Failure::refused(400))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::http::tests::request;

    #[test]
    fn reports_require_their_group_and_one_host() -> Result<(), Box<dyn std::error::Error>> {
        for (path, command, group, other) in [
            ("usage", CommandId::Usage, "usage", "providers"),
            (
                "usage/accounts",
                CommandId::AccountsLs,
                "usage",
                "providers",
            ),
            ("providers", CommandId::ProvidersLs, "providers", "usage"),
            (
                "providers/roster",
                CommandId::LaunchOptions,
                "providers",
                "usage",
            ),
        ] {
            let get = |query: &str| request("GET", &format!("/v1/{path}{query}"), "");
            let valid = get("?host=box-a");
            assert!(
                Routes::from_plan(&json!({}))
                    .map_err(|e| e.message)?
                    .route(&valid)
                    .is_err()
            );
            let enabled = |name| {
                Routes::from_plan(&json!({"requested_groups":[name]})).map_err(|e| e.message)
            };
            assert!(enabled(other)?.route(&valid).is_err());
            let routes = enabled(group)?;
            assert_eq!(json!(routes.capabilities()), json!([group]));
            let read = routes.route(&valid).map_err(|_| "route")?;
            assert!(read.report && !read.stream);
            let call = read.invocation;
            crate::cli::validate_invocation(&call).map_err(|e| e.message)?;
            assert_eq!(call.command, command);
            assert_eq!(json!(call.options), json!({"host":"box-a","client":"app"}));
            assert!(call.arguments.is_empty());
            for query in [
                "",
                "?host=all",
                "?host=auto",
                "?host=a&host=b",
                "?host=a&refresh=true",
                "?host=a%26b",
            ] {
                assert!(routes.route(&get(query)).is_err());
            }
            assert!(routes.route(&request("POST", &valid.target, "{}")).is_err());
        }
        Ok(())
    }
}
