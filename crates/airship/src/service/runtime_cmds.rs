use super::*;
use airship_engine::{
    config::document,
    runtimes::{
        ReadAdapter,
        roster::{self, Roster},
    },
};
use std::collections::BTreeMap;

fn defaults(
    config: &Value,
    host: &str,
    adapters: &BTreeMap<String, ReadAdapter>,
) -> Result<Value, ErrorRecord> {
    let mut role_runtimes = json!({});
    for role in ["orchestrator", "lane", "agent"] {
        let key = format!("{role}_runtime");
        if let Some(runtime) = config["hosts"][host]["defaults"][&key]
            .as_str()
            .or(config["defaults"][&key].as_str())
        {
            role_runtimes[role] = json!(runtime);
        }
    }
    let mut runtimes = json!({});
    for (runtime, adapter) in adapters {
        let mut rows = json!({});
        for role in ["default", "orchestrator", "lane", "agent"] {
            rows[role] =
                roster::defaults_row(config, host, runtime, role, *adapter, &Roster::default())?;
        }
        runtimes[runtime] = rows;
    }
    Ok(json!({"host":host, "role_runtimes":role_runtimes, "runtimes":runtimes}))
}

pub async fn dispatch(service: &Service) -> DispatchResult {
    let home = service.home.clone();
    let host = service.host.clone();
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let adapters = context
        .read_adapters
        .iter()
        .filter(|(name, _)| {
            roster::visible(name, std::env::var("AIRSHIP_TEST").as_deref() == Ok("1"))
        })
        .map(|(name, adapter)| (name.clone(), *adapter))
        .collect();
    let result = tokio::task::spawn_blocking(move || {
        let document = document::Document::load(&home)?;
        let mut config = document::defaults("")?;
        document::merge(&mut config, &document.raw);
        defaults(&config, &host, &adapters)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))??;
    Ok((result, None))
}

#[cfg(test)]
mod tests {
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
}
