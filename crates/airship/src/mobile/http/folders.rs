use super::{Failure, Route, decode};
use crate::service::error;
use airship_protocol::public::{Envelope, FolderPage};
use serde_json::{Map, Value, json};

pub(super) fn arguments(query: &str) -> Result<(String, Value), Failure> {
    let invalid = || Failure::refused(400);
    if query.contains(['?', '#']) {
        return Err(invalid());
    }
    let mut fields = Map::new();
    for pair in query.split('&') {
        let (key, encoded) = pair.split_once('=').ok_or_else(invalid)?;
        let bound = match key {
            "host" => 32,
            "path" => 512,
            "prefix" => 128,
            "limit" => 3,
            _ => return Err(invalid()),
        };
        let value = decode(encoded)?;
        if value.len() > bound {
            return Err(Failure::refused(413));
        }
        if value.chars().any(char::is_control)
            || fields.insert(key.into(), Value::String(value)).is_some()
        {
            return Err(invalid());
        }
    }
    let field = |key: &str| fields.get(key).and_then(Value::as_str).ok_or_else(invalid);
    let host = field("host")?.to_owned();
    let path = field("path")?;
    let limit = field("limit")?;
    let count = limit.parse::<u8>().map_err(|_| invalid())?;
    if !airship_engine::config::valid_id(&host)
        || !(path == "~" || path.starts_with("~/") || path.starts_with('/'))
        || field("prefix")?.contains('/')
        || !(1..=100).contains(&count)
        || count.to_string() != limit
    {
        return Err(invalid());
    }
    fields.remove("host");
    Ok((host, Value::Object(fields)))
}

impl Route {
    pub(in crate::mobile) fn project_folders(&self, reply: &mut Envelope) {
        let host = self.invocation.options["host"].as_str().unwrap_or_default();
        let limit = self.invocation.arguments["limit"]
            .as_str()
            .and_then(|n| n.parse().ok())
            .unwrap_or_default();
        reply.warnings.clear();
        if let Some(failure) = &mut reply.error {
            if failure.code == "partial" {
                *failure = error("partial", "Folder list incomplete");
            } else {
                *failure = error(&failure.code, "Folder unavailable");
                reply.data = Value::Null;
                return;
            }
        }
        if project(reply, host, limit).is_none() {
            *reply = Envelope::failure("folders", host, error("internal", "Invalid folder page"));
        }
    }
}

fn project(reply: &mut Envelope, host: &str, limit: usize) -> Option<()> {
    let mut page: FolderPage = serde_json::from_value(reply.data.take()).ok()?;
    if reply.host != host || page.host != host {
        return None;
    }
    page.truncated |= page.entries.len() > limit;
    page.entries.truncate(limit);
    reply.data = json!(page);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::super::{Routes, tests::request};
    use super::*;

    #[test]
    fn only_explicit_single_host_folder_reads() -> Result<(), Box<dyn std::error::Error>> {
        let get = |query: &str| request("GET", &format!("/v1/folders?{query}"), "");
        let query = "host=box-a&path=~%2FA%20%2B%26%25%CE%BB&prefix=ab%3F&limit=40";
        let enabled = |groups: &[&str]| {
            Routes::from_plan(&json!({"requested_groups":groups})).map_err(|e| e.message)
        };
        for groups in [&[][..], &["launch-read"]] {
            assert!(enabled(groups)?.route(&get(query)).is_err());
        }
        let routes = enabled(&["folders-read"])?;
        let route = routes.route(&get(query)).map_err(|_| "folders route")?;
        assert!(!route.stream && !route.report);
        let call = route.invocation;
        assert_eq!(call.command.wire(), "folders");
        assert_eq!(json!(call.options), json!({"client":"app","host":"box-a"}));
        let checked = crate::cli::validate_invocation(&call).map_err(|e| e.message)?;
        assert_eq!(
            json!(checked.arguments),
            json!({"path":"~/A +&%λ","prefix":"ab?","limit":"40"})
        );
        assert!(
            routes
                .route(&request("POST", &get(query).target, "{}"))
                .is_err()
        );
        let valid = "host=box-a&path=~&prefix=&limit=100";
        assert!(routes.route(&get(valid)).is_ok());
        for (key, bad) in [
            ("box-a", "auto"),
            ("box-a", "%61ll"),
            ("box-a", "box-a&host=box-b"),
            ("~", "relative"),
            ("~", "%FF"),
            ("~", "/%00"),
            ("~", &format!("/{}", "x".repeat(512))),
            ("prefix=", ""),
            ("prefix=", "prefix=%2F"),
            ("prefix=", &format!("prefix={}", "λ".repeat(65))),
            ("100", "0"),
            ("100", "01"),
            ("100", "101"),
            ("100", "1&operator=true"),
        ] {
            assert!(
                routes.route(&get(&valid.replace(key, bad))).is_err(),
                "{bad}"
            );
        }
        Ok(())
    }

    #[test]
    fn older_hosts_cannot_exceed_the_requested_page() -> Result<(), Box<dyn std::error::Error>> {
        let row = json!({"name":"x","path":"/x","repository":false,"symlink":false});
        let data = json!({"host":"box-a","home":"/","path":"/","parent":null,
                          "entries":[row,row],"truncated":false,"extra":"omit"});
        let mut reply = Envelope::success("folders", "box-a", data);
        project(&mut reply, "box-a", 1).ok_or("projection")?;
        assert_eq!(reply.data["truncated"], true);
        assert_eq!(reply.data["entries"], json!([row]));
        assert!(reply.data.get("extra").is_none());
        assert!(project(&mut reply, "box-b", 1).is_none());
        Ok(())
    }
}
