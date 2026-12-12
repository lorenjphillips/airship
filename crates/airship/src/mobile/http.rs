mod body;
mod folders;
mod history;
mod query;
mod queue;
mod reports;
mod send;
mod settings;
mod transcript;
use body::flat_object;
use query::{decode, guarded_target, target};

use airship_protocol::{
    CommandId,
    catalog::MOBILE_GROUPS,
    ipc::Invocation,
    public::{Envelope, ErrorRecord},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};
use tokio::io::{AsyncRead, AsyncReadExt};

struct Request {
    pub method: String,
    pub target: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Failure {
    pub status: u16,
    pub code: &'static str,
}
impl Failure {
    pub fn refused(status: u16) -> Self {
        Self {
            status,
            code: "mobile_request_refused",
        }
    }
}

fn headers(bytes: &[u8]) -> Result<Request, Failure> {
    if bytes.len() > 8192 {
        return Err(Failure::refused(431));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Failure::refused(400))?;
    let mut lines = text.split("\r\n");
    let line = lines.next().ok_or_else(|| Failure::refused(400))?;
    let parts = line.split(' ').collect::<Vec<_>>();
    if parts.len() != 3
        || parts[2] != "HTTP/1.1"
        || !parts[1].starts_with('/')
        || parts[1].len() > 2048
        || !parts[1].bytes().all(|byte| (33..127).contains(&byte))
    {
        return Err(Failure::refused(400));
    }
    let mut fields = BTreeMap::new();
    for (index, line) in lines.enumerate() {
        if index >= 64 {
            return Err(Failure::refused(431));
        }
        let (key, value) = line.split_once(':').ok_or_else(|| Failure::refused(400))?;
        if key.is_empty()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
            || value
                .bytes()
                .any(|byte| byte < 32 && byte != b'\t' || byte >= 127)
        {
            return Err(Failure::refused(400));
        }
        let key = key.to_ascii_lowercase();
        if ["transfer-encoding", "content-encoding", "expect", "origin"].contains(&key.as_str())
            || key.starts_with("sec-fetch")
            || fields
                .insert(key, value.trim_matches([' ', '\t']).to_owned())
                .is_some()
        {
            return Err(Failure::refused(403));
        }
    }
    Ok(Request {
        method: parts[0].into(),
        target: parts[1].into(),
        headers: fields,
        body: Vec::new(),
    })
}

pub(super) async fn receive(
    stream: &mut (impl AsyncRead + Unpin),
    origin: &str,
    port: u16,
    token: &str,
    routes: &Routes,
) -> Result<Route, Failure> {
    let mut bytes = Vec::new();
    let end = loop {
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        if bytes.len() >= 8192 {
            return Err(Failure::refused(431));
        }
        let mut chunk = [0u8; 1024];
        let size = stream
            .read(&mut chunk)
            .await
            .map_err(|_| Failure::refused(400))?;
        if size == 0 {
            return Err(Failure::refused(400));
        }
        bytes.extend_from_slice(&chunk[..size]);
    };
    let mut request = headers(&bytes[..end])?;
    authorize(&request, origin, port, token)?;
    let length = match request.headers.get("content-length") {
        Some(value) if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) => {
            value.parse::<usize>().map_err(|_| Failure::refused(413))?
        }
        Some(_) => return Err(Failure::refused(400)),
        None if request.method == "POST" => return Err(Failure::refused(411)),
        None => 0,
    };
    if length > 32768 {
        return Err(Failure::refused(413));
    }
    if request.method == "POST" {
        let content = request
            .headers
            .get("content-type")
            .map(|value| value.to_ascii_lowercase().replace(' ', ""));
        if !matches!(
            content.as_deref(),
            Some("application/json" | "application/json;charset=utf-8")
        ) {
            return Err(Failure::refused(415));
        }
    } else if length != 0 {
        return Err(Failure::refused(400));
    }
    request.body.extend_from_slice(&bytes[end + 4..]);
    if request.body.len() > length {
        return Err(Failure::refused(400));
    }
    request.body.resize(length, 0);
    let retained = bytes.len() - end - 4;
    stream
        .read_exact(&mut request.body[retained..])
        .await
        .map_err(|_| Failure::refused(400))?;
    routes.route(&request)
}

fn authorize(request: &Request, origin: &str, port: u16, token: &str) -> Result<(), Failure> {
    let authority = origin
        .strip_prefix("https://")
        .ok_or_else(|| Failure::refused(403))?;
    let hostname = request
        .headers
        .get("host")
        .ok_or_else(|| Failure::refused(403))?
        .to_ascii_lowercase();
    if hostname != authority
        && hostname != format!("127.0.0.1:{port}")
        && hostname != format!("localhost:{port}")
    {
        return Err(Failure::refused(403));
    }
    let bearer = request
        .headers
        .get("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    let same = bearer.len() == token.len()
        && bearer
            .bytes()
            .zip(token.bytes())
            .fold(0u8, |difference, (left, right)| difference | (left ^ right))
            == 0;
    if !same {
        return Err(Failure {
            status: 401,
            code: "mobile_unauthorized",
        });
    }
    Ok(())
}

pub(super) struct Route {
    pub invocation: Invocation,
    pub stream: bool,
    pub report: bool,
}

fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn has_unit_id(value: &str) -> bool {
    value
        .split_once(":u-")
        .is_some_and(|(_, id)| lower_hex(id, 32))
}

#[derive(Clone, Copy)]
enum Operation {
    Status,
    Stream,
    All(CommandId),
    Controller(CommandId),
    Accounts,
    Folders,
    History,
    Resume,
    Peek,
    UnitCommands,
    Interrupt,
    DialogRead,
    DialogReply,
    Transcript,
    Send,
    ConversationSend,
    Queue(CommandId),
    Answer,
    Report(CommandId),
    Settings(CommandId),
}

#[derive(Clone, Copy)]
struct Endpoint {
    method: &'static str,
    path: &'static str,
    group: Option<&'static str>,
    operation: Operation,
}

impl Endpoint {
    const fn launch_read(path: &'static str, operation: Operation) -> Self {
        Self {
            group: Some("launch-read"),
            ..Self::base("GET", path, operation)
        }
    }

    const fn base(method: &'static str, path: &'static str, operation: Operation) -> Self {
        Self {
            method,
            path,
            group: None,
            operation,
        }
    }
}

const ENDPOINTS: &[Endpoint] = &[
    Endpoint {
        group: Some("framework-read"),
        ..Endpoint::base("GET", "/v1/roles", Operation::Controller(CommandId::RoleLs))
    },
    Endpoint {
        group: Some("framework-read"),
        ..Endpoint::base(
            "GET",
            "/v1/tiers",
            Operation::Controller(CommandId::TiersLs),
        )
    },
    Endpoint::launch_read(
        "/v1/launch-options",
        Operation::All(CommandId::LaunchOptions),
    ),
    Endpoint::launch_read("/v1/projects", Operation::All(CommandId::Projects)),
    Endpoint::launch_read("/v1/accounts", Operation::Accounts),
    Endpoint {
        group: Some("folders-read"),
        ..Endpoint::base("GET", "/v1/folders", Operation::Folders)
    },
    Endpoint::base("GET", "/v1/status", Operation::Status),
    Endpoint::base("GET", "/v1/status/stream", Operation::Stream),
    Endpoint::base(
        "GET",
        "/v1/decisions",
        Operation::All(CommandId::DecisionsLs),
    ),
    Endpoint::base("GET", "/v1/peek", Operation::Peek),
    Endpoint {
        group: Some("unit-commands"),
        ..Endpoint::base("GET", "/v1/unit-commands", Operation::UnitCommands)
    },
    Endpoint {
        group: Some("interrupt"),
        ..Endpoint::base("POST", "/v1/interrupt", Operation::Interrupt)
    },
    Endpoint::base("POST", "/v1/send", Operation::Send),
    Endpoint::base("POST", "/v1/answer", Operation::Answer),
    Endpoint {
        method: "GET",
        path: "/v1/dialog",
        group: Some("dialog-read"),
        operation: Operation::DialogRead,
    },
    Endpoint {
        method: "POST",
        path: "/v1/dialog/reply",
        group: Some("dialog-reply"),
        operation: Operation::DialogReply,
    },
    Endpoint {
        group: Some("transcript"),
        ..Endpoint::base("GET", "/v1/transcript", Operation::Transcript)
    },
    Endpoint {
        method: "POST",
        path: "/v1/conversation/send",
        group: Some("conversation-send"),
        operation: Operation::ConversationSend,
    },
];

pub(super) struct Routes {
    endpoints: Vec<Endpoint>,
    capabilities: BTreeSet<&'static str>,
}

impl Routes {
    pub(super) fn from_plan(plan: &Value) -> Result<Self, ErrorRecord> {
        let invalid = || super::error("invalid_value", "invalid mobile feature group");
        let mut enabled = BTreeSet::new();
        if let Some(groups) = plan.get("requested_groups") {
            for value in groups.as_array().ok_or_else(invalid)? {
                let group = value
                    .as_str()
                    .filter(|name| MOBILE_GROUPS.contains(name))
                    .ok_or_else(invalid)?;
                enabled.insert(group);
            }
        }
        let endpoints: Vec<_> = ENDPOINTS
            .iter()
            .chain(history::ENDPOINTS)
            .chain(queue::ENDPOINTS)
            .chain(reports::ENDPOINTS)
            .chain(settings::ENDPOINTS)
            .copied()
            .filter(|endpoint| endpoint.group.is_none_or(|group| enabled.contains(group)))
            .collect();
        let capabilities = endpoints
            .iter()
            .filter_map(|endpoint| endpoint.group)
            .collect();
        Ok(Self {
            endpoints,
            capabilities,
        })
    }

    pub(super) fn capabilities(&self) -> &BTreeSet<&'static str> {
        &self.capabilities
    }

    pub(super) fn encode(&self, envelope: &Envelope) -> io::Result<Vec<u8>> {
        if envelope.command != CommandId::Status.wire() {
            return serde_json::to_vec(envelope).map_err(io::Error::other);
        }
        let mut status = serde_json::to_value(envelope).map_err(io::Error::other)?;
        status["mobile_capabilities"] = json!(self.capabilities());
        serde_json::to_vec(&status).map_err(io::Error::other)
    }

    fn route(&self, request: &Request) -> Result<Route, Failure> {
        if !matches!(request.method.as_str(), "GET" | "POST") {
            return Err(Failure::refused(405));
        }
        let (path, query) = request
            .target
            .split_once('?')
            .map_or((request.target.as_str(), None), |(path, query)| {
                (path, Some(query))
            });
        let operation = self
            .endpoints
            .iter()
            .find(|endpoint| endpoint.method == request.method && endpoint.path == path)
            .ok_or_else(|| Failure::refused(404))?
            .operation;
        let mut options = serde_json::Map::from_iter([("client".into(), json!("app"))]);
        let (command, arguments, stream) = match (operation, query) {
            (Operation::Status | Operation::Stream, None) => {
                options.insert("host".into(), json!("all"));
                (
                    CommandId::Status,
                    json!({}),
                    matches!(operation, Operation::Stream),
                )
            }
            (Operation::Controller(command), None) => (command, json!({}), false),
            (Operation::All(command), None) => {
                options.insert("host".into(), json!("all"));
                (command, json!({}), false)
            }
            (Operation::Folders, Some(query)) => {
                let (host, arguments) = folders::arguments(query)?;
                options.insert("host".into(), json!(host));
                (CommandId::Folders, arguments, false)
            }
            (Operation::Accounts, Some(query)) => {
                let host = decode(
                    query
                        .strip_prefix("host=")
                        .ok_or_else(|| Failure::refused(400))?,
                )?;
                if !airship_engine::config::valid_id(&host) {
                    return Err(Failure::refused(400));
                }
                options.insert("host".into(), json!(host));
                (CommandId::AccountsLs, json!({}), false)
            }
            (Operation::History, Some(query)) => {
                options.insert("host".into(), json!(reports::host(query)?));
                (CommandId::HistoryLs, json!({"limit":"100"}), false)
            }
            (Operation::Resume, None) => {
                let (host, arguments) = history::resume(&request.body)?;
                options.insert("host".into(), json!(host));
                (CommandId::HistoryResume, arguments, false)
            }
            (Operation::Report(command), Some(query)) => {
                options.insert("host".into(), json!(reports::host(query)?));
                (command, json!({}), false)
            }
            (Operation::Settings(command), None) => (
                command,
                settings::arguments(command, flat_object(&request.body)?)?,
                false,
            ),
            (Operation::Peek, Some(query)) => (
                CommandId::Peek,
                json!({"target":query::target_only(query)?,"lines":"100"}),
                false,
            ),
            (Operation::UnitCommands, Some(query)) => (
                CommandId::UnitCommands,
                json!({"target":query::unit_id(query)?}),
                false,
            ),
            (Operation::Interrupt, None) => {
                let mut fields = flat_object(&request.body)?;
                let name = fields
                    .remove("target")
                    .ok_or_else(|| Failure::refused(400))?;
                let (launch, revision) = send::guards(&name, &mut fields)?;
                let mut args =
                    json!({"target":name,"launch_id":launch,"conversation_revision":revision});
                if let Some(id) = fields.remove("turn_id") {
                    if !lower_hex(&id, 32) {
                        return Err(Failure::refused(400));
                    }
                    args["turn_id"] = json!(id);
                }
                if !fields.is_empty() {
                    return Err(Failure::refused(400));
                }
                (CommandId::Interrupt, args, false)
            }
            (Operation::DialogRead, Some(query)) => {
                (CommandId::Dialog, query::dialog_read(query)?, false)
            }
            (Operation::DialogReply, None) => (
                CommandId::Dialog,
                query::dialog_reply(&request.body)?,
                false,
            ),
            (Operation::Transcript, Some(query)) => {
                (CommandId::Transcript, transcript::arguments(query)?, false)
            }
            (Operation::Queue(cmd), None) => (cmd, queue::arguments(cmd, &request.body)?, false),
            (Operation::Send | Operation::ConversationSend | Operation::Answer, None) => {
                let mut fields = flat_object(&request.body)?;
                let text = fields.remove("text").ok_or_else(|| Failure::refused(400))?;
                if text.len() > 16384 {
                    return Err(Failure::refused(413));
                }
                if !matches!(operation, Operation::Answer) {
                    let arguments = send::arguments(
                        fields,
                        text,
                        matches!(operation, Operation::ConversationSend),
                    )?;
                    (CommandId::Send, arguments, false)
                } else {
                    let host = fields.remove("host").ok_or_else(|| Failure::refused(400))?;
                    let id = fields.remove("id").ok_or_else(|| Failure::refused(400))?;
                    if !fields.is_empty()
                        || host == "all"
                        || !airship_engine::config::valid_id(&host)
                        || !id.strip_prefix("d-").is_some_and(|suffix| {
                            suffix.len() == 12
                                && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
                        })
                    {
                        return Err(Failure::refused(400));
                    }
                    options.insert("host".into(), json!(host));
                    (
                        CommandId::Answer,
                        json!({"id":id,"text":text,"operator":true}),
                        false,
                    )
                }
            }
            _ => return Err(Failure::refused(400)),
        };
        Ok(Route {
            invocation: Invocation {
                command,
                arguments: arguments.as_object().cloned().unwrap_or_default(),
                options,
            },
            stream,
            report: matches!(operation, Operation::Report(_)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use airship_protocol::{catalog, schema};
    use tokio::io::AsyncWriteExt;

    fn route(request: &Request) -> Result<Route, Failure> {
        Routes::from_plan(&json!({}))
            .map_err(|_| Failure::refused(400))?
            .route(request)
    }
    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    pub(super) fn request(method: &str, target: &str, body: &str) -> Request {
        Request {
            method: method.into(),
            target: target.into(),
            headers: BTreeMap::from([
                ("host".into(), "control.example".into()),
                ("authorization".into(), format!("Bearer {TOKEN}")),
            ]),
            body: body.as_bytes().to_vec(),
        }
    }
    #[test]
    fn request_smuggling_and_browser_identity_are_refused() {
        for fields in [
            "Host: control.example\r\nHOST: control.example",
            "Host: control.example\r\nAuthorization: x\r\nauthorization: y",
            "Host: control.example\r\nContent-Length: 0\r\nContent-Length: 1",
            "Host: control.example\r\nTransfer-Encoding: chunked",
            "Host: control.example\r\nContent-Encoding: identity",
            "Host: control.example\r\nExpect: 100-continue",
            "Host: control.example\r\nOrigin: null",
            "Host: control.example\r\nSec-Fetch-Site: none",
            "Host: control.example\r\n folded: value",
        ] {
            let raw = format!("GET /v1/status HTTP/1.1\r\n{fields}");
            assert!(headers(raw.as_bytes()).is_err());
        }
        let mut valid = request("GET", "/v1/status", "");
        assert!(authorize(&valid, "https://control.example", 8765, TOKEN).is_ok());
        for host in [
            "evil.example",
            "control.example.evil.example",
            "control.example:443",
            "127.0.0.1:8766",
            "control.example@evil.example",
        ] {
            valid.headers.insert("host".into(), host.into());
            assert!(authorize(&valid, "https://control.example", 8765, TOKEN).is_err());
        }
        valid.headers.insert("host".into(), "localhost:8765".into());
        assert!(authorize(&valid, "https://control.example", 8765, TOKEN).is_ok());
        valid
            .headers
            .insert("authorization".into(), "Bearer invalid".into());
        assert_eq!(
            authorize(&valid, "https://control.example", 8765, TOKEN)
                .err()
                .map(|failure| failure.status),
            Some(401)
        );
    }
    #[test]
    fn routes_preserve_text_and_reject_duplicate_fields_and_unqualified_targets()
    -> Result<(), Box<dyn std::error::Error>> {
        let original = "--literal argument\nUnicode λ and a quoted \"value\"";
        let body = serde_json::to_string(&json!({"target":"box-a:planner","text":original}))?;
        let parsed = route(&request("POST", "/v1/send", &body)).map_err(|_| "route")?;
        let checked = crate::cli::validate_invocation(&parsed.invocation)
            .map_err(|failure| failure.message)?;
        assert_eq!(checked.arguments["text"], original);
        assert_eq!(checked.arguments["queue"], true);
        for body in [
            "{\"target\":\"box-a:planner\",\"text\":\"a\",\"text\":\"b\"}",
            "{\"target\":\"box-a:planner\",\"text\":\"a\",\"extra\":\"b\"}",
            "{\"target\":\"box-a:planner\",\"text\":{}}",
            "{\"target\":\"planner\",\"text\":\"a\"}",
            "{\"target\":\"box-a:%1\",\"text\":\"a\"}",
            "{\"target\":\"box-a:planner\",\"text\":\"a\",}",
        ] {
            assert!(route(&request("POST", "/v1/send", body)).is_err());
        }
        assert!(route(&request("GET", "/v1/peek?target=box-a%3Aplanner", "")).is_ok());
        assert!(
            route(&request(
                "GET",
                "/v1/peek?target=box-a%3Aplanner&lines=200",
                ""
            ))
            .is_err()
        );
        assert!(
            route(&request("GET", "/v1/status/stream", ""))
                .map_err(|_| "stream")?
                .stream
        );
        Ok(())
    }
    #[test]
    fn fragmented_input_is_bounded_and_pipelined_bytes_never_execute()
    -> Result<(), Box<dyn std::error::Error>> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let routes = Routes::from_plan(&json!({})).map_err(|failure| failure.message)?;
        runtime.block_on(async {
            for suffix in ["", "GET /v1/status HTTP/1.1\r\nHost: control.example\r\n\r\n"] {
                let raw=format!("GET /v1/status HTTP/1.1\r\nHost: control.example\r\nAuthorization: Bearer {TOKEN}\r\n\r\n{suffix}");
                let (mut reader,mut writer)=tokio::io::duplex(16384);
                writer.write_all(raw.as_bytes()).await?;
                writer.shutdown().await?;
                let result=tokio::time::timeout(std::time::Duration::from_secs(1),receive(&mut reader,"https://control.example",8765,TOKEN,&routes)).await?;
                assert_eq!(result.is_ok(),suffix.is_empty());
            }
            let (mut reader,mut writer)=tokio::io::duplex(16384);
            let raw=format!("POST /v1/send HTTP/1.1\r\nHost: control.example\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: 32769\r\nContent-Type: application/json\r\n\r\n");
            writer.write_all(raw.as_bytes()).await?;
            writer.shutdown().await?;
            let result=receive(&mut reader,"https://control.example",8765,TOKEN,&routes).await;
            assert_eq!(result.err().map(|failure|failure.status),Some(413));
            Ok::<_,Box<dyn std::error::Error>>(())
        })
    }

    #[test]
    fn only_catalog_groups_pass_cli_and_ipc_validation() -> Result<(), Box<dyn std::error::Error>> {
        let spec = catalog::find("mobile serve").ok_or("missing command")?;
        assert!(spec.operator_only && spec.operator_flag && !spec.agent_safe);
        let parse = |extra: &[&str]| {
            let base = ["--operator", "--https-origin", "https://control.example"];
            crate::cli::command_parser(spec)
                .try_get_matches_from(base.into_iter().chain(extra.iter().copied()))
                .map(|args| crate::cli::invocation(spec, &args))
        };
        assert!(!parse(&[])?.arguments.contains_key("enable"));
        let mut invocation = parse(&[
            "--enable",
            "transcript",
            "--enable=dialog-reply",
            "--enable=transcript",
        ])?;
        let checked = crate::cli::validate_invocation(&invocation).map_err(|e| e.message)?;
        assert_eq!(
            checked.arguments["enable"],
            json!(["transcript", "dialog-reply", "transcript"])
        );
        let plan =
            crate::service::server_cmds::mobile_plan(std::path::Path::new("/fixture"), &checked)
                .map_err(|e| e.message)?;
        assert_eq!(
            plan["requested_groups"],
            json!(["dialog-reply", "transcript"])
        );
        let routes = Routes::from_plan(&plan).map_err(|e| e.message)?;
        assert!(routes.capabilities().contains("transcript"));
        for invalid in [
            "",
            "all",
            "Transcript",
            "dialog",
            "transcript,dialog-read",
            "send",
        ] {
            assert!(parse(&["--enable", invalid]).is_err());
            invocation
                .arguments
                .insert("enable".into(), json!([invalid]));
            assert!(crate::cli::validate_invocation(&invocation).is_err());
            assert!(Routes::from_plan(&json!({"requested_groups":[invalid]})).is_err());
        }
        let mobile: Value = serde_json::from_str(schema::find("mobile").ok_or("mobile")?)?;
        assert_eq!(
            mobile["$defs"]["feature_group"]["enum"],
            json!(MOBILE_GROUPS)
        );
        let routes = &mobile["x-routes"];
        assert_eq!(
            routes["GET /v1/status"]["response"],
            "#/$defs/status_envelope"
        );
        assert_eq!(
            routes["GET /v1/status/stream"]["frame"],
            routes["GET /v1/status"]["response"]
        );
        let status: Value = serde_json::from_str(schema::find("status").ok_or("status")?)?;
        assert!(status["properties"].get("mobile_capabilities").is_none());
        Ok(())
    }

    #[test]
    fn default_and_opted_in_plans_keep_the_six_routes() -> Result<(), Box<dyn std::error::Error>> {
        let all = json!({"host":"all","client":"app"});
        let app = json!({"client":"app"});
        let send = r#"{"text":"go","target":"box-a:planner"}"#;
        let answer = r#"{"text":"yes","id":"d-123456abcdef","host":"box-a"}"#;
        let cases = [
            ("GET", "/v1/status", "", "status", json!({}), &all),
            ("GET", "/v1/status/stream", "", "status", json!({}), &all),
            ("GET", "/v1/decisions", "", "decisions ls", json!({}), &all),
            (
                "GET",
                "/v1/peek?target=box-a%3Aplanner",
                "",
                "peek",
                json!({"target":"box-a:planner","lines":"100"}),
                &app,
            ),
            (
                "POST",
                "/v1/send",
                send,
                "send",
                json!({"text":"go","target":"box-a:planner","queue":true}),
                &app,
            ),
            (
                "POST",
                "/v1/answer",
                answer,
                "answer",
                json!({"text":"yes","id":"d-123456abcdef","operator":true}),
                &json!({"host":"box-a","client":"app"}),
            ),
        ];
        for (plan, groups, extra_routes) in [
            (json!({}), json!([]), 0),
            (
                json!({"requested_groups":["dialog-read","dialog-reply"]}),
                json!(["dialog-read", "dialog-reply"]),
                2,
            ),
            (
                json!({"requested_groups":["conversation-send"]}),
                json!(["conversation-send"]),
                1,
            ),
        ] {
            let routes = Routes::from_plan(&plan).map_err(|e| e.message)?;
            assert_eq!(routes.endpoints.len(), cases.len() + extra_routes);
            for (method, path, body, command, args, options) in &cases {
                let route = routes
                    .route(&request(method, path, body))
                    .map_err(|_| "route")?;
                assert_eq!(route.stream, *path == "/v1/status/stream");
                let invocation = route.invocation;
                assert_eq!(invocation.command.wire(), *command);
                assert_eq!(&json!(invocation.arguments), args);
                assert_eq!(&json!(invocation.options), *options);
                crate::cli::validate_invocation(&invocation).map_err(|e| e.message)?;
                let envelope = Envelope::success(command, "box-a", json!({"hosts":[]}));
                let bytes = routes.encode(&envelope)?;
                let mut expected = json!(envelope);
                if *command == "status" {
                    expected["mobile_capabilities"] = groups.clone();
                }
                assert_eq!(serde_json::from_slice::<Value>(&bytes)?, expected);
            }
            for path in [
                "/v1/transcript",
                "/v1/status?",
                "/v1/status?enable=transcript",
                "/v1/send",
                "/v1/peek?host=all",
            ] {
                assert!(routes.route(&request("GET", path, "")).is_err());
            }
            let extra = r#"{"text":"yes","id":"d-123456abcdef","host":"box-a","apply":"yes"}"#;
            assert!(routes.route(&request("POST", "/v1/answer", extra)).is_err());
        }
        Ok(())
    }
}
