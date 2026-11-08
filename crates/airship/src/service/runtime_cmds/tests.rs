use super::*;

#[test]
fn configured_defaults_and_unknown_runtime_window() -> Result<(), ErrorRecord> {
    let config = json!({"defaults":{"agent_runtime":"synthetic"},
        "models":{"synthetic":{"default":{"model":"synthetic-model","effort":"high"}}},
        "context":{"synthetic":{"limit":100000}}});
    let adapters = BTreeMap::from([("synthetic".into(), ReadAdapter::Codex)]);
    let result = defaults(&config, "box-a", &adapters)?;
    assert_eq!(result["role_runtimes"]["agent"], "synthetic");
    assert_eq!(
        result["runtimes"]["synthetic"]["agent"]["model"],
        "synthetic-model"
    );
    assert_eq!(
        result["runtimes"]["synthetic"]["agent"]["ctx_limit"],
        100000
    );
    assert!(result["runtimes"]["synthetic"]["agent"]["ctx_window"].is_null());
    Ok(())
}
