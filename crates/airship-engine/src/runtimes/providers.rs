use crate::{config::document::error, secrets::valid_id};
use airship_protocol::public::ErrorRecord;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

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
            || !matches!(self.wire_api.as_str(), "responses" | "chat")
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
        self.models
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|id| json!({"id":id,"provider":self.id,"sources":["manual"]}))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_secret_metadata_and_preserves_manual_models()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut provider = Provider {
            id: "example".into(),
            name: "Example".into(),
            base_url: "https://example.invalid/v1".into(),
            wire_api: default_wire(),
            headers: BTreeMap::new(),
            models: vec!["synthetic-model".into(), "synthetic-model".into()],
        };
        provider.validate().map_err(|error| error.message)?;
        assert_eq!(provider.model_rows().len(), 1);
        for url in [
            "https://user:password@example.invalid",
            "https://example.invalid?key=value",
            "https://example.invalid/#fragment",
            "https://example.invalid\\@other.invalid",
            "file:///tmp/provider",
        ] {
            let mut invalid = provider.clone();
            invalid.base_url = url.into();
            assert!(invalid.validate().is_err());
        }
        for header in [
            "Authorization",
            "X-Api-Key",
            "Cookie",
            "Proxy-Authorization",
            "X-Auth-Token",
            "Host",
        ] {
            provider.headers.insert(header.into(), "synthetic".into());
            assert!(provider.validate().is_err());
            provider.headers.clear();
        }
        assert!(configured(&json!({"providers":{"example":{"id":"example","name":"Example","base_url":"https://example.invalid","key":"forbidden"}}})).is_err());
        Ok(())
    }
}
