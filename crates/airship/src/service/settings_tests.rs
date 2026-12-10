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
        let (proposed, _) = config::dispatch(&service, &mut unit, &set(3)?, Some(request_key()?))
            .await
            .map_err(failure)?;
        let change = "airship host set destination --heavy-slots 3";
        assert_eq!(proposed["proposed"], true);
        assert_eq!(proposed["change"], change);
        assert_eq!(proposed["decision"]["action"]["summary"], change);
        assert_eq!(
            proposed["decision"]["asker"],
            json!({"kind":"external","label":"settings","caller_host":"origin","via_unit":"parent-unit"})
        );
        assert!(heavy()?.is_null());
        let id = &proposed["decision"]["id"];
        let accept = answer(id, ("accept", json!(true)))?;
        let refused = delivery::dispatch(&service, &mut unit, &accept, Some(request_key()?)).await;
        assert_eq!(refused.err().map(|e| e.code), Some("operator_only".into()));
        assert!(heavy()?.is_null());
        let (approved, _) =
            delivery::dispatch(&service, &mut operator, &accept, Some(request_key()?))
                .await
                .map_err(failure)?;
        assert_eq!(approved["decision"]["answer"], format!("Applied: {change}"));
        assert_eq!(heavy()?, 3);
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
        let (direct, _) = config::dispatch(&service, &mut operator, &set(4)?, Some(request_key()?))
            .await
            .map_err(failure)?;
        assert!(direct["proposed"].is_null());
        assert_eq!(heavy()?, 4);
        Ok(())
    })
}
