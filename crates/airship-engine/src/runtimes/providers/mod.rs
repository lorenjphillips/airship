use probe::RESPONSE_LIMIT;
#[cfg(test)]
use redact::key_forms;
mod probe;
#[cfg(test)]
use probe::response_body;
mod redact;
pub use redact::redact_output;
use redact::secret_in_model;
mod endpoint;
mod execution;
pub use endpoint::{BaseUrlBinding, EndpointSpec, require_support};
use execution::execution_request;
pub use execution::{
    ARGV_COUNT_LIMIT, ARGV_JSON_LIMIT, Binding, ExecutionPermit, ensure_key, resolve_id,
    wrap_launch,
};

use crate::{config::document::error, secrets::valid_id};
use airship_protocol::public::ErrorRecord;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const MANUAL_MODEL_LIMIT: usize = 50;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    #[serde(default = "default_wire")]
    pub wire_api: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub models: Vec<String>,
}

pub fn supports(adapter: super::ReadAdapter, wire_api: &str) -> bool {
    adapter
        .endpoint_spec()
        .is_some_and(|endpoint| endpoint.wire_api == wire_api)
}

fn default_wire() -> String {
    "responses".into()
}

impl Provider {
    pub fn validate(&self) -> Result<(), ErrorRecord> {
        let invalid = || error("invalid_value", "invalid nonsecret provider metadata");
        let authority = self
            .base_url
            .strip_prefix("https://")
            .or_else(|| self.base_url.strip_prefix("http://"))
            .ok_or_else(invalid)?
            .split('/')
            .next()
            .unwrap_or_default();
        if !valid_id(&self.id)
            || self.name.is_empty()
            || self.name.len() > 256
            || self.name.chars().any(char::is_control)
            || self.base_url.len() > 2048
            || authority.is_empty()
            || self.base_url.chars().any(|c| {
                c.is_whitespace() || c.is_control() || matches!(c, '@' | '?' | '#' | '\\' | '"')
            })
            || authority.contains('%')
            || !matches!(self.wire_api.as_str(), "responses" | "anthropic" | "chat")
            || self.headers.len() > 32
            || self.models.len() > 4096
        {
            return Err(invalid());
        }
        for (name, value) in &self.headers {
            let lower = name.to_ascii_lowercase();
            if name.is_empty()
                || name.len() > 128
                || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                || [
                    "authorization",
                    "cookie",
                    "token",
                    "secret",
                    "key",
                    "auth",
                    "host",
                    "content-length",
                    "transfer-encoding",
                    "connection",
                    "proxy",
                ]
                .iter()
                .any(|blocked| lower.contains(blocked))
                || value.len() > 4096
                || value.chars().any(char::is_control)
            {
                return Err(invalid());
            }
        }
        for model in &self.models {
            if model.is_empty() || model.len() > 256 || model.chars().any(char::is_control) {
                return Err(invalid());
            }
        }
        Ok(())
    }

    pub fn model_rows(&self) -> Vec<Value> {
        self.model_rows_with(&[])
    }

    pub fn model_rows_with(&self, fetched: &[String]) -> Vec<Value> {
        let mut models = BTreeMap::<&str, Vec<&str>>::new();
        for id in self.models.iter().take(MANUAL_MODEL_LIMIT) {
            models.entry(id).or_default().push("manual");
        }
        for id in fetched.iter().take(4096) {
            models.entry(id).or_default().push("fetched");
        }
        models
            .into_iter()
            .map(|(id, mut sources)| {
                sources.sort_unstable();
                sources.dedup();
                sources.push("provider");
                json!({"id":id,"label":id,"provider":self.id,"provider_name":self.name,"sources":sources})
            })
            .collect()
    }
}

pub fn configured(config: &Value) -> Result<BTreeMap<String, Provider>, ErrorRecord> {
    let mut result = BTreeMap::new();
    if let Some(value) = config.get("providers") {
        let records = value
            .as_object()
            .ok_or_else(|| error("config_invalid", "providers must be an object"))?;
        if records.len() > 256 {
            return Err(error("config_invalid", "provider count exceeds limit"));
        }
        for (id, value) in records {
            let provider: Provider = serde_json::from_value(value.clone())
                .map_err(|_| error("config_invalid", "invalid provider metadata"))?;
            provider.validate()?;
            if id != &provider.id {
                return Err(error(
                    "config_invalid",
                    "provider id differs from its configuration key",
                ));
            }
            result.insert(id.clone(), provider);
        }
    }
    Ok(result)
}

pub fn launch_metadata(
    config: &Value,
    adapter: Option<super::ReadAdapter>,
    id: &str,
) -> Result<Value, ErrorRecord> {
    let adapter = adapter
        .filter(|adapter| adapter.endpoint_spec().is_some())
        .ok_or_else(|| {
            error(
                "provider_unsupported",
                "runtime has no provider adapter; select a supported runtime",
            )
        })?;
    let provider = configured(config)?
        .remove(id)
        .ok_or_else(|| error("provider_not_found", "provider metadata is not configured"))?;
    require_support(adapter, &provider)?;
    serde_json::to_value(provider).map_err(|_| error("internal", "provider serialization failed"))
}

#[cfg(test)]
mod tests;

use crate::{config::document::Document, paths::Paths, storage};
use airship_protocol::ipc::SecretInput;
use rusqlite::{Connection, OptionalExtension, params};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS provider_models(id TEXT PRIMARY KEY,endpoint TEXT NOT NULL,models TEXT NOT NULL,fetched_at INTEGER NOT NULL);CREATE TABLE IF NOT EXISTS provider_launches(unit TEXT NOT NULL,launch TEXT NOT NULL,step TEXT NOT NULL,execution TEXT NOT NULL,provider TEXT NOT NULL,argv TEXT NOT NULL,metadata TEXT NOT NULL,claimed_by TEXT,PRIMARY KEY(unit,launch,step,execution));";

pub enum Request {
    Prepare(String),
    InUse(String),
    RecordLaunch {
        unit: String,
        launch: String,
        step: Option<String>,
        execution: String,
        binding: Binding,
    },
    Execution {
        authorization: crate::operations::Authorization,
        unit: String,
        launch: String,
        step: Option<String>,
        peer: crate::host::process::ProcessIdentity,
        provider: String,
        argv: Vec<String>,
    },
    Cached {
        id: String,
        endpoint: String,
    },
    CachedRoster(Vec<(String, String)>),
    Save {
        id: String,
        endpoint: String,
        models: Vec<String>,
    },
}
pub enum Reply {
    Prepared(Probe),
    InUse(bool),
    Execution(ExecutionPermit),
    Cached(Vec<String>),
    CachedRoster(BTreeMap<String, Vec<String>>),
    Saved,
}

pub struct Probe {
    provider: Provider,
    key: SecretInput,
}

impl std::fmt::Debug for Probe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ProviderProbe([redacted])")
    }
}

#[derive(Debug, PartialEq)]
struct Endpoint {
    tls: bool,
    host: String,
    authority: String,
    port: u16,
    path: String,
}
pub(crate) fn bytes(request: &Request) -> storage::Result<usize> {
    let bytes = match request {
        Request::RecordLaunch {
            unit,
            launch,
            step,
            execution,
            binding,
        } => {
            unit.len()
                + launch.len()
                + step.as_ref().map_or(0, String::len)
                + execution.len()
                + serde_json::to_vec(binding)?.len()
        }
        Request::Execution {
            unit,
            launch,
            step,
            provider,
            argv,
            ..
        } => {
            unit.len()
                + launch.len()
                + step.as_ref().map_or(0, String::len)
                + provider.len()
                + serde_json::to_vec(argv)?.len()
                + 4096
        }
        Request::Prepare(id) | Request::InUse(id) => id.len(),
        Request::Cached { id, endpoint } => id.len() + endpoint.len(),
        Request::CachedRoster(providers) => {
            if providers.len() > 256 {
                return Err(storage::Error::InvalidRequest("provider_models"));
            }
            providers
                .iter()
                .map(|(id, endpoint)| id.len() + endpoint.len())
                .sum()
        }
        Request::Save {
            id,
            endpoint,
            models,
        } => id.len() + endpoint.len() + serde_json::to_vec(models)?.len(),
    };
    if bytes > RESPONSE_LIMIT {
        return Err(storage::Error::InvalidRequest("provider_models"));
    }
    Ok(bytes)
}

pub(crate) fn apply(
    connection: &Connection,
    paths: &Paths,
    request: Request,
    now: u64,
) -> storage::Result<Result<Reply, ErrorRecord>> {
    bytes(&request)?;
    if let Request::InUse(id) = &request {
        if !valid_id(id) {
            return Err(storage::Error::InvalidRequest("provider_id"));
        }
        return Ok(Ok(Reply::InUse(in_use(connection, id)?)));
    }
    if matches!(
        &request,
        Request::RecordLaunch { .. } | Request::Execution { .. }
    ) {
        return execution_request(connection, paths, request, now);
    }
    if let Request::CachedRoster(providers) = request {
        let mut remaining = 4096;
        let mut roster = BTreeMap::new();
        for (id, endpoint) in providers {
            let mut models = cached_models(connection, &id, &endpoint).unwrap_or_default();
            models.sort_unstable();
            models.dedup();
            models.truncate(remaining);
            remaining -= models.len();
            if !models.is_empty() {
                roster.insert(id, models);
            }
            if remaining == 0 {
                break;
            }
        }
        return Ok(Ok(Reply::CachedRoster(roster)));
    }
    let id = match &request {
        Request::Prepare(id) | Request::Cached { id, .. } | Request::Save { id, .. } => id,
        _ => return Err(storage::Error::InvalidRequest("provider_execution")),
    };
    let document = match Document::load(paths.home()) {
        Ok(document) => document,
        Err(error) => return Ok(Err(error)),
    };
    let host: String = connection.query_row(
        "SELECT host_identity FROM meta WHERE singleton=1",
        [],
        |row| row.get(0),
    )?;
    let config = match document.resolved(Some(&host), "", paths.home()) {
        Ok(config) => config,
        Err(error) => return Ok(Err(error)),
    };
    let mut records = match configured(&config) {
        Ok(records) => records,
        Err(error) => return Ok(Err(error)),
    };
    let Some(provider) = records.remove(id) else {
        return Ok(Err(error(
            "provider_not_found",
            "provider metadata is not configured",
        )));
    };
    match request {
        Request::Prepare(_) => {
            let key = match crate::secrets::credential(paths, &provider.id) {
                Ok(Some(key)) => key,
                Ok(None) => {
                    return Ok(Err(error(
                        "provider_key_missing",
                        "provider key is missing on this host",
                    )));
                }
                Err(_) => {
                    return Ok(Err(error(
                        "provider_secret_unavailable",
                        "provider credential store is unavailable",
                    )));
                }
            };
            Ok(Ok(Reply::Prepared(Probe { provider, key })))
        }
        Request::Cached { id, endpoint } => {
            if endpoint != provider.base_url {
                return Ok(Ok(Reply::Cached(Vec::new())));
            }
            Ok(Ok(Reply::Cached(cached_models(
                connection, &id, &endpoint,
            )?)))
        }
        Request::Save {
            id,
            endpoint,
            models,
        } => {
            if endpoint != provider.base_url {
                return Err(storage::Error::RevisionChanged);
            }
            if models.len() > 4096
                || models
                    .iter()
                    .any(|id| id.is_empty() || id.len() > 256 || id.chars().any(char::is_control))
            {
                return Err(storage::Error::InvalidRequest("provider_models"));
            }
            connection.execute("INSERT INTO provider_models VALUES(?1,?2,?3,?4) ON CONFLICT(id) DO UPDATE SET endpoint=excluded.endpoint,models=excluded.models,fetched_at=excluded.fetched_at", params![id,endpoint,serde_json::to_string(&models)?,storage::db(now)?])?;
            Ok(Ok(Reply::Saved))
        }
        _ => Err(storage::Error::InvalidRequest("provider_execution")),
    }
}

pub(crate) fn in_use(connection: &Connection, id: &str) -> storage::Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM units WHERE closed IS NULL AND (json_extract(spec,'$.launch.provider.id')=?1 OR json_extract(spec,'$.launch.provider')=?1))
            OR EXISTS(SELECT 1 FROM runner_steps AS steps JOIN units ON units.id=steps.unit WHERE units.closed IS NULL AND steps.unfinished=1 AND json_extract(steps.payload,'$.provider')=?1 AND steps.revision=(SELECT max(revision) FROM runner_steps WHERE unit=steps.unit AND key=steps.key))
            OR EXISTS(SELECT 1 FROM runtime_pending_policy AS policy JOIN units ON units.id=policy.unit WHERE units.closed IS NULL AND json_extract(policy.payload,'$.applied')=0 AND json_extract(policy.payload,'$.failure') IS NULL AND json_extract(policy.payload,'$.spec.launch.provider.id')=?1)",
        [id],
        |row| row.get(0),
    )?)
}

fn cached_models(
    connection: &Connection,
    id: &str,
    endpoint: &str,
) -> storage::Result<Vec<String>> {
    let models: Option<String> = connection
        .query_row(
            "SELECT models FROM provider_models WHERE id=?1 AND endpoint=?2",
            params![id, endpoint],
            |row| row.get(0),
        )
        .optional()?;
    Ok(models
        .map(|models| serde_json::from_str(&models))
        .transpose()?
        .unwrap_or_default())
}

#[cfg(test)]
mod probe_tests;

#[cfg(test)]
mod execution_tests;

#[cfg(test)]
mod permit_tests;
