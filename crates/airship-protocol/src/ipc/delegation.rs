use super::{Invocation, Message, Protocol, RequestKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostHome {
    pub host: String,
    pub home: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub identity: HostHome,
    pub generation: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelBinding {
    pub origin: Endpoint,
    pub destination: Endpoint,
    pub connection_id: String,
    pub minor: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "platform", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProcessStart {
    Linux { ticks: u64 },
    Macos { seconds: u64, microseconds: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DelegatedPrincipal {
    DoctorProbe {
        origin_host: String,
        requester: HostHome,
    },
    MoveJob {
        origin_host: String,
        scope: MoveJobScope,
    },
    Helper {
        origin_host: String,
        job_id: String,
        framework_label: String,
        served_unit: Option<DelegatedServedUnit>,
        allowed: BTreeSet<String>,
    },
    Unit {
        origin_host: String,
        unit_id: String,
        launch_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        served_unit: Option<DelegatedServedUnit>,
    },
    External {
        origin_host: String,
        boot_id: String,
        pid: u32,
        uid: u32,
        start: ProcessStart,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveJobScope {
    pub move_id: String,
    pub unit: String,
    pub source: String,
    pub destination: String,
    pub source_generation: String,
    pub destination_generation: String,
    pub driver_epoch: u64,
    pub phase_epoch: u64,
    pub role: String,
    pub manifest_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegatedServedUnit {
    pub origin_host: String,
    pub unit_id: String,
    pub launch_id: String,
    pub parent: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegatedRestrictions {
    pub capabilities: Option<BTreeSet<String>>,
    pub oneshot: bool,
    pub read_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallerBinding {
    pub principal: DelegatedPrincipal,
    pub restrictions: DelegatedRestrictions,
    pub evidence_digest: String,
    pub policy_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetScope {
    pub host: String,
    pub unit: Option<String>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegatedRequest {
    pub binding: ChannelBinding,
    #[serde(with = "super::records::sequence")]
    pub sequence: u64,
    pub scope: TargetScope,
    pub remaining_ms: u64,
    pub hop_count: u8,
    pub caller: CallerBinding,
    pub request_key: RequestKey,
    pub invocation: Invocation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub request_hash: String,
}

impl std::fmt::Debug for DelegatedRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DelegatedRequest")
            .field("binding", &self.binding)
            .field("sequence", &self.sequence)
            .field("scope", &self.scope)
            .field("remaining_ms", &self.remaining_ms)
            .field("hop_count", &self.hop_count)
            .field("caller", &self.caller)
            .field("request_key", &self.request_key)
            .field("invocation", &self.invocation)
            .field("body", &self.body.as_ref().map(|_| "[redacted]"))
            .field("request_hash", &self.request_hash)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelPurpose {
    Direct,
    Control,
    Bulk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelSession {
    pub id: [u8; 16],
    pub purpose: ChannelPurpose,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChannelMessage {
    ChannelReady,
    ChannelCapacity,
    Ping,
    Pong,
    UploadRequest {
        request: Box<DelegatedRequest>,
        content: super::bulk::Content,
    },
    UploadReady {
        sequence: String,
    },

    Bulk {
        frame: super::bulk::Frame,
    },
    ChannelHello {
        binding: ChannelBinding,
        supported_minor: Vec<u32>,
        capabilities: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<ChannelSession>,
    },
    DelegatedRequest {
        request: Box<DelegatedRequest>,
    },
    DelegatedReply {
        sequence: String,
        response: Box<Message>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChannelRecord {
    pub protocol: Protocol,
    #[serde(flatten)]
    pub message: ChannelMessage,
}

impl ChannelRecord {
    pub fn new(message: ChannelMessage) -> Self {
        Self {
            protocol: Protocol::V1,
            message,
        }
    }
}
