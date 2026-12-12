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
        (ReadAdapter::Codex, "responses"),
        (ReadAdapter::Claude, "anthropic"),
    ] {
        for wire in ["responses", "anthropic", "chat"] {
            assert_eq!(supports(adapter, wire), wire == supported);
            if wire != supported {
                let failure = require_support(adapter, wire)
                    .err()
                    .ok_or("mismatch accepted")?;
                assert_eq!(failure.code, "provider_unsupported");
                assert!(failure.message.contains("LiteLLM/OpenRouter"));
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
        assert!(provider.validate().is_ok(), "{url}");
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
        assert!(provider.validate().is_err(), "{url}");
    }
    Ok(())
}
