use crate::{config::document::error, secrets::valid_id};
use airship_protocol::public::ErrorRecord;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    #[serde(default = "default_wire")]
    pub wire_api: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub models: Vec<String>,
}

pub fn supports(adapter: super::ReadAdapter) -> bool {
    matches!(adapter, super::ReadAdapter::Codex)
}

fn default_wire() -> String {
    "responses".into()
}

impl Provider {
    pub fn validate(&self) -> Result<(), ErrorRecord> {
        let invalid = || error("invalid_value", "invalid nonsecret provider metadata");
        let authority = self
            .base_url
            .strip_prefix("https://")
            .or_else(|| self.base_url.strip_prefix("http://"))
            .ok_or_else(invalid)?
            .split('/')
            .next()
            .unwrap_or_default();
        if !valid_id(&self.id)
            || self.name.is_empty()
            || self.name.len() > 256
            || self.name.chars().any(char::is_control)
            || self.base_url.len() > 2048
            || authority.is_empty()
            || self.base_url.chars().any(|c| {
                c.is_whitespace() || c.is_control() || matches!(c, '@' | '?' | '#' | '\\' | '"')
            })
            || authority.contains('%')
            || !matches!(self.wire_api.as_str(), "responses" | "chat")
            || self.headers.len() > 32
            || self.models.len() > 4096
        {
            return Err(invalid());
        }
        for (name, value) in &self.headers {
            let lower = name.to_ascii_lowercase();
            if name.is_empty()
                || name.len() > 128
                || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                || [
                    "authorization",
                    "cookie",
                    "token",
                    "secret",
                    "key",
                    "auth",
                    "host",
                    "content-length",
                    "transfer-encoding",
                    "connection",
                    "proxy",
                ]
                .iter()
                .any(|blocked| lower.contains(blocked))
                || value.len() > 4096
                || value.chars().any(char::is_control)
            {
                return Err(invalid());
            }
        }
        for model in &self.models {
            if model.is_empty() || model.len() > 256 || model.chars().any(char::is_control) {
                return Err(invalid());
            }
        }
        Endpoint::parse(&self.base_url).map_err(|_| invalid())?;
        Ok(())
    }

    pub fn model_rows(&self) -> Vec<Value> {
        self.model_rows_with(&[])
    }

    pub fn model_rows_with(&self, fetched: &[String]) -> Vec<Value> {
        let mut models = BTreeMap::<&str, Vec<&str>>::new();
        for id in &self.models {
            models.entry(id).or_default().push("manual");
        }
        for id in fetched {
            models.entry(id).or_default().push("fetched");
        }
        models
            .into_iter()
            .map(|(id, mut sources)| {
                sources.sort_unstable();
                sources.dedup();
                json!({"id":id,"provider":self.id,"sources":sources})
            })
            .collect()
    }
}

pub fn configured(config: &Value) -> Result<BTreeMap<String, Provider>, ErrorRecord> {
    let mut result = BTreeMap::new();
    if let Some(value) = config.get("providers") {
        let records = value
            .as_object()
            .ok_or_else(|| error("config_invalid", "providers must be an object"))?;
        if records.len() > 256 {
            return Err(error("config_invalid", "provider count exceeds limit"));
        }
        for (id, value) in records {
            let provider: Provider = serde_json::from_value(value.clone())
                .map_err(|_| error("config_invalid", "invalid provider metadata"))?;
            provider.validate()?;
            if id != &provider.id {
                return Err(error(
                    "config_invalid",
                    "provider id differs from its configuration key",
                ));
            }
            result.insert(id.clone(), provider);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_secret_metadata_and_preserves_manual_models()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut provider = Provider {
            id: "example".into(),
            name: "Example".into(),
            base_url: "https://example.invalid/v1".into(),
            wire_api: default_wire(),
            headers: BTreeMap::new(),
            models: vec!["synthetic-model".into(), "synthetic-model".into()],
        };
        provider.validate().map_err(|error| error.message)?;
        assert_eq!(provider.model_rows().len(), 1);
        for url in [
            "https://user:password@example.invalid",
            "https://example.invalid?key=value",
            "https://example.invalid/#fragment",
            "https://example.invalid\\@other.invalid",
            "file:///tmp/provider",
        ] {
            let mut invalid = provider.clone();
            invalid.base_url = url.into();
            assert!(invalid.validate().is_err());
        }
        for header in [
            "Authorization",
            "X-Api-Key",
            "Cookie",
            "Proxy-Authorization",
            "X-Auth-Token",
            "Host",
        ] {
            provider.headers.insert(header.into(), "synthetic".into());
            assert!(provider.validate().is_err());
            provider.headers.clear();
        }
        assert!(configured(&json!({"providers":{"example":{"id":"example","name":"Example","base_url":"https://example.invalid","key":"forbidden"}}})).is_err());
        Ok(())
    }
}

use crate::{config::document::Document, paths::Paths, storage};
use airship_protocol::ipc::SecretInput;
use rusqlite::{Connection, OptionalExtension, params};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const RESPONSE_LIMIT: usize = 2 * 1024 * 1024;
const HEADER_LIMIT: usize = 32 * 1024;

pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS provider_models(id TEXT PRIMARY KEY,endpoint TEXT NOT NULL,models TEXT NOT NULL,fetched_at INTEGER NOT NULL);";

pub enum Request {
    Prepare(String),
    Cached {
        id: String,
        endpoint: String,
    },
    Save {
        id: String,
        endpoint: String,
        models: Vec<String>,
    },
}
pub enum Reply {
    Prepared(Probe),
    Cached(Vec<String>),
    Saved,
}

pub struct Probe {
    provider: Provider,
    key: SecretInput,
}

impl std::fmt::Debug for Probe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ProviderProbe([redacted])")
    }
}

#[derive(Debug, PartialEq)]
struct Endpoint {
    tls: bool,
    host: String,
    authority: String,
    port: u16,
    path: String,
}
impl Endpoint {
    fn parse(url: &str) -> Result<Self, ()> {
        let (tls, rest) = if let Some(rest) = url.strip_prefix("https://") {
            (true, rest)
        } else {
            (false, url.strip_prefix("http://").ok_or(())?)
        };
        if !url.is_ascii()
            || url.len() > 2048
            || url
                .bytes()
                .any(|c| c.is_ascii_control() || c.is_ascii_whitespace() || b"@?#\\\"".contains(&c))
        {
            return Err(());
        }
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let default = if tls { 443 } else { 80 };
        let (host, port) = if let Some(ip) = authority.strip_prefix('[') {
            let (host, suffix) = ip.split_once(']').ok_or(())?;
            host.parse::<std::net::Ipv6Addr>().map_err(|_| ())?;
            let port = if suffix.is_empty() {
                default
            } else {
                suffix
                    .strip_prefix(':')
                    .ok_or(())?
                    .parse()
                    .map_err(|_| ())?
            };
            (host, port)
        } else {
            let (host, port) = match authority.split_once(':') {
                Some((host, port)) => (host, port.parse().map_err(|_| ())?),
                None => (authority, default),
            };
            if host.is_empty()
                || host.len() > 253
                || !host
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
            {
                return Err(());
            }
            (host, port)
        };
        if port == 0 {
            return Err(());
        }
        Ok(Self {
            tls,
            host: host.into(),
            authority: authority.into(),
            port,
            path: format!("/{}/models", path.trim_end_matches('/')).replace("//models", "/models"),
        })
    }
}

impl Probe {
    pub async fn execute(self) -> Result<Vec<String>, ErrorRecord> {
        self.with_transport(network).await
    }

    async fn with_transport<F, Fut>(self, transport: F) -> Result<Vec<String>, ErrorRecord>
    where
        F: FnOnce(Provider, SecretInput) -> Fut,
        Fut: Future<Output = Result<Vec<u8>, ()>>,
    {
        let response = tokio::time::timeout(
            Duration::from_secs(10),
            transport(self.provider, self.key.clone()),
        )
        .await
        .map_err(|_| request_failed())?
        .map_err(|_| request_failed())?;
        let body = response_body(&response).map_err(|_| request_failed())?;
        let value: Value = serde_json::from_slice(&body).map_err(|_| request_failed())?;
        let models = value["data"]
            .as_array()
            .filter(|models| models.len() <= 4096)
            .ok_or_else(request_failed)?;
        let mut result = std::collections::BTreeSet::new();
        for model in models {
            let id = model["id"]
                .as_str()
                .filter(|id| {
                    !id.is_empty()
                        && id.len() <= 256
                        && !id.chars().any(char::is_control)
                        && !secret_in_model(id, self.key.expose())
                })
                .ok_or_else(request_failed)?;
            result.insert(id.to_owned());
        }
        Ok(result.into_iter().collect())
    }
}

fn request_failed() -> ErrorRecord {
    error("provider_request_failed", "provider model request failed")
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

async fn network(provider: Provider, key: SecretInput) -> Result<Vec<u8>, ()> {
    use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
    let endpoint = Endpoint::parse(&provider.base_url)?;
    let socket = tokio::net::TcpStream::connect((endpoint.host.as_str(), endpoint.port))
        .await
        .map_err(|_| ())?;
    let mut stream: Box<dyn Stream> = if endpoint.tls {
        let roots = tokio::task::spawn_blocking(|| {
            let mut roots = rustls::RootCertStore::empty();
            for path in ["/etc/ssl/cert.pem", "/etc/ssl/certs/ca-certificates.crt"] {
                let Ok(file) = std::fs::File::open(path) else {
                    continue;
                };
                let mut bytes = Vec::new();
                std::io::Read::read_to_end(
                    &mut std::io::Read::take(file, 8 * 1024 * 1024 + 1),
                    &mut bytes,
                )
                .map_err(|_| ())?;
                if bytes.len() > 8 * 1024 * 1024 {
                    return Err(());
                }
                for certificate in CertificateDer::pem_slice_iter(&bytes) {
                    roots.add(certificate.map_err(|_| ())?).map_err(|_| ())?;
                }
                if !roots.is_empty() {
                    return Ok(roots);
                }
            }
            Err(())
        })
        .await
        .map_err(|_| ())??;
        let config = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = ServerName::try_from(endpoint.host.clone()).map_err(|_| ())?;
        Box::new(
            tokio_rustls::TlsConnector::from(Arc::new(config))
                .connect(name, socket)
                .await
                .map_err(|_| ())?,
        )
    } else {
        Box::new(socket)
    };
    let mut request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nAccept: application/json\r\nAuthorization: Bearer {}\r\n",
        endpoint.path,
        endpoint.authority,
        key.expose()
    );
    for (name, value) in provider.headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await.map_err(|_| ())?;
    let mut response = Vec::new();
    stream
        .take((RESPONSE_LIMIT + HEADER_LIMIT + 1) as u64)
        .read_to_end(&mut response)
        .await
        .map_err(|_| ())?;
    if response.len() > RESPONSE_LIMIT + HEADER_LIMIT {
        return Err(());
    }
    Ok(response)
}

fn response_body(response: &[u8]) -> Result<Vec<u8>, ()> {
    let end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or(())?;
    if end > HEADER_LIMIT {
        return Err(());
    }
    let headers = std::str::from_utf8(&response[..end]).map_err(|_| ())?;
    let mut lines = headers.split("\r\n");
    let status = lines
        .next()
        .ok_or(())?
        .split_whitespace()
        .collect::<Vec<_>>();
    if status.len() < 2 || !matches!(status[0], "HTTP/1.1" | "HTTP/1.0") || status[1] != "200" {
        return Err(());
    }
    let mut length = None;
    let mut chunked = false;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(())?;
        match name.to_ascii_lowercase().as_str() {
            "content-length" if length.is_none() => {
                length = Some(value.trim().parse::<usize>().map_err(|_| ())?);
            }
            "content-length" => return Err(()),
            "transfer-encoding" if !chunked && value.trim().eq_ignore_ascii_case("chunked") => {
                chunked = true;
            }
            "transfer-encoding" => return Err(()),
            "content-encoding" if !value.trim().eq_ignore_ascii_case("identity") => return Err(()),
            _ => (),
        }
    }
    let mut body = &response[end + 4..];
    if chunked {
        if length.is_some() {
            return Err(());
        }
        let mut decoded = Vec::new();
        loop {
            let end = body
                .windows(2)
                .position(|window| window == b"\r\n")
                .ok_or(())?;
            if end > 128 {
                return Err(());
            }
            let size = std::str::from_utf8(&body[..end])
                .map_err(|_| ())?
                .split(';')
                .next()
                .ok_or(())?;
            let size = usize::from_str_radix(size, 16).map_err(|_| ())?;
            body = &body[end + 2..];
            if size == 0 {
                return if body == b"\r\n" {
                    Ok(decoded)
                } else {
                    Err(())
                };
            }
            if size > RESPONSE_LIMIT.saturating_sub(decoded.len())
                || body.len() < size + 2
                || &body[size..size + 2] != b"\r\n"
            {
                return Err(());
            }
            decoded.extend_from_slice(&body[..size]);
            body = &body[size + 2..];
        }
    }
    if body.len() > RESPONSE_LIMIT || length.is_some_and(|length| length != body.len()) {
        return Err(());
    }
    Ok(body.to_vec())
}

pub(crate) fn bytes(request: &Request) -> storage::Result<usize> {
    let bytes = match request {
        Request::Prepare(id) => id.len(),
        Request::Cached { id, endpoint } => id.len() + endpoint.len(),
        Request::Save {
            id,
            endpoint,
            models,
        } => id.len() + endpoint.len() + serde_json::to_vec(models)?.len(),
    };
    if bytes > RESPONSE_LIMIT {
        return Err(storage::Error::InvalidRequest("provider_models"));
    }
    Ok(bytes)
}

pub(crate) fn apply(
    connection: &Connection,
    paths: &Paths,
    request: Request,
    now: u64,
) -> storage::Result<Result<Reply, ErrorRecord>> {
    bytes(&request)?;
    let id = match &request {
        Request::Prepare(id) | Request::Cached { id, .. } | Request::Save { id, .. } => id,
    };
    let document = match Document::load(paths.home()) {
        Ok(document) => document,
        Err(error) => return Ok(Err(error)),
    };
    let host: String = connection.query_row(
        "SELECT host_identity FROM meta WHERE singleton=1",
        [],
        |row| row.get(0),
    )?;
    let config = match document.resolved(Some(&host), "", paths.home()) {
        Ok(config) => config,
        Err(error) => return Ok(Err(error)),
    };
    let mut records = match configured(&config) {
        Ok(records) => records,
        Err(error) => return Ok(Err(error)),
    };
    let Some(provider) = records.remove(id) else {
        return Ok(Err(error(
            "provider_not_found",
            "provider metadata is not configured",
        )));
    };
    match request {
        Request::Prepare(_) => {
            let key = match crate::secrets::credential(paths, &provider.id) {
                Ok(Some(key)) => key,
                Ok(None) => {
                    return Ok(Err(error(
                        "provider_key_missing",
                        "provider key is missing on this host",
                    )));
                }
                Err(_) => {
                    return Ok(Err(error(
                        "provider_secret_unavailable",
                        "provider credential store is unavailable",
                    )));
                }
            };
            Ok(Ok(Reply::Prepared(Probe { provider, key })))
        }
        Request::Cached { id, endpoint } => {
            if endpoint != provider.base_url {
                return Ok(Ok(Reply::Cached(Vec::new())));
            }
            let models: Option<String> = connection
                .query_row(
                    "SELECT models FROM provider_models WHERE id=?1 AND endpoint=?2",
                    params![id, endpoint],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(Ok(Reply::Cached(
                models
                    .map(|models| serde_json::from_str(&models))
                    .transpose()?
                    .unwrap_or_default(),
            )))
        }
        Request::Save {
            id,
            endpoint,
            models,
        } => {
            if endpoint != provider.base_url {
                return Err(storage::Error::RevisionChanged);
            }
            if models.len() > 4096
                || models
                    .iter()
                    .any(|id| id.is_empty() || id.len() > 256 || id.chars().any(char::is_control))
            {
                return Err(storage::Error::InvalidRequest("provider_models"));
            }
            connection.execute("INSERT INTO provider_models VALUES(?1,?2,?3,?4) ON CONFLICT(id) DO UPDATE SET endpoint=excluded.endpoint,models=excluded.models,fetched_at=excluded.fetched_at", params![id,endpoint,serde_json::to_string(&models)?,storage::db(now)?])?;
            Ok(Ok(Reply::Saved))
        }
    }
}

fn secret_in_model(value: &str, secret: &str) -> bool {
    let bytes = secret.as_bytes();
    let hex = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let percent = bytes
        .iter()
        .map(|byte| format!("%{byte:02X}"))
        .collect::<String>();
    let html = secret
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;");
    let json = serde_json::to_string(secret).unwrap_or_default();
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut base64 = String::new();
    for chunk in bytes.chunks(3) {
        let first = chunk[0] as usize;
        let second = chunk.get(1).copied().unwrap_or(0) as usize;
        let third = chunk.get(2).copied().unwrap_or(0) as usize;
        base64.push(alphabet[first >> 2] as char);
        base64.push(alphabet[((first & 3) << 4) | (second >> 4)] as char);
        base64.push(if chunk.len() > 1 {
            alphabet[((second & 15) << 2) | (third >> 6)] as char
        } else {
            '='
        });
        base64.push(if chunk.len() > 2 {
            alphabet[third & 63] as char
        } else {
            '='
        });
    }
    [
        secret,
        &hex,
        &hex.to_ascii_uppercase(),
        &percent,
        &percent.to_ascii_lowercase(),
        &html,
        json.trim_matches('"'),
        &base64,
    ]
    .into_iter()
    .any(|form| !form.is_empty() && value.contains(form))
}

#[cfg(test)]
mod probe_tests {
    use super::*;
    use crate::{
        decisions::DecisionLimits,
        operations::{Authorization, InspectionScope, RequestKey},
        secrets,
        storage::{DbReply, DbRequest, SystemClock, Writer},
    };
    use std::{
        fs,
        os::unix::fs::MetadataExt,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    type TestResult = Result<(), Box<dyn std::error::Error>>;
    fn provider() -> Provider {
        Provider {
            id: "example".into(),
            name: "Example".into(),
            base_url: "https://example.invalid/v1".into(),
            wire_api: default_wire(),
            headers: BTreeMap::new(),
            models: vec!["manual-model".into()],
        }
    }
    fn response(body: &[u8]) -> Vec<u8> {
        let mut response =
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        response.extend_from_slice(body);
        response
    }
    #[test]
    fn transport_is_called_once_and_diagnostics_discard_native_body() -> TestResult {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let calls = AtomicUsize::new(0);
        let probe = || -> Result<Probe, &'static str> {
            Ok(Probe {
                provider: provider(),
                key: SecretInput::new("synthetic-private-key".into())?,
            })
        };
        let models = runtime
            .block_on(probe()?.with_transport(|_, _| async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(response(
                    br#"{"data":[{"id":"fetched-model"},{"id":"fetched-model"}]}"#,
                ))
            }))
            .map_err(|error| error.message)?;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(models, ["fetched-model"]);
        for reply in [
            b"HTTP/1.1 302 Found\r\nLocation: https://other.invalid\r\n\r\nprivate-diagnostic"
                .to_vec(),
            response(b"private-diagnostic"),
            response(br#"{"data":[{"id":"synthetic-private-key"}]}"#),
        ] {
            let failure = runtime
                .block_on(probe()?.with_transport(|_, _| async { Ok(reply) }))
                .err()
                .ok_or("expected refusal")?;
            assert_eq!(failure.code, "provider_request_failed");
            assert!(!failure.message.contains("private-diagnostic"));
            assert!(!failure.message.contains("synthetic-private-key"));
        }
        Ok(())
    }
    #[test]
    fn http_bounds_framing_and_endpoint_validation() -> TestResult {
        assert_eq!(
            Endpoint::parse("http://[::1]:8080/v1/")
                .map_err(|_| "endpoint")?
                .path,
            "/v1/models"
        );
        assert_eq!(
            Endpoint::parse("https://example.invalid")
                .map_err(|_| "endpoint")?
                .path,
            "/models"
        );
        for url in [
            "http://example.invalid:0",
            "http://example.invalid:",
            "http://[::1",
            "http://user@example.invalid",
            "http://example.invalid/a\nb",
            "https://%65xample.invalid",
        ] {
            assert!(Endpoint::parse(url).is_err());
        }
        assert_eq!(
            response_body(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n"
            )
            .map_err(|_| "chunks")?,
            b"{}"
        );
        for bytes in [
            b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n{}".as_slice(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n{}",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n{}",
        ] {
            assert!(response_body(bytes).is_err());
        }
        assert!(response_body(&response(&vec![b'x'; RESPONSE_LIMIT + 1])).is_err());
        for value in ["key-616263", "key-YWJj", "key-%61%62%63"] {
            assert!(secret_in_model(value, "abc"));
        }
        let rows = provider().model_rows_with(&["manual-model".into(), "fetched-model".into()]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["sources"], json!(["fetched", "manual"]));
        Ok(())
    }
    struct Fixture {
        root: PathBuf,
        paths: Paths,
    }
    impl Fixture {
        fn new() -> Result<Self, Box<dyn std::error::Error>> {
            let root = std::env::temp_dir().join(format!(
                "airship-provider-test-{}",
                crate::operations::random_hex(16)?
            ));
            fs::create_dir(&root)?;
            let paths = Paths::resolve(&root.join("home"), fs::metadata(&root)?.uid())?;
            fs::write(
                paths.home().join("config.json"),
                json!({"providers":{"example":provider()}}).to_string(),
            )?;
            Ok(Self { root, paths })
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
    #[test]
    fn cache_is_service_owned_and_ignored_when_endpoint_changes() -> TestResult {
        let fixture = Fixture::new()?;
        let writer = Writer::open(
            fixture.paths.clone(),
            "local".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )?;
        let DbReply::Providers(Err(failure)) =
            writer.submit_blocking(DbRequest::Providers(Request::Prepare("example".into())))?
        else {
            return Err("missing key accepted".into());
        };
        assert_eq!(failure.code, "provider_key_missing");
        let DbReply::Status(status) = writer.submit_blocking(DbRequest::ReadStatus)? else {
            return Err("status".into());
        };
        writer.submit_blocking(DbRequest::Secrets(secrets::Request::Change(
            secrets::Mutation {
                authorization: Authorization {
                    principal_key: "external:fixture".into(),
                    asker_key: "fixture".into(),
                    policy_revision: 0,
                    inspect: InspectionScope::Operator,
                },
                generation: status.cursor.generation,
                key: RequestKey::generate(storage::Clock::now(&SystemClock))?,
                id: "example".into(),
                value: Some(SecretInput::new("synthetic".into())?),
                dry_run: false,
            },
        )))?;
        assert!(matches!(
            writer.submit_blocking(DbRequest::Providers(Request::Prepare("example".into())))?,
            DbReply::Providers(Ok(Reply::Prepared(_)))
        ));
        writer.submit_blocking(DbRequest::Providers(Request::Save {
            id: "example".into(),
            endpoint: provider().base_url,
            models: vec!["cached-model".into()],
        }))?;
        let cached = || -> Result<Vec<String>, Box<dyn std::error::Error>> {
            match writer.submit_blocking(DbRequest::Providers(Request::Cached {
                id: "example".into(),
                endpoint: provider().base_url,
            }))? {
                DbReply::Providers(Ok(Reply::Cached(models))) => Ok(models),
                _ => Err("cache".into()),
            }
        };
        assert_eq!(cached()?, ["cached-model"]);
        let mut changed = provider();
        changed.base_url = "https://changed.invalid/v1".into();
        fs::write(
            fixture.paths.home().join("config.json"),
            json!({"providers":{"example":changed}}).to_string(),
        )?;
        assert!(cached()?.is_empty());
        Ok(())
    }
}
