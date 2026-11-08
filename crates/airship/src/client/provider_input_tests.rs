use super::*;

#[test]
fn keys_only_read_stdin_for_explicit_provider_writes() -> Result<(), Box<dyn std::error::Error>> {
    let mut invocation = Invocation {
        command: CommandId::ProvidersKey,
        arguments: serde_json::from_value(json!({"id":"example","stdin":true}))?,
        options: Default::default(),
    };
    let mut input: &[u8] = b"synthetic-key\r\n";
    let secret = provider_input(&invocation, &mut input)
        .map_err(|error| error.message)?
        .ok_or("missing input")?;
    assert_eq!(secret.expose(), "synthetic-key");
    assert!(!serde_json::to_string(&invocation)?.contains("synthetic-key"));
    invocation.options.insert("dry_run".into(), json!(true));
    let mut input: &[u8] = b"untouched";
    assert!(
        provider_input(&invocation, &mut input)
            .map_err(|error| error.message)?
            .is_none()
    );
    assert_eq!(input, b"untouched");
    invocation.options.clear();
    let mut input = std::io::Cursor::new(vec![b'x'; airship_protocol::ipc::MAX_SECRET_INPUT + 3]);
    assert!(provider_input(&invocation, &mut input).is_err());
    invocation.command = CommandId::ModelsLs;
    let mut input: &[u8] = b"untouched";
    assert!(
        provider_input(&invocation, &mut input)
            .map_err(|error| error.message)?
            .is_none()
    );
    assert_eq!(input, b"untouched");
    Ok(())
}
