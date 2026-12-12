use super::*;
use crate::service::{config, delivery, settings};

fn request(command: CommandId, arguments: Value) -> TestResult<Invocation> {
    Ok(Invocation {
        command,
        arguments: serde_json::from_value(arguments)?,
        options: Default::default(),
    })
}

#[test]
fn invalid_tier_sets_never_remove_the_existing_definition() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let path = service.home.join("config.json");
        let mut original: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        original["self"] = json!("destination");
        original["tiers"]["review"] = json!({"use":"keep"});
        std::fs::write(&path, original.to_string())?;
        for definition in [
            None,
            Some(Value::Null),
            Some(json!({"use":"replace"})),
            Some(json!([])),
            Some(json!(1)),
            Some(json!(false)),
            Some(json!("null")),
            Some(json!("[]")),
            Some(json!("{")),
            Some(json!(r#"{"effort":{"stub":false}}"#)),
            Some(json!(r#"{"options":null}"#)),
            Some(json!(r#"{"options":[{}]}"#)),
            Some(json!(r#"{"options":[["stub","model",null,null]]}"#)),
        ] {
            let mut operator = settings::service_caller(&service).await.map_err(failure)?;
            let mut edit = request(CommandId::TiersSet, json!({"name":"review"}))?;
            if let Some(value) = definition {
                edit.arguments.insert("definition".into(), value);
            }
            let result =
                config::dispatch(&service, &mut operator, &edit, Some(request_key()?)).await;
            assert_eq!(result.err().map(|e| e.code), Some("invalid_value".into()));
            let reply = crate::service::dispatch(
                &service,
                &mut operator,
                &edit,
                Some(request_key()?),
                None,
            )
            .await;
            assert_eq!(reply.err().map(|e| e.code), Some("invalid_value".into()));
            assert_eq!(std::fs::read_to_string(&path)?, original.to_string());
        }
        Ok(())
    })
}

#[test]
fn tier_batches_validate_later_edits_and_report_the_offending_option() -> TestResult {
    use airship_engine::config::{
        document::Document,
        write::{Action, Edit},
    };
    let fixture = Fixture::new()?;
    let edit = |key: &str, value| Edit {
        key: key.into(),
        value: Some(value),
        host: None,
    };
    let validate = |edits| {
        let document = Document::load(&fixture.0)?;
        crate::service::tiers::validate(document, &Action::Batch(edits))
    };
    let base = edit("models.synthetic.default.model", json!("base"));
    let tier = edit("tiers.review.synthetic.model", json!("tier"));
    let invalid = edit(
        "hosts.local.tiers.review",
        json!({"options":[{"runtime":"synthetic","model":"ok"},{}]}),
    );
    let invalid_option = validate(vec![base.clone(), invalid])
        .err()
        .ok_or("invalid option accepted")?;
    assert_eq!(
        invalid_option.details["key"],
        "hosts.local.tiers.review.options[1]"
    );
    let mapping = edit("role_tiers.agent", json!("review"));
    validate(vec![mapping, tier]).map_err(failure)?;
    let stale = edit("role_tiers.removed", json!("review"));
    let refusal = validate(vec![base, stale])
        .err()
        .ok_or("unknown role accepted")?;
    assert_eq!(refusal.details["key"], "role_tiers.removed");
    assert!(
        refusal
            .hint
            .is_some_and(|hint| hint.contains("airship tiers role removed"))
    );
    let mut document = Document::load(&fixture.0).map_err(failure)?;
    document.raw["role_tiers"] = json!({"removed":"review","other":"review"});
    let reset = Edit {
        key: "role_tiers.removed".into(),
        value: None,
        host: None,
    };
    crate::service::tiers::validate(document, &Action::Edit(reset)).map_err(failure)?;
    Ok(())
}

#[test]
fn tier_limit_checks_host_writes_but_permits_listing_launch_and_repair() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let mut operator = settings::service_caller(&service).await.map_err(failure)?;
        let path = service.home.join("config.json");
        let tiers: serde_json::Map<_, _> =
            (0..28).map(|i| (format!("extra-{i}"), json!({}))).collect();
        let mut config = json!({"self":"destination","framework":"default","hosts":{"destination":{}},"tiers":tiers});
        std::fs::write(&path, config.to_string())?;
        for (command, args) in [
            (
                CommandId::ConfigSet,
                json!({"key":"hosts.destination.tiers.extra","value":"{}"}),
            ),
            (CommandId::TiersRole, json!({"role":"gate","tier":"fast"})),
        ] {
            let result = config::dispatch(
                &service,
                &mut operator,
                &request(command, args)?,
                Some(request_key()?),
            )
            .await;
            assert_eq!(result.err().map(|e| e.code), Some("invalid_value".into()));
        }
        config["tiers"]["extra"] = json!({});
        std::fs::write(&path, config.to_string())?;
        let list = request(CommandId::TiersLs, json!({}))?;
        let (listing, _) =
            crate::service::framework_cmds::dispatch(&service, &mut operator, &list, None)
                .await
                .map_err(failure)?;
        assert_eq!(listing["tiers"].as_array().map(Vec::len), Some(33));
        assert_eq!(listing["warnings"][0]["code"], "tier_limit_exceeded");
        let mut start = invocation(&fixture.0);
        start.options.insert("dry_run".into(), json!(true));
        dispatch(&service, &mut operator, &start, Some(request_key()?))
            .await
            .map_err(failure)?;
        let remove = request(CommandId::TiersRm, json!({"name":"extra"}))?;
        config::dispatch(&service, &mut operator, &remove, Some(request_key()?))
            .await
            .map_err(failure)?;
        let (listing, _) =
            crate::service::framework_cmds::dispatch(&service, &mut operator, &list, None)
                .await
                .map_err(failure)?;
        assert_eq!(listing["tiers"].as_array().map(Vec::len), Some(32));
        assert!(listing["warnings"].is_null());
        Ok(())
    })
}

#[test]
fn remote_units_propose_and_only_an_operator_answer_applies() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let path = service.home.join("config.json");
        let config =
            json!({"self":"destination","framework":"none","hosts":{"destination":{"slots":20}}});
        std::fs::write(&path, config.to_string())?;
        let heavy = || -> TestResult<Value> {
            let saved: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
            Ok(saved["hosts"]["destination"]["heavy_slots"].clone())
        };
        let set = |slots: u64| {
            request(
                CommandId::HostSet,
                json!({"id":"destination","heavy_slots":slots}),
            )
        };
        let answer = |id: &Value, choice: (&str, Value)| {
            request(
                CommandId::Answer,
                json!({"id":id,choice.0:choice.1,"operator":true}),
            )
        };
        let (mut unit, _origin, _destination) =
            delegated(&fixture.0, false, Default::default()).await?;
        let mut operator = settings::service_caller(&service).await.map_err(failure)?;
        let mut dry = set(3)?;
        dry.options.insert("dry_run".into(), json!(true));
        let (preview, _) = config::dispatch(&service, &mut unit, &dry, Some(request_key()?))
            .await
            .map_err(failure)?;
        assert_eq!(preview["would_propose"], true);
        let (proposed, _) = config::dispatch(&service, &mut unit, &set(3)?, Some(request_key()?))
            .await
            .map_err(failure)?;
        let change = "airship host set destination --heavy-slots 3";
        assert_eq!(proposed["proposed"], true);
        assert_eq!(proposed["change"], change);
        assert_eq!(proposed["decision"]["action"]["summary"], change);
        let asker = &proposed["decision"]["asker"];
        assert_eq!(
            (&asker["caller_host"], &asker["via_unit"]),
            (&json!("origin"), &json!("parent-unit"))
        );
        assert!(
            asker["label"]
                .as_str()
                .is_some_and(|label| label.starts_with("settings-"))
        );
        assert!(heavy()?.is_null());
        let id = &proposed["decision"]["id"];
        let accept = answer(id, ("accept", json!(true)))?;
        let refused = delivery::dispatch(&service, &mut unit, &accept, Some(request_key()?)).await;
        assert_eq!(refused.err().map(|e| e.code), Some("operator_only".into()));
        for choice in [("choose", json!(1)), ("text", json!("Apply change"))] {
            let copied = answer(id, choice)?;
            let copied = delivery::dispatch(&service, &mut operator, &copied, Some(request_key()?));
            assert_eq!(
                copied.await.err().map(|e| e.code),
                Some("operator_only".into())
            );
        }
        assert!(heavy()?.is_null());
        let once = request_key()?;
        let (approved, _) =
            delivery::dispatch(&service, &mut operator, &accept, Some(once.clone()))
                .await
                .map_err(failure)?;
        assert_eq!(approved["decision"]["answer"], format!("Applied: {change}"));
        assert_eq!(heavy()?, 3);
        let (replayed, _) = delivery::dispatch(&service, &mut operator, &accept, Some(once))
            .await
            .map_err(failure)?;
        assert_eq!(replayed["decision"], approved["decision"]);
        let (second, _) = config::dispatch(&service, &mut unit, &set(9)?, Some(request_key()?))
            .await
            .map_err(failure)?;
        let reject = answer(&second["decision"]["id"], ("text", json!("Not now")))?;
        let (rejected, _) =
            delivery::dispatch(&service, &mut operator, &reject, Some(request_key()?))
                .await
                .map_err(failure)?;
        assert_eq!(rejected["decision"]["status"], "answered");
        assert_eq!(heavy()?, 3);
        let secret = request(
            CommandId::ConfigSet,
            json!({"key":"providers.relay","value":"{}"}),
        )?;
        let denied = config::dispatch(&service, &mut unit, &secret, Some(request_key()?)).await;
        assert_eq!(denied.err().map(|e| e.code), Some("operator_only".into()));
        let tier = request(
            CommandId::TiersSet,
            json!({"name":"review","definition":r#"{"options":[{"runtime":"stub","model":"m-1"}]}"#}),
        )?;
        let (pending, _) = config::dispatch(&service, &mut unit, &tier, Some(request_key()?))
            .await
            .map_err(failure)?;
        assert_eq!(pending["proposed"], true);
        let read = || -> TestResult<Value> { Ok(serde_json::from_slice(&std::fs::read(&path)?)?) };
        assert!(read()?["tiers"].is_null());
        let accept = answer(&pending["decision"]["id"], ("accept", json!(true)))?;
        delivery::dispatch(&service, &mut operator, &accept, Some(request_key()?))
            .await
            .map_err(failure)?;
        assert_eq!(read()?["tiers"]["review"]["options"][0]["model"], "m-1");
        let option = json!({"runtime":"stub","model":"'".repeat(1024)});
        let definition = json!({"options":vec![option; 16]});
        let large = request(
            CommandId::TiersSet,
            json!({"name":"large","definition":definition.to_string()}),
        )?;
        let (pending, _) = config::dispatch(&service, &mut unit, &large, Some(request_key()?))
            .await
            .map_err(failure)?;
        assert!(
            pending["change"]
                .as_str()
                .is_some_and(|summary| summary.len() > 32768)
        );
        let accept = answer(&pending["decision"]["id"], ("accept", json!(true)))?;
        delivery::dispatch(&service, &mut operator, &accept, Some(request_key()?))
            .await
            .map_err(failure)?;
        assert_eq!(read()?["tiers"]["large"], definition);
        let odd = json!({"key":"notify.k","value":"a&&b \u{1b}[2K\u{202e}'"});
        let odd = settings::summary(&request(CommandId::ConfigSet, odd)?);
        assert_eq!(
            odd,
            "airship config set notify.k $'a&&b \\u001b[2K\\u202e\\''"
        );
        let (direct, _) = config::dispatch(&service, &mut operator, &set(4)?, Some(request_key()?))
            .await
            .map_err(failure)?;
        assert!(direct["proposed"].is_null());
        assert_eq!(heavy()?, 4);
        Ok(())
    })
}

#[test]
fn unit_model_changes_become_proposals() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let mut service = service(&fixture.0).await?;
        if let Some(context) = &mut service.units {
            let codex = airship_engine::runtimes::ReadAdapter::Codex;
            context.read_adapters.insert("codex".into(), codex);
        }
        let config = json!({"self":"destination","framework":"none","hosts":{"destination":{}}});
        std::fs::write(service.home.join("config.json"), config.to_string())?;
        let before = std::fs::read(service.home.join("config.json"))?;
        let (mut unit, _origin, _destination) =
            delegated(&fixture.0, false, Default::default()).await?;
        for (command, arguments) in [
            (
                CommandId::ModelsUse,
                json!({"runtime":"codex","model":"m-1","role":"default"}),
            ),
            (
                CommandId::ModelsCtx,
                json!({"runtime":"codex","limit":"350k"}),
            ),
        ] {
            let invocation = request(command, arguments)?;
            let key = Some(request_key()?);
            let (proposed, _) =
                crate::service::runtime_cmds::model_write(&service, &mut unit, &invocation, key)
                    .await
                    .map_err(failure)?;
            assert_eq!(proposed["proposed"], true, "{proposed}");
        }
        assert_eq!(std::fs::read(service.home.join("config.json"))?, before);
        Ok(())
    })
}
