use super::*;

#[test]
fn rejects_secret_metadata_and_preserves_manual_models() -> Result<(), Box<dyn std::error::Error>> {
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

#[test]
fn wire_compatibility_and_legacy_chat_loading() -> Result<(), Box<dyn std::error::Error>> {
    use super::super::ReadAdapter;
    for (adapter, supported) in [
        (ReadAdapter::Codex, Some("responses")),
        (ReadAdapter::Claude, Some("anthropic")),
        (ReadAdapter::Antigravity, None),
    ] {
        for wire in ["responses", "anthropic", "chat"] {
            assert_eq!(supports(adapter, wire), Some(wire) == supported);
            if Some(wire) != supported {
                let mut provider = super::probe_tests::provider();
                provider.wire_api = wire.into();
                let failure = require_support(adapter, &provider)
                    .err()
                    .ok_or("mismatch accepted")?;
                assert_eq!(failure.code, "provider_unsupported");
                assert!(failure.message.contains(if supported.is_some() {
                    "LiteLLM/OpenRouter"
                } else {
                    "supported runtime"
                }));
            }
        }
    }
    let config = json!({"providers":{"legacy":{"id":"legacy","name":"Legacy","base_url":"https://example.invalid/v1","wire_api":"chat"}}});
    assert_eq!(
        configured(&config).map_err(|error| error.message)?["legacy"].wire_api,
        "chat"
    );
    for url in [
        "https://example.invalid",
        "http://localhost:8080",
        "http://LOCALHOST:8080/api/",
        "http://127.0.0.1",
        "http://127.1.2.3/api",
        "http://[::1]:8080",
    ] {
        assert!(Endpoint::parse(url).is_ok(), "{url}");
        let mut provider = super::probe_tests::provider();
        provider.base_url = url.into();
        assert!(provider.validate_endpoint().is_ok(), "{url}");
    }
    for url in [
        "http://example.invalid",
        "http://192.0.2.1",
        "http://[2001:db8::1]",
        "https://example.invalid?",
        "https://example.invalid#",
    ] {
        assert!(Endpoint::parse(url).is_err(), "{url}");
        let mut provider = super::probe_tests::provider();
        provider.base_url = url.into();
        assert!(provider.validate_endpoint().is_err(), "{url}");
    }
    Ok(())
}

#[test]
fn saved_http_providers_load_but_cannot_launch_or_probe() -> Result<(), Box<dyn std::error::Error>>
{
    let fixture = super::probe_tests::Fixture::new()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    for adapter in super::super::ReadAdapter::ALL {
        let mut provider = super::probe_tests::provider();
        let Some(endpoint) = adapter.endpoint_spec() else {
            continue;
        };
        provider.wire_api = endpoint.wire_api.into();
        provider.base_url = "http://192.0.2.1:4000/v1".into();
        std::fs::write(
            fixture.paths.home().join("config.json"),
            json!({"providers":{"example":provider}}).to_string(),
        )?;
        let document = Document::load(fixture.paths.home()).map_err(|error| error.message)?;
        let saved = configured(&document.raw)
            .map_err(|error| error.message)?
            .remove("example")
            .ok_or("saved provider missing")?;
        let failure = require_support(adapter, &saved)
            .err()
            .ok_or("unsafe launch accepted")?;
        assert_eq!(failure.code, "provider_unsupported");
        assert!(failure.message.contains("HTTPS gateway"));
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let probe = Probe {
            provider: saved,
            key: SecretInput::new("synthetic-private-key".into())?,
        };
        let failure = runtime
            .block_on(probe.with_transport(|_, _| async {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(())
            }))
            .err()
            .ok_or("unsafe probe accepted")?;
        assert_eq!(failure.code, "provider_unsupported");
        assert!(failure.message.contains("HTTPS gateway"));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }
    Ok(())
}
