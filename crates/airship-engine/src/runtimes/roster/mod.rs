mod native;
mod providers;
pub use super::permissions::permission_flags;
pub use native::{
    has_login_help, help_metadata, load_native, native_argv, native_files, native_roster,
    native_version, parse_help_models, read_native_file, roster_input, status_args, toml_model,
    tool_row,
};
mod discovery;
pub use discovery::{discovery, discovery_request, frontmatter};

use crate::config::models::{Overrides, Request, RosterModel, RuntimePolicy};
use airship_protocol::public::ErrorRecord;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Model {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_name: Option<String>,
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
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
                    provider: None,
                    provider_name: None,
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
        if let Some(model) = self
            .models
            .iter_mut()
            .find(|model| model.provider.is_none() && model.id == id)
        {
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
            provider: None,
            provider_name: None,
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

pub fn resolve_launch(
    mut request: Request<'_>,
    adapter: Option<super::ReadAdapter>,
    custom_provider: bool,
) -> Result<crate::config::models::Resolved, ErrorRecord> {
    if custom_provider {
        return request.resolve_with_deferred_percentage(true);
    }
    if let Some(super::ReadAdapter::Claude) = adapter {
        let selected = request.model();
        request.policy.window = Some(super::claude::usage::context_window(
            selected.as_deref(),
            None,
        ));
        request.policy.window_source = if selected.as_deref().is_some_and(|id| id.ends_with("[1m]"))
        {
            "id"
        } else {
            "assumed"
        };
        request.policy.default_percent = Some(70.0);
    }
    request.resolve()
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
        .filter(|model| model.provider.is_none())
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
    let provider = field("provider").filter(|id| !id.is_empty());
    let overrides = Overrides {
        model: if field("model").is_none() && provider.is_none() {
            roster.default_model.clone()
        } else {
            None
        },
        ..Overrides::default()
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
    let resolved = resolve_launch(
        Request {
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
                default_percent: None,
                window: None,
                window_source: "unknown",
                ceiling: None,
                roster: if provider.is_none() { &models } else { &[] },
            },
        },
        Some(adapter),
        provider.is_some(),
    )?;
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
mod tests;

pub(crate) const CACHE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS runtime_command_cache(key TEXT PRIMARY KEY,version TEXT NOT NULL,data TEXT NOT NULL,updated_at INTEGER NOT NULL);";
pub enum CacheRequest {
    Get {
        key: String,
        version: Option<String>,
        max_age: u64,
    },
    Put {
        key: String,
        version: String,
        data: Value,
    },
    Login {
        key: String,
        logged_in: Option<bool>,
        remedy: Value,
    },
}
pub(crate) fn cache_bytes(request: &CacheRequest) -> crate::storage::Result<usize> {
    let (key, bytes) = match request {
        CacheRequest::Get { key, version, .. } => (key, version.as_ref().map_or(0, String::len)),
        CacheRequest::Put { key, version, data } => {
            (key, version.len() + serde_json::to_vec(data)?.len())
        }
        CacheRequest::Login { key, remedy, .. } => (key, serde_json::to_vec(remedy)?.len()),
    };
    if key.len() > 1024 || bytes > 2 * 1024 * 1024 {
        return Err(crate::storage::Error::InvalidRequest("runtime_cache"));
    }
    Ok(key.len() + bytes)
}
pub(crate) fn cache(
    connection: &rusqlite::Connection,
    request: CacheRequest,
    now: u64,
) -> crate::storage::Result<Option<Value>> {
    use rusqlite::{OptionalExtension, params};
    cache_bytes(&request)?;
    match request {
        CacheRequest::Get {
            key,
            version,
            max_age,
        } => {
            let value: Option<(String, String, u64)> = connection
                .query_row(
                    "SELECT version,data,updated_at FROM runtime_command_cache WHERE key=?1",
                    [key],
                    |row| Ok((row.get(0)?, row.get(1)?, crate::storage::unsigned(row, 2)?)),
                )
                .optional()?;
            value
                .filter(|(saved, _, at)| {
                    version.as_ref().is_none_or(|version| version == saved)
                        && now >= *at
                        && now - *at <= max_age
                })
                .map(|(_, value, _)| serde_json::from_str(&value).map_err(Into::into))
                .transpose()
                .map(|value: Option<Value>| value.filter(|value| !value.is_null()))
        }
        CacheRequest::Put { key, version, data } => {
            let count: u64 =
                connection.query_row("SELECT count(*) FROM runtime_command_cache", [], |row| {
                    crate::storage::unsigned(row, 0)
                })?;
            if count >= 4096 {
                connection.execute("DELETE FROM runtime_command_cache WHERE key=(SELECT key FROM runtime_command_cache ORDER BY updated_at,key LIMIT 1)",[])?;
            }
            connection.execute("INSERT INTO runtime_command_cache VALUES(?1,?2,?3,?4) ON CONFLICT(key) DO UPDATE SET version=excluded.version,data=excluded.data,updated_at=excluded.updated_at",params![key,version,data.to_string(),crate::storage::db(now)?])?;
            Ok(None)
        }
        CacheRequest::Login {
            key,
            logged_in,
            remedy,
        } => {
            connection.execute(
                "UPDATE runtime_command_cache SET data=json_set(data,'$.logged_in',json(?2),'$.remedy',json(?3),'$.login_at',?4) WHERE key=?1 AND json_type(data)='object' AND CASE ?2 WHEN 'true' THEN json_extract(data,'$.logged_in') IS NOT 1 WHEN 'false' THEN 1 ELSE json_extract(data,'$.logged_in')=0 END",
                params![key, json!(logged_in).to_string(), remedy.to_string(), crate::storage::db(now)?],
            )?;
            Ok(None)
        }
    }
}

#[cfg(test)]
mod native_metadata_tests;

#[cfg(test)]
mod command_metadata_tests;

pub fn no_runtime(name: &str) -> bool {
    name.is_empty() || name == "none"
}

pub fn adapter(name: &str) -> Option<super::ReadAdapter> {
    match name {
        "claude" => Some(super::ReadAdapter::Claude),
        "codex" => Some(super::ReadAdapter::Codex),
        "antigravity" => Some(super::ReadAdapter::Antigravity),
        _ => None,
    }
}
