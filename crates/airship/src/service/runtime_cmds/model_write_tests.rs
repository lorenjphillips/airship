use super::*;
#[test]
fn shorthand_edits_keep_settings_in_one_publication() -> Result<(), ErrorRecord> {
    let mut invocation = Invocation {command:CommandId::ModelsUse,arguments:json!({"runtime":"codex","model":"synthetic-model","role":"agent","effort":"high","provider":"example"}).as_object().cloned().unwrap_or_default(),options:Default::default()};
    let edits = model_edits(&invocation)?;
    assert_eq!(edits.len(), 3);
    assert_eq!(edits[0].key, "models.codex.agent.model");
    invocation
        .arguments
        .insert("model".into(), json!("default"));
    invocation.arguments.insert("provider".into(), json!(""));
    let edits = model_edits(&invocation)?;
    assert_eq!(edits[0].value, Some(Value::Null));
    assert_eq!(edits[2].value, Some(Value::Null));
    invocation
        .arguments
        .insert("model".into(), json!("native-model"));
    assert_eq!(model_edits(&invocation)?[2].value, Some(json!("")));
    invocation.command = CommandId::ModelsCtx;
    invocation.arguments = json!({"runtime":"codex","limit":"70%"})
        .as_object()
        .cloned()
        .unwrap_or_default();
    let edits = model_edits(&invocation)?;
    assert!(edits[0].value.is_none());
    assert_eq!(edits[1].value, Some(json!(70.0)));
    invocation.arguments.insert("limit".into(), json!("auto"));
    assert!(
        model_edits(&invocation)?
            .iter()
            .all(|edit| edit.value.is_none())
    );
    Ok(())
}
