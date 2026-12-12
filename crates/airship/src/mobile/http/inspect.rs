use super::*;

pub(super) const ENDPOINTS: &[Endpoint] = &[
    Endpoint {
        group: Some("inspect"),
        ..Endpoint::base("GET", "/v1/host-status", Operation::HostStatus)
    },
    Endpoint {
        group: Some("inspect"),
        ..Endpoint::base("GET", "/v1/lane-result", Operation::LaneResult)
    },
];

fn prose(text: &str) -> Option<String> {
    static MARKERS: std::sync::LazyLock<Result<regex::Regex, regex::Error>> =
        std::sync::LazyLock::new(|| {
            regex::Regex::new(
                r"--|secret|password|bearer|api[_-]key|argv|(?:^|[^a-z0-9])(?:token(?:$|[^a-z0-9])|sk-|ghp_)",
            )
        });
    if text.trim().is_empty()
        || text.contains(['/', '\\', '=', '`', '$', '|', ';', '<', '>'])
        || text.chars().any(char::is_control)
        || MARKERS.as_ref().ok()?.is_match(&text.to_ascii_lowercase())
        || text.split_whitespace().any(|word| word.len() > 64)
    {
        return None;
    }
    Some(text.chars().take(512).collect())
}

fn link(raw: &str) -> bool {
    let Some(rest) = raw.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or_default();
    raw.len() <= 512
        && host.len() <= 253
        && host.contains('.')
        && host.split('.').all(|s| {
            !s.is_empty()
                && s.len() <= 63
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
        && rest
            .split('/')
            .all(|s| s.is_empty() || s != "." && s != ".." && prose(s).is_some())
        && rest
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/-._~".contains(&c))
}

fn entries(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .as_array()
        .map_or_else(|| std::slice::from_ref(value), Vec::as_slice)
        .iter()
        .filter(|item| !item.is_null())
        .take(16)
}

fn result(row: &Value) -> Value {
    let status = row["status"]
        .as_str()
        .filter(|s| matches!(*s, "done" | "ok" | "failed" | "blocked"));
    let summary = row["summary"].as_str().and_then(prose);
    let commits: Vec<_> = entries(&row["commits"])
        .filter_map(|v| {
            v.as_str()
                .or_else(|| v["sha"].as_str())
                .or_else(|| v["id"].as_str())
        })
        .filter(|s| (7..=64).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .collect();
    let mut links = Vec::new();
    for key in ["links", "chips", "commits"] {
        for item in entries(&row[key]) {
            if let Some(url) = item["url"].as_str().or_else(|| item.as_str())
                && links.len() < 16
                && link(url)
                && !links.contains(&url)
            {
                links.push(url);
            }
        }
    }
    let mut out = json!({"status":status,"summary":summary,"commits":commits,"links":links});
    for key in ["blocked", "assumed", "denied"] {
        let notes: Vec<_> = entries(&row[key])
            .map(|v| {
                let note = if key == "denied" {
                    v["reason"].as_str().and_then(prose)
                } else if let Some(question) = v["question"].as_str().and_then(prose) {
                    Some(match v["recommend"].as_str().and_then(prose) {
                        Some(next) => format!("{question} — {next}"),
                        None => question,
                    })
                } else {
                    v.as_str().and_then(prose)
                };
                note.unwrap_or_else(|| "Review on Mac".into())
            })
            .collect();
        out[key] = json!(notes);
    }
    out
}

impl Routes {
    pub(in crate::mobile) fn encode(&self, envelope: &Envelope) -> io::Result<Vec<u8>> {
        if envelope.command == CommandId::Show.wire() {
            return serde_json::to_vec(&lane(envelope)).map_err(io::Error::other);
        }
        if envelope.command != CommandId::Status.wire() {
            return serde_json::to_vec(envelope).map_err(io::Error::other);
        }
        let mut status = serde_json::to_value(envelope).map_err(io::Error::other)?;
        project_status(&mut status);
        status["mobile_capabilities"] = json!(self.capabilities());
        serde_json::to_vec(&status).map_err(io::Error::other)
    }
}

fn project_status(envelope: &mut Value) {
    if let Some(details) = envelope
        .pointer_mut("/error/details")
        .and_then(Value::as_object_mut)
    {
        details.remove("data");
    }
    if let Some(hosts) = envelope
        .pointer_mut("/data/hosts")
        .and_then(Value::as_array_mut)
    {
        for host in hosts {
            if let Some(units) = host.get_mut("units").and_then(Value::as_array_mut) {
                for unit in units {
                    if let Some(row) = unit.get_mut("result").filter(|r| !r.is_null()) {
                        *row = result(row);
                    }
                }
            }
        }
    }
}

fn lane(envelope: &Envelope) -> Envelope {
    let unit = &envelope.data["unit"];
    let id = unit["unit_id"].as_str().unwrap_or_default();
    let launch = unit["launch_id"].as_str().unwrap_or_default();
    if !envelope.ok
        || envelope.error.is_some()
        || unit["host"] != envelope.host
        || !airship_engine::config::valid_id(&envelope.host)
        || !id.strip_prefix("u-").is_some_and(|hex| lower_hex(hex, 32))
        || !lower_hex(launch, 32)
        || !(unit["role"] == "lane"
            || matches!(unit["process_kind"].as_str(), Some("runner" | "command")))
    {
        return Envelope::failure(
            "show",
            "controller",
            super::super::error("unit_not_found", "Lane result unavailable"),
        );
    }
    let data = &envelope.data;
    let recorded = data["result"].as_object().map(|_| result(&data["result"]));
    Envelope::success(
        "show",
        &envelope.host,
        json!({"unit_id":id,"launch_id":launch,"result":recorded,
        "exit":data["exit"].as_u64().filter(|code| *code<=255),"finished":data["finished"].as_u64()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mobile::http::tests::request;

    const ID: &str = "u-0123456789abcdef0123456789abcdef";

    #[test]
    fn scoped_reads_require_opt_in() -> Result<(), Box<dyn std::error::Error>> {
        let off = Routes::from_plan(&json!({})).map_err(|e| e.message)?;
        let on =
            Routes::from_plan(&json!({"requested_groups":["inspect"]})).map_err(|e| e.message)?;
        for (path, command) in [
            ("/v1/host-status?host=box".to_owned(), CommandId::Status),
            (
                format!("/v1/lane-result?target=box%3A{ID}"),
                CommandId::Show,
            ),
        ] {
            let get = request("GET", &path, "");
            assert!(off.route(&get).is_err());
            assert!(on.route(&request("POST", &path, "")).is_err());
            assert!(
                on.route(&request("GET", &format!("{path}&raw=true"), ""))
                    .is_err()
            );
            let call = on.route(&get).map_err(|_| "route")?.invocation;
            crate::cli::validate_invocation(&call).map_err(|e| e.message)?;
            assert_eq!(call.command, command);
            assert_eq!(call.options["client"], "app");
            if command == CommandId::Show {
                assert_eq!(call.arguments["target"], format!("box:{ID}"));
            } else {
                assert_eq!(call.options["host"], "box");
            }
        }
        for path in [
            "/v1/host-status?host=all",
            "/v1/lane-result?target=box:unit",
        ] {
            assert!(on.route(&request("GET", path, "")).is_err());
        }
        Ok(())
    }

    #[test]
    fn credential_markers_respect_word_boundaries() {
        assert!(prose("task-runner risk-free tokenizer").is_some());
        assert!(link("https://example.test/org/tokenizer/pull/4"));
        for marker in ["token", "Access_TOKEN: value", "use sk-demo", "ghp_example"] {
            assert!(prose(marker).is_none());
        }
    }

    #[test]
    fn result_is_bounded_and_drops_private_material() -> Result<(), Box<dyn std::error::Error>> {
        let routes =
            Routes::from_plan(&json!({"requested_groups":["inspect"]})).map_err(|e| e.message)?;
        let secret = json!({"argv":["private"],"log":"/private/output","env":{"TOKEN":"private"}});
        let result = json!({"status":"failed","summary":"checks failed ".repeat(7000),"data":secret,
            "links":[{"url":"file:///private"},{"url":"https://private@example.test"},
                {"url":"https://example.test/?token=private"},{"url":"https://example.test/review/4","label":"private"}],
            "chips":[{"url":"https://example.test/review/4"}],
            "blocked":[{"question":"Retry?","recommend":"Wait","args":secret}],
            "assumed":["/private/log","Bearer private","Use demo"],"denied":["private command",{"reason":"Policy","input":secret}],
            "commits":[{"sha":"abc1234","body":"private"},"private", "def3456"]});
        let unit =
            json!({"host":"box","role":"lane","unit_id":ID,"launch_id":&ID[2..],"result":result});
        let raw = json!({"unit":unit,"result":result,"spec":secret,"paths":secret,"exec":secret,"exit":1});
        let show = Envelope::success("show", "box", raw);
        let bytes = routes.encode(&show)?;
        assert!(bytes.len() < 2048 && !std::str::from_utf8(&bytes)?.contains("private"));
        let value: Value = serde_json::from_slice(&bytes)?;
        let row = &value["data"]["result"];
        assert_eq!(row["links"], json!(["https://example.test/review/4"]));
        assert_eq!(row["commits"], json!(["abc1234", "def3456"]));
        assert_eq!(row["blocked"][0], "Retry? — Wait");
        assert_eq!(row["assumed"][2], "Use demo");
        assert_eq!(row["denied"][1], "Policy");
        let status = Envelope::success("status", "box", json!({"hosts":[{"units":[unit]}]}));
        let wire: Value = serde_json::from_slice(&routes.encode(&status)?)?;
        assert_eq!(&wire["data"]["hosts"][0]["units"][0]["result"], row);
        let mut error = crate::service::error("partial", "private");
        error.details = secret;
        let failure = Envelope::failure("show", "box", error);
        assert!(!std::str::from_utf8(&routes.encode(&failure)?)?.contains("private"));
        Ok(())
    }
}
