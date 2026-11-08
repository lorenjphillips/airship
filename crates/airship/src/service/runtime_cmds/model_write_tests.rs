use super::*;
#[test]
fn shorthand_edits_keep_settings_in_one_publication() -> Result<(), ErrorRecord> {
    let mut invocation = Invocation {command:CommandId::ModelsUse,arguments:json!({"runtime":"codex","model":"synthetic-model","role":"agent","effort":"high","provider":"example"}).as_object().cloned().unwrap_or_default(),options:Default::default()};
    let edits = model_edits(&invocation, ReadAdapter::Codex)?;
    assert_eq!(edits.len(), 3);
    assert_eq!(edits[0].key, "models.codex.agent.model");
    invocation.command = CommandId::ModelsCtx;
    invocation.arguments = json!({"runtime":"codex","limit":"70%"})
        .as_object()
        .cloned()
        .unwrap_or_default();
    let edits = model_edits(&invocation, ReadAdapter::Codex)?;
    assert!(edits[0].value.is_none());
    assert_eq!(edits[1].value, Some(json!(70.0)));
    invocation.arguments.insert("limit".into(), json!("auto"));
    assert!(
        model_edits(&invocation, ReadAdapter::Codex)?
            .iter()
            .all(|edit| edit.value.is_none())
    );
    Ok(())
}
