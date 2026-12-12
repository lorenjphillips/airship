use super::*;

pub(super) const RESPONSE_LIMIT: usize = 2 * 1024 * 1024;
const HEADER_LIMIT: usize = 32 * 1024;
impl Endpoint {
    pub(super) fn parse(url: &str) -> Result<Self, ()> {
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
        if port == 0
            || (!tls
                && !host.eq_ignore_ascii_case("localhost")
                && !host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback()))
        {
            return Err(());
        }
        Ok(Self {
            tls,
            host: host.into(),
            authority: authority.into(),
            port,
            path: format!("/{path}").trim_end_matches('/').into(),
        })
    }
}

impl Probe {
    pub async fn execute(self) -> Result<Vec<String>, ErrorRecord> {
        self.with_transport(network).await
    }

    pub(super) async fn with_transport<F, Fut>(
        self,
        transport: F,
    ) -> Result<Vec<String>, ErrorRecord>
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
    let mut endpoint = Endpoint::parse(&provider.base_url)?;
    let spec = endpoint::for_wire(&provider.wire_api).ok_or(())?;
    endpoint.path.push_str(spec.models_path);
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
        "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nAccept: application/json\r\n",
        endpoint.path, endpoint.authority
    );
    if provider.wire_api == "anthropic" {
        request.push_str(&format!(
            "x-api-key: {}\r\nanthropic-version: 2023-06-01\r\n",
            key.expose()
        ));
    } else {
        request.push_str(&format!("Authorization: Bearer {}\r\n", key.expose()));
    }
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

pub(super) fn response_body(response: &[u8]) -> Result<Vec<u8>, ()> {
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
