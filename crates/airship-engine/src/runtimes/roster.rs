use crate::config::models::{Overrides, Request, RosterModel, RuntimePolicy};
use airship_protocol::public::ErrorRecord;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Model {
    pub id: String,
    pub label: String,
    pub window: Option<u64>,
    pub max_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_source: Option<String>,
    pub compact_pct: Option<f64>,
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
    pub hidden: bool,
    pub priority: i64,
    pub sources: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Roster {
    pub models: Vec<Model>,
    pub default_model: Option<String>,
}

impl Roster {
    pub fn codex(value: &Value, configured_default: Option<&str>) -> Result<Self, ErrorRecord> {
        let entries = value
            .as_array()
            .or_else(|| value["models"].as_array())
            .ok_or_else(|| {
                crate::config::document::error("invalid_value", "invalid native model roster")
            })?;
        if entries.len() > 4096 {
            return Err(crate::config::document::error(
                "invalid_value",
                "native model roster exceeds limit",
            ));
        }
        let mut models = BTreeMap::new();
        for entry in entries {
            let Some(id) = entry["slug"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 1024)
            else {
                continue;
            };
            let efforts = entry["supported_reasoning_levels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|level| level["effort"].as_str())
                .map(String::from)
                .collect();
            let window = entry["context_window"]
                .as_u64()
                .filter(|window| *window > 0);
            models.insert(
                id.to_owned(),
                Model {
                    id: id.into(),
                    label: entry["display_name"].as_str().unwrap_or(id).into(),
                    window,
                    max_window: entry["max_context_window"]
                        .as_u64()
                        .filter(|window| *window > 0)
                        .or(window),
                    window_source: Some("roster".into()),
                    compact_pct: entry["effective_context_window_percent"]
                        .as_f64()
                        .filter(|percent| {
                            percent.is_finite() && *percent > 0.0 && *percent <= 100.0
                        })
                        .map(|percent| percent / 100.0),
                    efforts,
                    default_effort: entry["default_reasoning_level"].as_str().map(String::from),
                    hidden: entry["visibility"].as_str() != Some("list"),
                    priority: entry["priority"].as_i64().unwrap_or(i64::MAX),
                    sources: vec!["roster".into()],
                },
            );
        }
        let mut models: Vec<_> = models.into_values().collect();
        models.sort_by(|left, right| (left.priority, &left.id).cmp(&(right.priority, &right.id)));
        let default_model = configured_default.map(String::from).or_else(|| {
            models
                .iter()
                .find(|model| !model.hidden)
                .map(|model| model.id.clone())
        });
        Ok(Self {
            models,
            default_model,
        })
    }

    pub fn include_configured(&mut self, id: &str, window: Option<u64>) {
        let window = window.filter(|window| *window > 0);
        if let Some(model) = self.models.iter_mut().find(|model| model.id == id) {
            if !model.sources.iter().any(|source| source == "config") {
                model.sources.push("config".into());
            }
            if let Some(window) = window.filter(|window| *window > 0) {
                model.window = Some(window);
                model.window_source = Some("config".into());
            }
            return;
        }
        self.models.push(Model {
            id: id.into(),
            label: id.into(),
            window,
            max_window: None,
            window_source: window.map(|_| "config".into()),
            compact_pct: None,
            efforts: Vec::new(),
            default_effort: None,
            hidden: false,
            priority: i64::MAX,
            sources: vec!["config".into()],
        });
    }
}

pub fn visible(runtime: &str, test: bool) -> bool {
    runtime != "stub" || test
}

pub fn defaults_row(
    config: &Value,
    host: &str,
    runtime: &str,
    role: &str,
    adapter: super::ReadAdapter,
    roster: &Roster,
) -> Result<Value, ErrorRecord> {
    let models: Vec<_> = roster
        .models
        .iter()
        .map(|model| RosterModel {
            id: model.id.clone(),
            window: model.window,
            efforts: model.efforts.clone(),
        })
        .collect();
    let field = |name: &str| {
        [
            &config["hosts"][host]["models"][runtime][role][name],
            &config["models"][runtime][role][name],
            &config["hosts"][host]["models"][runtime]["default"][name],
            &config["models"][runtime]["default"][name],
        ]
        .into_iter()
        .find_map(|value| value.as_str())
    };
    let provider = field("provider");
    let overrides = Overrides {
        model: if field("model").is_none() && provider.is_none() {
            roster.default_model.clone()
        } else {
            None
        },
        ..Overrides::default()
    };
    let selected = field("model").or(roster.default_model.as_deref());
    let (window, source, percent) = match adapter {
        super::ReadAdapter::Claude if provider.is_none() => {
            let window = super::claude::usage::context_window(selected, None);
            (
                Some(window),
                if selected.is_some_and(|id| id.ends_with("[1m]")) {
                    "id"
                } else {
                    "assumed"
                },
                Some(70.0),
            )
        }
        _ => (None, "unknown", None),
    };
    let efforts: Vec<_> = field("effort").into_iter().map(String::from).collect();
    let mut provider_config;
    let effective_config = if provider.is_some() {
        provider_config = config.clone();
        if let Some(record) = provider_config["models"][runtime].as_object_mut() {
            record.remove("windows");
        }
        if let Some(record) = provider_config["hosts"][host]["models"][runtime].as_object_mut() {
            record.remove("windows");
        }
        &provider_config
    } else {
        config
    };
    let resolved = Request {
        config: effective_config,
        host,
        runtime,
        role,
        tier: None,
        framework_tier: None,
        overrides: &overrides,
        saved: None,
        moving: false,
        policy: RuntimePolicy {
            efforts: &efforts,
            default_percent: percent,
            window,
            window_source: source,
            ceiling: None,
            roster: if provider.is_none() { &models } else { &[] },
        },
    }
    .resolve()?;
    let model = resolved.saved.model.as_deref().or_else(|| {
        provider
            .is_none()
            .then_some(roster.default_model.as_deref())
            .flatten()
    });
    let model_source = if resolved.saved.model.is_some() && overrides.model.is_none() {
        resolved.saved.model_source.as_str()
    } else {
        "runtime default"
    };
    let effort_source = if resolved.saved.effort.is_some() {
        resolved.saved.effort_source.as_str()
    } else {
        "none"
    };
    Ok(json!({
        "model": model, "effort": resolved.saved.effort, "provider": provider,
        "ctx_window": resolved.window, "ctx_limit": resolved.context_limit,
        "window_source": resolved.window_source,
        "sources": {"model": model_source, "effort": effort_source,
            "ctx_limit": resolved.saved.context_source.as_deref().unwrap_or("runtime default")}
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
