pub mod claude;
pub mod codex;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LaunchSpec {
    pub unit: String,
    pub cwd: String,
    pub unit_dir: String,
    pub mode: String,
    pub model: Option<String>,
    #[serde(default)]
    pub provider: Option<Value>,
    pub effort: Option<String>,
    pub permission: String,
    pub allow: Vec<String>,
    pub brief: Option<String>,
    pub prompt: Option<String>,
    pub session_id: Option<String>,
    pub resume_id: Option<String>,
    pub skills_dir: Option<String>,
    pub extra_dirs: Vec<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LaunchPlan {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub files: BTreeMap<String, String>,
    pub stdin: Option<String>,
    pub session_id: Option<String>,
    pub notes: Vec<String>,
    pub secret_env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AdapterError {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for AdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AdapterError {}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Blocked {
    pub kind: String,
    pub text: String,
    pub options: Vec<String>,
    pub fingerprint: String,
    pub since: i64,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Observation {
    pub activity: String,
    pub reason: String,
    pub since: Option<i64>,
    pub blocked: Option<Blocked>,
    pub draft: String,
    pub turn_active: Option<bool>,
    pub session_id: Option<String>,
    pub transcript: Option<String>,
    pub ctx_tokens: Option<u64>,
    pub last_message: String,
    pub model_seen: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ExecEvent {
    pub session_id: Option<String>,
    pub kind: String,
    pub text: String,
    pub tokens: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TranscriptEvent {
    pub id: String,
    pub ts: f64,
    pub kind: String,
    pub text: String,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<Value>,
}

pub trait Runtime {
    fn launch(&self, spec: &LaunchSpec) -> Result<LaunchPlan, AdapterError>;
    fn resume(&self, spec: &LaunchSpec) -> Result<LaunchPlan, AdapterError>;
    fn parse_exec_line(&self, line: &str) -> Option<ExecEvent>;
}
