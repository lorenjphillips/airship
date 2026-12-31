pub(crate) const ENDPOINT: super::providers::EndpointSpec = super::providers::EndpointSpec {
    wire_api: "responses",
    base_url: super::providers::BaseUrlBinding::Argv(|provider| {
        format!(
            "model_providers.airship_{}.base_url={}",
            provider.id.replace('-', "_"),
            serde_json::json!(provider.base_url)
        )
    }),
    key_env: "AIRSHIP_PROVIDER_KEY",
    blank_env: &[],
    headers_env: None,
    models_path: "/models",
};

pub(crate) mod composer;
pub mod launch;
mod runner;
pub use runner::ServerStream;
pub mod screen;
pub mod session;
pub mod transcript;
pub mod usage;

use crate::runtimes::{AdapterError, ExecEvent, LaunchPlan, LaunchSpec, Runtime};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Capabilities {
    #[serde(default)]
    pub approve_for_me: bool,
    #[serde(default)]
    pub trust_override: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum EffortSource {
    #[default]
    Explicit,
    Derived,
}

#[derive(Clone, Debug, Default)]
pub struct Codex {
    pub capabilities: Capabilities,
    pub efforts: Vec<String>,
    pub effort_source: EffortSource,
    pub context: launch::Context,
}

impl Runtime for Codex {
    fn move_trust_dialog(&self) -> bool {
        true
    }

    fn trusts_at_launch(&self) -> bool {
        self.capabilities.trust_override
    }

    fn launch(&self, spec: &LaunchSpec) -> Result<LaunchPlan, AdapterError> {
        self.plan(spec, false)
    }

    fn resume(&self, spec: &LaunchSpec) -> Result<LaunchPlan, AdapterError> {
        if !spec.resume_id.as_deref().is_some_and(session::valid_id) {
            return Err(error(
                "invalid_value",
                "resume requires an exact session id",
            ));
        }
        self.plan(spec, true)
    }

    fn parse_exec_line(&self, line: &str) -> Option<ExecEvent> {
        let value: Value = serde_json::from_str(line).ok()?;
        let kind = value.get("type")?.as_str()?;
        let payload = &value["payload"];
        let sid = value["thread_id"].as_str().or(value["session_id"].as_str());
        let event = |kind: &str, text: String, tokens| ExecEvent {
            session_id: sid.map(String::from),
            kind: kind.into(),
            text,
            tokens,
            outcome: None,
        };
        if ["thread.started", "session", "session_meta"].contains(&kind) {
            return Some(ExecEvent {
                session_id: sid.or(payload["id"].as_str()).map(String::from),
                ..event("session", String::new(), None)
            });
        }
        if kind == "item.denied" {
            let denial = serde_json::json!({
                "status": "denied",
                "method": value["method"].as_str(),
                "command": value["command"].as_str(),
            });
            return Some(event("denied", denial.to_string(), None));
        }
        let item = &value["item"];
        let mut message = item["text"]
            .as_str()
            .or(value["message"].as_str())
            .or(payload["message"].as_str())
            .unwrap_or_default()
            .to_owned();
        if message.is_empty()
            && ["error", "turn.failed"].contains(&kind)
            && !value["error"].is_null()
        {
            message = display_native(&value["error"]);
        }
        if kind == "item.completed"
            && item["type"] == "command_execution"
            && item["exit_code"].is_null()
            && denied_status(&item["status"])
        {
            let denial = serde_json::json!({
                "status": "denied",
                "command": item["command"].as_str(),
            });
            return Some(event("denied", denial.to_string(), None));
        }
        if kind == "token_count" || payload["type"] == "token_count" {
            return Some(event(
                "tokens",
                String::new(),
                payload["info"]["last_token_usage"]["input_tokens"]
                    .as_u64()
                    .or(value["info"]["last_token_usage"]["input_tokens"].as_u64()),
            ));
        }
        if ["turn.completed", "turn.failed", "error"].contains(&kind) {
            return Some(event(
                if kind == "turn.completed" {
                    "done"
                } else {
                    "error"
                },
                message,
                value["usage"]["input_tokens"].as_u64(),
            ));
        }
        if ["item.completed", "item.started", "item.updated"].contains(&kind) {
            return Some(event(
                if item["type"] == "agent_message" {
                    "message"
                } else {
                    "tool"
                },
                message,
                None,
            ));
        }
        None
    }
}

pub fn valid_turn_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

pub fn denied_status(status: &Value) -> bool {
    matches!(
        status.as_str(),
        Some("declined" | "denied" | "rejected" | "blocked" | "not_executed")
    )
}

fn error(code: &str, message: impl Into<String>) -> AdapterError {
    AdapterError {
        code: code.into(),
        message: message.into(),
    }
}

fn display_native(value: &Value) -> String {
    match value {
        Value::String(s) => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!(
                    "{}: {}",
                    display_native(&Value::String(k.clone())),
                    display_native(v)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(display_native)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        _ => value.to_string(),
    }
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .filter(|x| x.is_string() || x.is_object())
            .map(text)
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(m) => m
            .get("text")
            .or_else(|| m.get("content"))
            .map(text)
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn digest(input: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(input.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct RolloutState {
    pub session_id: Option<String>,
    pub turn_active: Option<bool>,
    pub started: Option<f64>,
    pub completed: Option<i64>,
    pub ctx_tokens: Option<u64>,
    pub last_message: String,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub window: Option<u64>,
}

fn timestamp(value: &Value) -> f64 {
    timestamp_opt(value).unwrap_or_default()
}

fn timestamp_opt(value: &Value) -> Option<f64> {
    if let Some(n) = value.as_f64() {
        return n.is_finite().then_some(n);
    }
    let s = value.as_str()?;
    if s.get(4..5)? != "-"
        || s.get(7..8)? != "-"
        || !["T", "t"].contains(&s.get(10..11)?)
        || s.get(13..14)? != ":"
        || s.get(16..17)? != ":"
    {
        return None;
    }
    let year: i64 = s.get(..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let tail = s.get(17..)?;
    let zone = tail.find(['Z', 'z', '+', '-'])?;
    let second: f64 = tail.get(..zone)?.parse().ok()?;
    let offset = match tail.get(zone..)? {
        "Z" | "z" => 0,
        zone if zone.len() == 6 && zone.get(3..4)? == ":" => {
            let h: i64 = zone.get(1..3)?.parse().ok()?;
            let m: i64 = zone.get(4..6)?.parse().ok()?;
            if h > 23 || m > 59 {
                return None;
            }
            (h * 3600 + m * 60) * if zone.starts_with('-') { -1 } else { 1 }
        }
        _ => return None,
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    if !(1..=days_in_month).contains(&day)
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0.0..60.0).contains(&second)
    {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let days =
        era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + (153 * m + 2) / 5 + day - 1 - 719468;
    Some((days * 86400 + hour * 3600 + minute * 60 - offset) as f64 + second)
}

impl super::RuntimeRead for Codex {
    fn capabilities(&self) -> std::collections::BTreeSet<String> {
        [
            ("approve_for_me", self.capabilities.approve_for_me),
            ("trust_override", self.capabilities.trust_override),
        ]
        .into_iter()
        .filter(|(_, supported)| *supported)
        .map(|(name, _)| name.to_owned())
        .collect()
    }
    fn read_adapter(&self) -> super::ReadAdapter {
        super::ReadAdapter::Codex
    }
}
