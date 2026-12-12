use super::*;

#[test]
fn claude_start_context_matches_defaults_without_limit_override() -> Result<(), ErrorRecord> {
    for configured in [false, true] {
        for (model, window, source) in [
            (None, 200000, "assumed"),
            (Some("synthetic-model"), 200000, "assumed"),
            (Some("synthetic-model[1m]"), 1000000, "id"),
        ] {
            let mut config = json!({});
            if configured {
                config["context"] = json!({"claude":{"limit":"70%"}});
            }
            let overrides = Overrides {
                model: model.map(String::from),
                ..Overrides::default()
            };
            let resolved = resolve_launch(
                Request {
                    config: &config,
                    host: "box-a",
                    runtime: "claude",
                    role: "agent",
                    tier: None,
                    framework_tier: None,
                    overrides: &overrides,
                    saved: None,
                    moving: false,
                    policy: RuntimePolicy {
                        efforts: &[],
                        default_percent: None,
                        window: None,
                        window_source: "unknown",
                        ceiling: None,
                        roster: &[],
                    },
                },
                Some(super::super::ReadAdapter::Claude),
            )?;
            config["models"] = json!({"claude":{"agent":{"model":model}}});
            let defaults = defaults_row(
                &config,
                "box-a",
                "claude",
                "agent",
                super::super::ReadAdapter::Claude,
                &Roster::default(),
            )?;
            assert_eq!(resolved.window, Some(window));
            assert_eq!(resolved.context_limit, Some(window * 70 / 100));
            assert_eq!(resolved.window_source, source);
            assert_eq!(
                resolved.saved.context_source.as_deref(),
                Some("derived:70%")
            );
            assert_eq!(defaults["ctx_window"], json!(resolved.window));
            assert_eq!(defaults["ctx_limit"], json!(resolved.context_limit));
            assert_eq!(resolved.saved.model.as_deref(), model);
        }
    }
    Ok(())
}

#[test]
fn native_priority_visibility_and_configured_unknown() -> Result<(), ErrorRecord> {
    let mut roster = Roster::codex(
        &json!({"models":[
            {"slug":"synthetic-hidden","priority":0,"visibility":"hidden"},
            {"slug":"synthetic-b","priority":2,"visibility":"list","context_window":100000},
            {"slug":"synthetic-a","priority":1,"visibility":"list","context_window":200000,
             "effective_context_window_percent":90,"supported_reasoning_levels":[{"effort":"high"}]}
        ]}),
        None,
    )?;
    assert_eq!(roster.default_model.as_deref(), Some("synthetic-a"));
    assert_eq!(roster.models[1].compact_pct, Some(0.9));
    roster.include_configured("synthetic-unlisted", Some(300000));
    assert_eq!(
        roster.models.last().map(|model| model.id.as_str()),
        Some("synthetic-unlisted")
    );
    assert_eq!(roster.default_model.as_deref(), Some("synthetic-a"));
    let configured = Roster::codex(&json!([]), Some("synthetic-unlisted"))?;
    assert_eq!(
        configured.default_model.as_deref(),
        Some("synthetic-unlisted")
    );
    assert!(Roster::codex(&json!({}), None).is_err());
    Ok(())
}

#[test]
fn defaults_preserve_overlay_and_context_sources() -> Result<(), ErrorRecord> {
    let config = json!({"models":{"synthetic":{"default":{"model":"synthetic-base","effort":"high"}}},
        "hosts":{"box-a":{"models":{"synthetic":{"lane":{"model":"synthetic-host"}}}}},
        "context":{"synthetic":{"limit_pct":60}}});
    let row = defaults_row(
        &config,
        "box-a",
        "synthetic",
        "lane",
        super::super::ReadAdapter::Claude,
        &Roster::default(),
    )?;
    assert_eq!(row["model"], "synthetic-host");
    assert_eq!(row["effort"], "high");
    assert_eq!(row["ctx_limit"], 120000);
    assert_eq!(
        row["sources"]["model"],
        "config:hosts.box-a.models.synthetic.lane"
    );
    assert_eq!(row["sources"]["ctx_limit"], "derived:60%");
    Ok(())
}

#[test]
fn native_default_window_and_unknown_configured_model() -> Result<(), ErrorRecord> {
    let roster = Roster::codex(
        &json!([{
            "slug":"synthetic-native", "context_window":400000, "visibility":"list"
        }]),
        None,
    )?;
    let row = defaults_row(
        &json!({}),
        "box-a",
        "synthetic",
        "default",
        super::super::ReadAdapter::Codex,
        &roster,
    )?;
    assert_eq!(row["model"], "synthetic-native");
    assert_eq!(row["ctx_window"], 400000);
    assert_eq!(row["sources"]["model"], "runtime default");
    let row = defaults_row(
        &json!({"models":{"synthetic":{"default":{"model":"synthetic-unknown"}}}}),
        "box-a",
        "synthetic",
        "default",
        super::super::ReadAdapter::Codex,
        &roster,
    )?;
    assert_eq!(row["model"], "synthetic-unknown");
    assert!(row["ctx_window"].is_null());
    Ok(())
}

#[test]
fn custom_provider_does_not_borrow_native_roster_window() -> Result<(), ErrorRecord> {
    let config = json!({"models":{"synthetic":{"default":{"model":"synthetic-model","provider":"endpoint-a"},"windows":{"synthetic-model":500000}}}});
    let roster = Roster::codex(
        &json!([{"slug":"synthetic-model","context_window":200000,"visibility":"list"}]),
        None,
    )?;
    let row = defaults_row(
        &config,
        "box-a",
        "synthetic",
        "default",
        super::super::ReadAdapter::Codex,
        &roster,
    )?;
    assert!(row["ctx_window"].is_null());
    assert_eq!(row["provider"], "endpoint-a");
    Ok(())
}

#[test]
fn provider_roster_preserves_identity_metadata_and_native_defaults() -> Result<(), ErrorRecord> {
    use crate::runtimes::{ReadAdapter, providers::Provider};
    let mut provider = Provider {
        id: "endpoint".into(),
        name: "Example endpoint".into(),
        base_url: "https://example.invalid/v1".into(),
        wire_api: "responses".into(),
        headers: BTreeMap::new(),
        models: vec!["shared-model".into()],
    };
    let mut roster = Roster::default();
    roster.include_configured("shared-model", Some(1234));
    roster.default_model = Some("shared-model".into());
    let fetched = vec!["shared-model".into(), "fetched-model".into()];
    roster.include_provider(ReadAdapter::Claude, &provider, &fetched);
    assert_eq!(roster.models.len(), 1);
    provider.wire_api = "chat".into();
    roster.include_provider(ReadAdapter::Codex, &provider, &fetched);
    assert_eq!(roster.models.len(), 1);
    provider.wire_api = "responses".into();
    roster.include_provider(ReadAdapter::Codex, &provider, &fetched);
    roster.include_provider(ReadAdapter::Codex, &provider, &fetched);
    assert_eq!(roster.models.len(), 3);
    let row = &roster.models[2];
    assert_eq!(row.provider.as_deref(), Some("endpoint"));
    assert_eq!(row.provider_name.as_deref(), Some("Example endpoint"));
    assert_eq!(row.sources, ["fetched", "manual", "provider"]);
    assert!(row.window.is_none() && row.efforts.is_empty());
    roster.include_configured("shared-model", Some(5678));
    assert_eq!(roster.models[0].window, Some(5678));
    assert!(roster.models[2].window.is_none());
    assert_eq!(roster.default_model.as_deref(), Some("shared-model"));
    provider.id = "second".into();
    roster.include_provider(ReadAdapter::Codex, &provider, &[]);
    assert_eq!(roster.models.len(), 4);
    assert_eq!(roster.models[3].sources, ["manual", "provider"]);
    Ok(())
}

#[test]
fn provider_manual_and_roster_limits_are_bounded() {
    use crate::runtimes::{ReadAdapter, providers::Provider};
    let mut provider = Provider {
        id: "endpoint".into(),
        name: "Example".into(),
        base_url: "https://example.invalid/v1".into(),
        wire_api: "responses".into(),
        headers: BTreeMap::new(),
        models: (0..50).map(|n| format!("manual-{n}")).collect(),
    };
    assert!(provider.validate().is_ok());
    let mut roster = Roster::default();
    roster.include_provider(ReadAdapter::Codex, &provider, &[]);
    assert_eq!(roster.models.len(), 50);
    provider.models.push("over-limit".into());
    assert!(provider.validate().is_err());
    let fetched = (0..5000)
        .map(|n| format!("fetched-{n}"))
        .collect::<Vec<_>>();
    roster.include_provider(ReadAdapter::Codex, &provider, &fetched);
    assert_eq!(roster.models.len(), 4096);
    provider.id = "another".into();
    roster.include_provider(ReadAdapter::Codex, &provider, &fetched);
    assert_eq!(roster.models.len(), 4096);
}
