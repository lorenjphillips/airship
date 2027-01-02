pub(crate) const ENDPOINT: super::providers::EndpointSpec = super::providers::EndpointSpec {
    wire_api: "anthropic",
    base_url: super::providers::BaseUrlBinding::Env("ANTHROPIC_BASE_URL"),
    key_env: "ANTHROPIC_AUTH_TOKEN",
    blank_env: &[
        "ANTHROPIC_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
    ],
    headers_env: Some("ANTHROPIC_CUSTOM_HEADERS"),
    models_path: "/v1/models",
};

pub(crate) mod composer;
pub mod exec;
mod hooks;
mod launch;
pub mod live;
pub(super) mod paste;
pub(crate) mod progress;
pub(crate) mod roster;
pub mod screen;
pub mod session;
pub mod transcript;
pub mod usage;

pub use hooks::{hook_response, hook_settings, normalize_hook, statusline_settings};
pub use launch::{Capabilities, Claude, EffortSource};

use serde_json::Value;

pub(crate) fn observer_metadata(record: &Value) -> bool {
    let kind = record["type"].as_str().unwrap_or_default();
    [
        "file-history-snapshot",
        "pr-link",
        "custom-title",
        "ai-title",
        "agent-name",
        "agent-color",
        "attachment",
        "api-request-shape",
        "api-request-blob",
        "api-request",
        "cost-state",
    ]
    .contains(&kind)
        || ![
            "user",
            "assistant",
            "system",
            "summary",
            "error",
            "progress",
            "queue-operation",
            "last-prompt",
        ]
        .contains(&kind)
            && scalar_metadata(record, kind)
}

fn scalar_metadata(record: &Value, kind: &str) -> bool {
    !kind.is_empty()
        && !kind
            .to_ascii_lowercase()
            .split(|character: char| !character.is_ascii_alphanumeric())
            .any(|part| matches!(part, "user" | "input" | "message" | "prompt" | "submit"))
        && record.as_object().is_some_and(|fields| {
            fields.iter().all(|(key, value)| {
                !value.is_object()
                    && !value.is_array()
                    && !matches!(
                        key.as_str(),
                        "message"
                            | "messages"
                            | "content"
                            | "text"
                            | "prompt"
                            | "body"
                            | "input"
                            | "payload"
                            | "role"
                            | "uuid"
                            | "parentUuid"
                            | "promptId"
                            | "turnOrigin"
                            | "turnPosition"
                            | "turn_id"
                            | "input_id"
                            | "event_id"
                    )
            })
        })
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(values) => values.iter().map(text).collect::<Vec<_>>().join("\n"),
        Value::Object(values) => text(
            values
                .get("text")
                .or_else(|| values.get("content"))
                .unwrap_or(&Value::Null),
        ),
        _ => String::new(),
    }
}

fn error(code: &str, message: impl Into<String>) -> super::AdapterError {
    super::AdapterError {
        code: code.into(),
        message: message.into(),
    }
}

fn shell_word(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
    {
        word.into()
    } else {
        format!("'{}'", word.replace('\'', "'\"'\"'"))
    }
}

fn shell_join(words: &[String]) -> String {
    words
        .iter()
        .map(|s| shell_word(s))
        .collect::<Vec<_>>()
        .join(" ")
}

fn json_spaced(value: &Value) -> String {
    match value {
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{}: {}", Value::String(k.clone()), json_spaced(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(json_spaced)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        _ => value.to_string(),
    }
}

impl super::RuntimeRead for Claude {
    fn title_command(&self) -> Option<Vec<String>> {
        super::ReadAdapter::Claude.title_command()
    }
    fn capabilities(&self) -> std::collections::BTreeSet<String> {
        [
            ("permission_modes", self.capabilities.permission_modes),
            ("permission_prompts", self.capabilities.permission_prompts),
        ]
        .into_iter()
        .filter(|(_, supported)| *supported)
        .map(|(name, _)| name.to_owned())
        .collect()
    }
    fn read_adapter(&self) -> super::ReadAdapter {
        super::ReadAdapter::Claude
    }
}
