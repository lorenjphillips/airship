use crate::{CommandId, public::Envelope};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::{Map, Value};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Protocol {
    #[serde(rename = "airship-service/1")]
    V1,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub protocol: Protocol,
    #[serde(flatten)]
    pub message: Message,
}

impl Record {
    pub fn new(message: Message) -> Self {
        Self {
            protocol: Protocol::V1,
            message,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestKey {
    #[serde(deserialize_with = "read_random", serialize_with = "write_random")]
    pub random: String,
    pub issued_at: u64,
}

fn valid_random(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn read_random<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if valid_random(&value) {
        Ok(value)
    } else {
        Err(de::Error::custom("expected 128-bit lowercase hex"))
    }
}

fn write_random<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    if valid_random(value) {
        serializer.serialize_str(value)
    } else {
        Err(serde::ser::Error::custom("expected 128-bit lowercase hex"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cursor {
    pub generation: String,
    #[serde(with = "sequence")]
    pub seq: u64,
}

pub(super) mod sequence {
    use super::*;

    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&value.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        let value = String::deserialize(deserializer)?;
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(de::Error::custom(
                "expected unsigned decimal sequence string",
            ));
        }
        value.parse().map_err(de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct OperationId(String);

impl OperationId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidOperationId;

impl fmt::Display for InvalidOperationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("expected op- followed by 128-bit lowercase hex")
    }
}

impl std::error::Error for InvalidOperationId {}

impl TryFrom<String> for OperationId {
    type Error = InvalidOperationId;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.strip_prefix("op-") {
            Some(random) if valid_random(random) => Ok(Self(value)),
            _ => Err(InvalidOperationId),
        }
    }
}

impl From<OperationId> for String {
    fn from(value: OperationId) -> Self {
        value.0
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invocation {
    pub command: CommandId,
    pub arguments: Map<String, Value>,
    pub options: Map<String, Value>,
}

pub const MAX_SECRET_INPUT: usize = 8192;

#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SecretInput(String);

impl SecretInput {
    pub fn new(value: String) -> Result<Self, &'static str> {
        if value.is_empty() || value.len() > MAX_SECRET_INPUT || value.chars().any(char::is_control)
        {
            return Err("invalid secret input");
        }
        Ok(Self(value))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretInput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretInput([redacted])")
    }
}

impl<'de> Deserialize<'de> for SecretInput {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Message {
    UploadRequest {
        id: String,
        generation: String,
        request_key: RequestKey,
        destination: String,
        content: super::bulk::Content,
        #[serde(default)]
        dry_run: bool,
    },
    UploadReady {
        id: String,
    },

    Bulk {
        frame: super::bulk::Frame,
    },
    Hello {
        supported_minor: Vec<u32>,
        host_id: String,
        generation: String,
        capabilities: Vec<String>,
        limits: Value,
    },
    Request {
        id: String,
        generation: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_key: Option<RequestKey>,
        timeout_ms: u64,
        invocation: Invocation,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secret_input: Option<SecretInput>,
    },
    ProviderExecution {
        id: String,
        argv: Vec<String>,
        key_env: String,
        env: std::collections::BTreeMap<String, String>,
        secret_input: SecretInput,
    },
    Accepted {
        id: String,
        operation_id: OperationId,
        cursor: Cursor,
    },
    Reply {
        id: String,
        exit: u8,
        envelope: Envelope,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation_id: Option<OperationId>,
    },
    Subscribe {
        id: String,
        view: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<Cursor>,
    },
    SnapshotBegin {
        id: String,
        generation: String,
        watermark: Cursor,
    },
    SnapshotChunk {
        id: String,
        chunk_index: u64,
        data: Value,
    },
    SnapshotEnd {
        id: String,
        watermark: Cursor,
    },
    Event {
        id: String,
        cursor: Cursor,
        entity_kind: String,
        entity_id: String,
        revision: u64,
        #[serde(rename = "type")]
        event_type: String,
        data: Value,
    },
    CaughtUp {
        id: String,
        cursor: Cursor,
    },
    Cancel {
        id: String,
        operation_id: OperationId,
    },
    ResyncRequired {
        id: String,
        reason: String,
        earliest_cursor: Cursor,
    },
}

#[cfg(test)]
mod secret_tests {
    use super::*;

    #[test]
    fn input_is_bounded_and_debug_is_redacted() -> Result<(), Box<dyn std::error::Error>> {
        let secret = SecretInput::new("synthetic-private-value".into())?;
        assert!(!format!("{secret:?}").contains("synthetic-private-value"));
        assert!(SecretInput::new(String::new()).is_err());
        assert!(SecretInput::new("x".repeat(MAX_SECRET_INPUT + 1)).is_err());
        assert!(SecretInput::new("line\nbreak".into()).is_err());
        assert!(
            serde_json::from_str::<SecretInput>(&format!(
                "\"{}\"",
                "x".repeat(MAX_SECRET_INPUT + 1)
            ))
            .is_err()
        );
        Ok(())
    }
}
