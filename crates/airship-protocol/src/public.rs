use crate::{
    SCHEMA,
    errors::{ExitKind, kind_for_code},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FolderEntry {
    pub name: String,
    pub path: String,
    pub repository: bool,
    pub symlink: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FolderPage {
    pub host: String,
    pub home: String,
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<FolderEntry>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ErrorRecord {
    pub kind: ExitKind,
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
    pub details: Value,
}

impl ErrorRecord {
    pub fn registered(code: &str, message: impl Into<String>) -> Option<Self> {
        kind_for_code(code).map(|kind| Self {
            kind,
            code: code.into(),
            message: message.into(),
            hint: None,
            details: json!({}),
        })
    }
    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            kind: ExitKind::Usage,
            code: "bad_args".into(),
            message: message.into(),
            hint: None,
            details: json!({}),
        }
    }
    pub fn not_implemented(command: &str) -> Self {
        Self {
            kind: ExitKind::Internal,
            code: "not_implemented".into(),
            message: format!("{command} is not implemented"),
            hint: None,
            details: json!({}),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Warning {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub schema: String,
    pub ok: bool,
    pub command: String,
    pub host: String,
    pub data: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorRecord>,
    pub warnings: Vec<Warning>,
}

impl Envelope {
    pub fn success(command: &str, host: &str, data: Value) -> Self {
        Self {
            schema: SCHEMA.into(),
            ok: true,
            command: command.into(),
            host: host.into(),
            data,
            error: None,
            warnings: Vec::new(),
        }
    }
    pub fn failure(command: &str, host: &str, error: ErrorRecord) -> Self {
        Self {
            error: Some(error),
            ok: false,
            ..Self::success(command, host, Value::Null)
        }
    }
    pub fn exit_code(&self) -> u8 {
        self.error
            .as_ref()
            .map_or(if self.ok { 0 } else { 1 }, |error| error.kind.code())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventLine {
    pub schema: String,
    pub command: String,
    pub host: String,
    pub event: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Caller {
    pub kind: String,
    pub verified: bool,
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    pub source: String,
    pub client: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CallerMay {
    pub ask: bool,
    pub ask_as: bool,
    pub answer: bool,
    pub start: bool,
    pub send: bool,
    #[serde(rename = "move")]
    pub move_unit: bool,
    pub change_permissions: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Whoami {
    pub caller: Caller,
    pub may: CallerMay,
}
