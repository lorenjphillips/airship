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
