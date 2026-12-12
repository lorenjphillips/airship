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
pub(super) fn provider() -> Provider {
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
        b"HTTP/1.1 302 Found\r\nLocation: https://other.invalid\r\n\r\nprivate-diagnostic".to_vec(),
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
        "/v1"
    );
    assert_eq!(
        Endpoint::parse("https://example.invalid")
            .map_err(|_| "endpoint")?
            .path,
        ""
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
        response_body(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n")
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
    assert_eq!(rows[1]["sources"], json!(["fetched", "manual", "provider"]));
    Ok(())
}
pub(super) struct Fixture {
    root: PathBuf,
    pub(super) paths: Paths,
}
impl Fixture {
    pub(super) fn new() -> Result<Self, Box<dyn std::error::Error>> {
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

#[test]
fn probes_use_the_wire_protocol_path_and_authentication() -> TestResult {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        for (wire, base, path, auth) in [
            (
                "responses",
                "/v1",
                "/v1/models",
                "Authorization: Bearer synthetic-private-key\r\n",
            ),
            (
                "anthropic",
                "/gateway",
                "/gateway/v1/models",
                "Authorization: Bearer synthetic-private-key\r\n",
            ),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let mut selected = provider();
            selected.wire_api = wire.into();
            selected.base_url = format!("http://{}{base}", listener.local_addr()?);
            selected
                .headers
                .insert("X-Client".into(), "synthetic".into());
            let probe = Probe {
                provider: selected,
                key: SecretInput::new("synthetic-private-key".into())?,
            };
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await?;
                let mut bytes = Vec::new();
                while !bytes.ends_with(b"\r\n\r\n") && bytes.len() < 8192 {
                    bytes.push(stream.read_u8().await?);
                }
                let request = String::from_utf8(bytes).map_err(std::io::Error::other)?;
                assert!(request.starts_with(&format!("GET {path} HTTP/1.1\r\n")));
                assert!(request.contains(auth));
                assert!(request.contains("X-Client: synthetic\r\n"));
                assert_eq!(
                    request.contains("anthropic-version: 2023-06-01\r\n"),
                    wire == "anthropic"
                );
                assert!(!request.to_ascii_lowercase().contains("x-api-key:"));
                stream
                    .write_all(&response(br#"{"data":[{"id":"fetched-model"}]}"#))
                    .await?;
                Ok::<_, std::io::Error>(())
            });
            let models = probe.execute().await;
            tokio::time::timeout(Duration::from_secs(5), server).await???;
            assert_eq!(models.map_err(|error| error.message)?, ["fetched-model"]);
        }
        Ok(())
    })
}

#[test]
fn legacy_manual_model_lists_load_from_controller_and_host_documents() -> TestResult {
    let fixture = Fixture::new()?;
    let home = fixture.paths.home();
    let path = home.join("config.json");
    let mut legacy = provider();
    legacy.models = (0..4096).map(|i| format!("synthetic-{i}")).collect();
    fs::write(
        &path,
        json!({"self":"local","hosts":{"local":{}},
        "providers":{"example":legacy}})
        .to_string(),
    )?;
    let controller = Document::load(home).map_err(|error| error.message)?;
    let published = controller
        .host_document("local", 1, "", home)
        .map_err(|error| error.message)?;
    fs::write(home.join("host.json"), published.to_string())?;
    fs::remove_file(path)?;
    let host = Document::load(home).map_err(|error| error.message)?;
    assert!(!host.controller);
    for document in [controller, host] {
        let providers = configured(&document.raw).map_err(|error| error.message)?;
        assert_eq!(providers["example"].models, legacy.models);
        assert_eq!(providers["example"].model_rows().len(), 50);
    }
    legacy.models.push("beyond-load-limit".into());
    assert!(legacy.validate().is_err());
    Ok(())
}
