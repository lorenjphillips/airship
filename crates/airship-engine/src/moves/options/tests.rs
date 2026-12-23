use super::*;
fn spec() -> Result<Spec, serde_json::Error> {
    serde_json::from_value(serde_json::json!({
        "role":"agent","runtime":"synthetic","cwd":"/workspace","tier":null,"weight":null,
        "model":"synthetic-model","effort":null,"permissions":"ask","framework":"none",
        "parent":null,"tags":{},"capabilities":[],"oneshot":false,
        "inputs":{"ctx_limit":140000,"ctx_window":200000,"ctx_limit_source":"derived:70%",
            "window_source":"observed","model_source":"explicit","runtime_capabilities":[]},
        "launch":{"unit":"sample","cwd":"/workspace","unit_dir":"/units/sample","mode":"tui",
            "model":"synthetic-model","effort":null,"permission":"ask","allow":[],
            "brief":null,"prompt":null,"session_id":null,"resume_id":null,"skills_dir":null,
            "extra_dirs":[],"env":{"AIRSHIP_OBSERVED_CONTEXT_WINDOW":"200000"}}
    }))
}

#[test]
fn unobserved_carried_percentage_warns_and_observed_window_beats_destination_roster()
-> Result<(), Box<dyn std::error::Error>> {
    let mut source = spec()?;
    source.inputs.ctx_window = None;
    source.inputs.window_source = None;
    source.launch.env.remove("AIRSHIP_OBSERVED_CONTEXT_WINDOW");
    let warnings = apply(
        &serde_json::json!({}),
        "destination",
        &mut source,
        &serde_json::json!({}),
    )
    .map_err(|failure| failure.message)?;
    assert_eq!(source.inputs.ctx_limit, Some(140000));
    assert!(
        warnings
            .iter()
            .any(|warning| warning.message == "the context ceiling could not be checked")
    );
    let mut observed = spec()?;
    observed.inputs.window_source = Some("roster".into());
    observed.inputs.ctx_window = Some(1000000);
    apply_with_roster(
        &serde_json::json!({}),
        "destination",
        &mut observed,
        &serde_json::json!({}),
        &[models::RosterModel {
            id: "synthetic-model".into(),
            window: Some(1000000),
            efforts: Vec::new(),
        }],
    )
    .map_err(|failure| failure.message)?;
    assert_eq!(observed.inputs.ctx_limit, Some(140000));
    assert_eq!(observed.inputs.ctx_window, Some(200000));
    Ok(())
}

#[test]
fn tier_option_moves_keep_effective_choices_until_explicitly_changed()
-> Result<(), Box<dyn std::error::Error>> {
    use serde_json::json;
    let config = json!({
        "providers":{"relay":{"id":"relay","name":"Relay","base_url":"https://example.invalid/v1"}},
        "tiers":{"review":{"synthetic":{"model":"legacy","effort":"low"}}},
        "models":{"synthetic":{"default":{"provider":"relay","model":"fallback"}}}
    });
    let mut unit = spec()?;
    unit.tier = Some("review".into());
    unit.inputs.tier_option = true;
    unit.inputs.model_source = Some("tier-option:review".into());
    unit.inputs.effort_source = Some("tier-option:review".into());
    unit.effort = Some("high".into());
    unit.launch.effort = unit.effort.clone();
    let mut moved: Spec = serde_json::from_value(json!(unit))?;
    apply(&config, "destination", &mut moved, &json!({})).map_err(|e| e.message)?;
    assert_eq!(moved.model, unit.model);
    assert_eq!(moved.effort, unit.effort);
    assert_eq!(moved.launch.model, unit.model);
    assert_eq!(moved.launch.effort, unit.effort);
    assert_eq!(moved.launch.provider, None);
    let changes = json!({"model":"replacement","effort":"medium","provider":"relay"});
    apply(&config, "destination", &mut moved, &changes).map_err(|e| e.message)?;
    let mut next = config.clone();
    next["models"]["synthetic"]["default"]["provider"] = json!("");
    apply(&next, "next", &mut moved, &json!({})).map_err(|e| e.message)?;
    assert_eq!(moved.launch.model.as_deref(), Some("replacement"));
    assert_eq!(moved.launch.effort.as_deref(), Some("medium"));
    assert_eq!(moved.launch.provider_id(), Some("relay"));
    apply(&config, "next", &mut moved, &json!({"provider":""})).map_err(|e| e.message)?;
    assert_eq!(moved.launch.provider, None);
    Ok(())
}

#[test]
fn tier_option_keeps_a_saved_provider_id_and_absent_effort()
-> Result<(), Box<dyn std::error::Error>> {
    use serde_json::json;
    let config = json!({
        "providers":{"relay":{"id":"relay","name":"Relay","base_url":"https://example.invalid/v1"}},
        "models":{"synthetic":{"default":{"provider":"","effort":"high"}}}
    });
    let mut unit = spec()?;
    unit.tier = Some("review".into());
    unit.inputs.tier_option = true;
    unit.inputs.model_source = Some("tier-option:review".into());
    unit.inputs.effort_source = Some("tier-option:review".into());
    unit.launch.provider = Some(json!("relay"));
    apply(&config, "destination", &mut unit, &json!({})).map_err(|e| e.message)?;
    assert_eq!(unit.launch.provider_id(), Some("relay"));
    assert_eq!(unit.launch.effort, None);
    let missing = apply(&json!({}), "next", &mut unit, &json!({}))
        .err()
        .ok_or("missing destination metadata accepted")?;
    assert_eq!(missing.code, "provider_not_found");
    Ok(())
}

#[test]
fn exact_window_requires_unchanged_model_and_provider() -> Result<(), Box<dyn std::error::Error>> {
    let config = serde_json::json!({"providers":{"endpoint":{"id":"endpoint","name":"Synthetic endpoint","base_url":"https://example.invalid/v1","wire_api":"responses"}},
        "models":{"synthetic":{"windows":{"other-model":400000}}}});
    let mut same = spec()?;
    apply(
        &config,
        "box-b",
        &mut same,
        &serde_json::json!({"model":"synthetic-model"}),
    )
    .map_err(|e| std::io::Error::other(e.message))?;
    assert_eq!(same.inputs.ctx_window, Some(200000));
    assert_eq!(same.inputs.ctx_limit, Some(140000));
    let mut changed = spec()?;
    apply(
        &config,
        "box-b",
        &mut changed,
        &serde_json::json!({"model":"other-model"}),
    )
    .map_err(|e| std::io::Error::other(e.message))?;
    assert_eq!(changed.inputs.ctx_window, Some(400000));
    assert_eq!(changed.inputs.ctx_limit, Some(280000));
    assert!(
        !changed
            .launch
            .env
            .contains_key("AIRSHIP_OBSERVED_CONTEXT_WINDOW")
    );
    let mut provider = spec()?;
    provider.inputs.ctx_limit_source = Some("explicit".into());
    apply(
        &config,
        "box-b",
        &mut provider,
        &serde_json::json!({"provider":"endpoint"}),
    )
    .map_err(|e| std::io::Error::other(e.message))?;
    assert_eq!(provider.inputs.ctx_window, None);
    assert_eq!(
        provider
            .launch
            .provider
            .as_ref()
            .and_then(|value| value["id"].as_str()),
        Some("endpoint")
    );
    assert!(
        !provider
            .launch
            .env
            .contains_key("AIRSHIP_OBSERVED_CONTEXT_WINDOW")
    );
    Ok(())
}

#[test]
fn carried_explicit_limit_fails_instead_of_clamping() -> Result<(), Box<dyn std::error::Error>> {
    let mut spec = spec()?;
    spec.inputs.ctx_limit_source = Some("explicit".into());
    let config = serde_json::json!({"models":{"synthetic":{"windows":{"other-model":100000}}}});
    let failure = apply(
        &config,
        "box-b",
        &mut spec,
        &serde_json::json!({"model":"other-model"}),
    )
    .err()
    .ok_or("expected invalid limit")?;
    assert_eq!(failure.code, "invalid_ctx_limit");
    assert_eq!(failure.details["min"], 50000);
    assert_eq!(failure.details["max"], 100000);
    Ok(())
}

#[test]
fn context_fit_warns_at_limit_and_preserves_explicit_remedy()
-> Result<(), Box<dyn std::error::Error>> {
    let source = spec()?;
    let fits = context_check(&source, &source, Some(139999));
    assert_eq!(fits["level"], "pass");
    let full = context_check(&source, &source, Some(140000));
    assert_eq!(full["id"], "session.ctx_limit");
    assert_eq!(full["level"], "warn");
    assert!(
        full["remedy"]
            .as_str()
            .is_some_and(|remedy| remedy.contains("--ctx-limit 190000"))
    );
    let too_large = context_check(&source, &source, Some(200000));
    assert!(
        too_large["remedy"]
            .as_str()
            .is_some_and(|remedy| remedy.contains("--model MODEL --ctx-limit 250000"))
    );
    Ok(())
}

#[test]
fn version_compatibility_checks_api_and_release_minor() {
    let compatible = serde_json::json!({"move_api":airship_protocol::MOVE_API,"version":airship_protocol::VERSION});
    assert_eq!(version_check("box-b", &compatible)["level"], "pass");
    let mut incompatible = compatible.clone();
    incompatible["move_api"] = Value::from(u64::from(airship_protocol::MOVE_API) + 1);
    let failed = version_check("box-b", &incompatible);
    assert_eq!(failed["level"], "fail");
    assert_eq!(
        failed["command"],
        serde_json::json!(["airship", "host", "deploy", "box-b"])
    );
    let mut skew = compatible;
    skew["version"] = Value::from("999.1.0");
    assert_eq!(version_check("box-b", &skew)["level"], "warn");
    assert_eq!(version_check("box-b", &Value::Null)["level"], "fail");
}

#[test]
fn verdict_orders_fail_wait_warn_and_applies_leave_before_strict() {
    let mut checks = vec![
        check(
            "ws.nested_repo",
            "fail",
            "nested repository",
            "use --leave ws.nested_repo",
        ),
        check("shared.idle", "wait", "working", "wait for idle"),
    ];
    assert_eq!(finish_checks(&mut checks, &serde_json::json!({})), "fail");
    assert_eq!(
        finish_checks(&mut checks, &serde_json::json!({"leave":"ws.nested_repo"})),
        "wait"
    );
    assert_eq!(checks[0]["level"], "warn");
    assert_eq!(
        finish_checks(&mut checks, &serde_json::json!({"strict":true})),
        "fail"
    );
    let mut nonleavable = vec![check("dest.version", "fail", "incompatible", "deploy")];
    assert_eq!(
        finish_checks(
            &mut nonleavable,
            &serde_json::json!({"leave":"dest.version"})
        ),
        "fail"
    );
}

#[test]
fn changed_model_uses_destination_roster_to_rederive_percentage()
-> Result<(), Box<dyn std::error::Error>> {
    let mut spec = spec()?;
    let roster = [models::RosterModel {
        id: "other-model".into(),
        window: Some(400000),
        efforts: Vec::new(),
    }];
    apply_with_roster(
        &serde_json::json!({}),
        "box-b",
        &mut spec,
        &serde_json::json!({"model":"other-model"}),
        &roster,
    )
    .map_err(|e| std::io::Error::other(e.message))?;
    assert_eq!(spec.inputs.ctx_limit, Some(280000));
    assert_eq!(spec.inputs.window_source.as_deref(), Some("roster"));
    Ok(())
}

#[test]
fn missing_prerequisites_retain_the_full_catalogue_without_passing() {
    let mut checks = vec![check(
        "dest.reachable",
        "fail",
        "offline",
        "restore service",
    )];
    assert_eq!(complete_checks(&mut checks, &serde_json::json!({})), "fail");
    assert_eq!(checks.len(), CHECKS.len());
    for id in CHECKS {
        assert_eq!(checks.iter().filter(|check| check["id"] == *id).count(), 1);
    }
    assert!(
        checks
            .iter()
            .all(|check| matches!(check["level"].as_str(), Some("fail" | "warn")))
    );
}

#[test]
fn destination_runtime_minimum_login_and_source_age_are_checked() {
    let mut facts = serde_json::json!({"installed":true,"logged_in":true,"version":"3.0.0","min_version":"2.0.0"});
    assert_eq!(
        runtime_check("box-b", "synthetic", Some("3.0.0"), &facts, false)["level"],
        "pass"
    );
    facts["version"] = Value::from("1.0.0");
    assert_eq!(
        runtime_check("box-b", "synthetic", None, &facts, false)["level"],
        "fail"
    );
    facts["version"] = Value::from("2.0.0");
    assert_eq!(
        runtime_check("box-b", "synthetic", Some("3.0.0"), &facts, false)["level"],
        "warn"
    );
    facts["logged_in"] = Value::Bool(false);
    assert_eq!(
        runtime_check("box-b", "synthetic", None, &facts, false)["level"],
        "fail"
    );
    assert_eq!(
        runtime_check("box-b", "synthetic", None, &facts, true)["level"],
        "warn"
    );
    facts["logged_in"] = Value::Null;
    assert_eq!(
        runtime_check("box-b", "synthetic", None, &facts, false)["level"],
        "warn"
    );
}

#[test]
fn destination_provider_configuration_controls_observation_retention()
-> Result<(), Box<dyn std::error::Error>> {
    let endpoint = serde_json::json!({"id":"endpoint","name":"Synthetic endpoint","base_url":"https://example.invalid/v1","wire_api":"responses"});
    let custom = serde_json::json!({"providers":{"endpoint":endpoint},"models":{"synthetic":{"default":{"provider":"endpoint"},"windows":{"synthetic-model":400000}}}});
    let mut unchanged = spec()?;
    unchanged.launch.provider = Some(endpoint.clone());
    apply(&custom, "box-b", &mut unchanged, &serde_json::json!({}))
        .map_err(|e| std::io::Error::other(e.message))?;
    assert_eq!(unchanged.inputs.ctx_window, Some(200000));
    assert_eq!(unchanged.inputs.window_source.as_deref(), Some("observed"));
    let mut changed = spec()?;
    changed.inputs.ctx_limit_source = Some("explicit".into());
    apply(&custom, "box-b", &mut changed, &serde_json::json!({}))
        .map_err(|e| std::io::Error::other(e.message))?;
    assert_eq!(changed.inputs.ctx_window, None);
    let native = serde_json::json!({"models":{"synthetic":{"default":{"provider":""},"windows":{"synthetic-model":400000}}}});
    apply(&native, "box-b", &mut unchanged, &serde_json::json!({}))
        .map_err(|e| std::io::Error::other(e.message))?;
    assert_eq!(unchanged.inputs.ctx_window, Some(400000));
    assert_eq!(unchanged.inputs.ctx_limit, Some(280000));
    assert_eq!(unchanged.launch.provider, None);
    Ok(())
}

#[test]
fn path_mapping_respects_component_boundaries() {
    let mut value = serde_json::json!({"argv":["/source/work/run","/source/workbench","--flag"],"cwd":"/source/work"});
    remap(&mut value, "/source/work", "/destination/work");
    assert_eq!(value["argv"][0], "/destination/work/run");
    assert_eq!(value["argv"][1], "/source/workbench");
    assert_eq!(value["cwd"], "/destination/work");
}

#[test]
fn framework_tier_alias_survives_a_move_unless_the_destination_pins_a_model()
-> Result<(), Box<dyn std::error::Error>> {
    let pinned = serde_json::json!({"models":{"codex":{"default":{"model":"destination-pin"}}}});
    let source_pin = serde_json::json!({"hosts":{"box-a":{"tiers":{"balanced":{"codex":{"model":"moving-alias"}}}}}});
    for (config, source, model) in [
        (Value::Null, "tier:balanced", Some("moving-alias")),
        (pinned, "tier:balanced", Some("destination-pin")),
        (source_pin, "tier-pin:balanced", None),
    ] {
        let mut spec = spec()?;
        spec.runtime = "codex".into();
        spec.tier = Some("balanced".into());
        spec.model = Some("moving-alias".into());
        spec.launch.model = spec.model.clone();
        spec.inputs.model_source = Some(source.into());
        apply(&config, "box-b", &mut spec, &Value::Null).map_err(|failure| failure.message)?;
        assert_eq!(spec.launch.model.as_deref(), model);
    }
    Ok(())
}
