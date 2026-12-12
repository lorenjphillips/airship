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
