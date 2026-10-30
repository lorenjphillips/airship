mod hooks;
mod launch;
pub mod screen;
pub mod session;
pub mod transcript;
pub mod usage;

pub use hooks::{hook_response, hook_settings, normalize_hook, statusline_settings};
pub use launch::{Capabilities, Claude, EffortSource};

use serde_json::Value;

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
