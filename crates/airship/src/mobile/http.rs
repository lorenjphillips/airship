use airship_protocol::{CommandId, ipc::Invocation};
use serde_json::json;
use std::collections::BTreeMap;
use tokio::io::{AsyncRead, AsyncReadExt};

pub(super) struct Request {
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

pub(super) fn headers(bytes: &[u8]) -> Result<Request, Failure> {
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
) -> Result<Request, Failure> {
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
    Ok(request)
}

pub(super) fn authorize(
    request: &Request,
    origin: &str,
    port: u16,
    token: &str,
) -> Result<(), Failure> {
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
}
fn target(value: &str) -> Result<(), Failure> {
    let (host, name) = value.split_once(':').ok_or_else(|| Failure::refused(400))?;
    if !airship_engine::config::valid_id(host)
        || host == "all"
        || !airship_engine::units::valid_name(name)
    {
        return Err(Failure::refused(400));
    }
    Ok(())
}
fn decode(value: &str) -> Result<String, Failure> {
    let mut result = Vec::new();
    let mut input = value.bytes();
    while let Some(byte) = input.next() {
        match byte {
            b'%' => {
                let high = input
                    .next()
                    .and_then(|byte| (byte as char).to_digit(16))
                    .ok_or_else(|| Failure::refused(400))?;
                let low = input
                    .next()
                    .and_then(|byte| (byte as char).to_digit(16))
                    .ok_or_else(|| Failure::refused(400))?;
                result.push((high * 16 + low) as u8);
            }
            b'+' => result.push(b' '),
            byte => result.push(byte),
        }
    }
    String::from_utf8(result).map_err(|_| Failure::refused(400))
}

pub(super) fn route(request: &Request) -> Result<Route, Failure> {
    let mut options = serde_json::Map::from_iter([("client".into(), json!("app"))]);
    let (command, arguments, stream) = match (request.method.as_str(), request.target.as_str()) {
        ("GET", "/v1/status") => {
            options.insert("host".into(), json!("all"));
            (CommandId::Status, json!({}), false)
        }
        ("GET", "/v1/status/stream") => {
            options.insert("host".into(), json!("all"));
            (CommandId::Status, json!({}), true)
        }
        ("GET", "/v1/decisions") => {
            options.insert("host".into(), json!("all"));
            (CommandId::DecisionsLs, json!({}), false)
        }
        ("GET", value) if value.starts_with("/v1/peek?target=") => {
            let value = &value[16..];
            if value.contains(['&', '#', '?']) {
                return Err(Failure::refused(400));
            }
            let value = decode(value)?;
            target(&value)?;
            (
                CommandId::Peek,
                json!({"target":value,"lines":"100"}),
                false,
            )
        }
        ("POST", "/v1/send" | "/v1/answer") => {
            let mut fields = flat_object(&request.body)?;
            let text = fields.remove("text").ok_or_else(|| Failure::refused(400))?;
            if text.len() > 16384 {
                return Err(Failure::refused(413));
            }
            if request.target == "/v1/send" {
                let name = fields
                    .remove("target")
                    .ok_or_else(|| Failure::refused(400))?;
                if !fields.is_empty() {
                    return Err(Failure::refused(400));
                }
                target(&name)?;
                (
                    CommandId::Send,
                    json!({"target":name,"text":text,"queue":true}),
                    false,
                )
            } else {
                let host = fields.remove("host").ok_or_else(|| Failure::refused(400))?;
                let id = fields.remove("id").ok_or_else(|| Failure::refused(400))?;
                if !fields.is_empty()
                    || host == "all"
                    || !airship_engine::config::valid_id(&host)
                    || !id.strip_prefix("d-").is_some_and(|suffix| {
                        suffix.len() == 12 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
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
        ("GET" | "POST", _) => return Err(Failure::refused(404)),
        _ => return Err(Failure::refused(405)),
    };
    Ok(Route {
        invocation: Invocation {
            command,
            arguments: arguments.as_object().cloned().unwrap_or_default(),
            options,
        },
        stream,
    })
}

fn flat_object(bytes: &[u8]) -> Result<BTreeMap<String, String>, Failure> {
    fn whitespace(bytes: &[u8], position: &mut usize) {
        while bytes
            .get(*position)
            .is_some_and(|byte| b" \t\r\n".contains(byte))
        {
            *position += 1;
        }
    }
    fn string(bytes: &[u8], position: &mut usize) -> Result<String, Failure> {
        if bytes.get(*position) != Some(&b'"') {
            return Err(Failure::refused(400));
        }
        let start = *position;
        *position += 1;
        let mut escaped = false;
        while let Some(byte) = bytes.get(*position).copied() {
            *position += 1;
            if !escaped && byte == b'"' {
                return serde_json::from_slice(&bytes[start..*position])
                    .map_err(|_| Failure::refused(400));
            }
            if !escaped && byte == b'\\' {
                escaped = true;
            } else {
                escaped = false;
            }
        }
        Err(Failure::refused(400))
    }
    let mut position = 0;
    whitespace(bytes, &mut position);
    if bytes.get(position) != Some(&b'{') {
        return Err(Failure::refused(400));
    }
    position += 1;
    whitespace(bytes, &mut position);
    let mut fields = BTreeMap::new();
    if bytes.get(position) == Some(&b'}') {
        position += 1;
    } else {
        loop {
            let key = string(bytes, &mut position)?;
            whitespace(bytes, &mut position);
            if bytes.get(position) != Some(&b':') {
                return Err(Failure::refused(400));
            }
            position += 1;
            whitespace(bytes, &mut position);
            let value = string(bytes, &mut position)?;
            if fields.insert(key, value).is_some() {
                return Err(Failure::refused(400));
            }
            whitespace(bytes, &mut position);
            match bytes.get(position) {
                Some(b',') => {
                    position += 1;
                    whitespace(bytes, &mut position);
                }
                Some(b'}') => {
                    position += 1;
                    break;
                }
                _ => return Err(Failure::refused(400)),
            }
        }
    }
    whitespace(bytes, &mut position);
    if position != bytes.len() {
        return Err(Failure::refused(400));
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    fn request(method: &str, target: &str, body: &str) -> Request {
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
        runtime.block_on(async {
            for suffix in ["", "GET /v1/status HTTP/1.1\r\nHost: control.example\r\n\r\n"] {
                let raw=format!("GET /v1/status HTTP/1.1\r\nHost: control.example\r\nAuthorization: Bearer {TOKEN}\r\n\r\n{suffix}");
                let (mut reader,mut writer)=tokio::io::duplex(16384);
                writer.write_all(raw.as_bytes()).await?;
                writer.shutdown().await?;
                let result=tokio::time::timeout(std::time::Duration::from_secs(1),receive(&mut reader,"https://control.example",8765,TOKEN)).await?;
                assert_eq!(result.is_ok(),suffix.is_empty());
            }
            let (mut reader,mut writer)=tokio::io::duplex(16384);
            let raw=format!("POST /v1/send HTTP/1.1\r\nHost: control.example\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: 32769\r\nContent-Type: application/json\r\n\r\n");
            writer.write_all(raw.as_bytes()).await?;
            writer.shutdown().await?;
            let result=receive(&mut reader,"https://control.example",8765,TOKEN).await;
            assert_eq!(result.err().map(|failure|failure.status),Some(413));
            Ok::<_,Box<dyn std::error::Error>>(())
        })
    }
}
