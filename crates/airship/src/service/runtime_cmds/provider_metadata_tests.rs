use super::*;

#[test]
fn remote_credentials_wait_for_metadata_publication_acknowledgment() {
    let saved = json!({"stale":["box-a","box-b","box-c"]});
    assert_eq!(
        provider_publication_stale(&saved, &["box-a".into()], vec!["box-b".into()]),
        vec!["box-b", "box-c"]
    );
    assert!(
        provider_publication_stale(
            &saved,
            &["box-a".into(), "box-b".into(), "box-c".into()],
            Vec::new()
        )
        .is_empty()
    );
}

#[test]
fn metadata_never_accepts_credential_headers() -> Result<(), ErrorRecord> {
    let mut invocation = Invocation {command:CommandId::ProvidersAdd,
        arguments:json!({"id":"example","name":"Example","base_url":"https://example.invalid/v1","wire_api":"responses","model":["manual-model"],"header":["X-Client=example"]}).as_object().cloned().unwrap_or_default(),options:Default::default()};
    let provider = provider_from_invocation(&invocation)?;
    assert_eq!(provider.models, ["manual-model"]);
    for header in [
        "Authorization=private",
        "X-Api-Key=private",
        "Cookie=private",
        "missing-delimiter",
    ] {
        invocation
            .arguments
            .insert("header".into(), json!([header]));
        let failure = provider_from_invocation(&invocation)
            .err()
            .ok_or_else(|| error("internal", "credential header accepted"))?;
        assert!(!failure.message.contains("private"));
    }
    invocation
        .arguments
        .insert("header".into(), json!(["X-Client=a", "x-client=b"]));
    assert!(provider_from_invocation(&invocation).is_err());
    Ok(())
}

#[test]
fn provider_add_accepts_anthropic_and_rejects_chat_with_gateway_remedy() -> Result<(), ErrorRecord>
{
    let mut invocation = Invocation {
        command: CommandId::ProvidersAdd,
        arguments: json!({"id":"example","name":"Example","base_url":"https://example.invalid","wire_api":"anthropic"}).as_object().cloned().unwrap_or_default(),
        options: Default::default(),
    };
    assert_eq!(provider_from_invocation(&invocation)?.wire_api, "anthropic");
    invocation
        .arguments
        .insert("base_url".into(), json!("http://192.0.2.1:4000/v1"));
    let failure = provider_from_invocation(&invocation)
        .err()
        .ok_or_else(|| error("internal", "unsafe endpoint accepted"))?;
    assert!(failure.message.contains("HTTPS gateway"));
    invocation
        .arguments
        .insert("base_url".into(), json!("http://127.0.0.1:4000"));
    assert!(provider_from_invocation(&invocation).is_ok());
    invocation
        .arguments
        .insert("wire_api".into(), json!("chat"));
    let failure = provider_from_invocation(&invocation)
        .err()
        .ok_or_else(|| error("internal", "chat accepted"))?;
    assert!(failure.message.contains("Responses-compatible gateway"));
    Ok(())
}

#[test]
fn providers_add_caps_manual_model_input() -> Result<(), ErrorRecord> {
    let mut models: Vec<_> = (0..50).map(|i| format!("synthetic-{i}")).collect();
    let mut invocation = Invocation {
        command: CommandId::ProvidersAdd,
        arguments: json!({"id":"example","name":"Example","base_url":"https://example.invalid/v1",
            "wire_api":"responses","model":models})
        .as_object()
        .cloned()
        .unwrap_or_default(),
        options: Default::default(),
    };
    assert_eq!(provider_from_invocation(&invocation)?.models.len(), 50);
    models.push("synthetic-extra".into());
    invocation.arguments.insert("model".into(), json!(models));
    let failure = provider_from_invocation(&invocation)
        .err()
        .ok_or_else(|| error("internal", "oversized model input accepted"))?;
    assert_eq!(failure.code, "invalid_value");
    Ok(())
}
