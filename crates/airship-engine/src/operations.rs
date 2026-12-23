use crate::storage::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestKey {
    pub random: String,
    pub issued_at: u64,
}

impl RequestKey {
    pub fn generate(issued_at: u64) -> Result<Self> {
        Ok(Self {
            random: random_hex(16)?,
            issued_at,
        })
    }

    pub(crate) fn validate(&self, now: u64) -> Result<()> {
        if self.random.len() != 32
            || !self
                .random
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::InvalidRequest("request_key"));
        }
        if self.issued_at.saturating_add(86400) < now || self.issued_at > now.saturating_add(300) {
            return Err(Error::IdempotencyConflict("key_expired"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Authorization {
    pub(crate) principal_key: String,
    pub(crate) asker_key: String,
    pub(crate) policy_revision: u64,
    pub(crate) inspect: InspectionScope,
}

#[derive(Clone, Debug)]
pub enum InspectionScope {
    Unverified,
    Operator,
    External,
    Unit(String),
}

impl Authorization {
    pub(crate) fn may_inspect(&self, principal: &str) -> bool {
        match &self.inspect {
            InspectionScope::Unverified => false,
            InspectionScope::Operator => true,
            InspectionScope::External => principal.starts_with("external:"),
            InspectionScope::Unit(unit) => principal.starts_with(&format!("unit:{unit}:")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    pub id: String,
    pub principal_key: String,
    pub phase: String,
    pub outcome: String,
    pub revision: u64,
    pub result: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    pub policy_revision: u64,
}

pub fn random_hex(bytes: usize) -> Result<String> {
    let mut buffer = vec![0; bytes];
    getrandom::fill(&mut buffer).map_err(|_| Error::Random)?;
    Ok(buffer.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub const OPERATION_LIMIT: usize = 1024 * 1024;

pub fn operation_payload(
    command: &str,
    payload: &serde_json::Value,
    issued_at: u64,
) -> Result<Vec<u8>> {
    let encoded = serde_json::to_vec(&(command, payload, issued_at))?;
    if encoded.len() > OPERATION_LIMIT {
        return Err(Error::InvalidRequest("operation_size"));
    }
    Ok(encoded)
}

pub fn hash(payload: &[u8]) -> String {
    Sha256::digest(payload)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Authorization {
    pub fn for_caller(
        caller: &crate::identity::VerifiedCaller,
        operator: bool,
        label: Option<&str>,
    ) -> Result<Self> {
        use crate::identity::Principal;
        caller.require_verified().map_err(|_| Error::Refused)?;
        let (principal_key, inspect, asker_key) = match caller.principal() {
            Principal::Helper { job_id } if !operator => {
                let scope = caller.callback_scope().ok_or(Error::Refused)?;
                let asker = scope
                    .served
                    .as_ref()
                    .map(|served| format!("unit:{}", served.unit_id))
                    .unwrap_or_else(|| format!("label:{}", scope.framework_label));
                (
                    format!("helper:{job_id}"),
                    InspectionScope::Unverified,
                    asker,
                )
            }
            Principal::Unit {
                unit_id, launch_id, ..
            } if !operator => (
                format!("unit:{unit_id}:{launch_id}"),
                InspectionScope::Unit(unit_id.clone()),
                format!("unit:{unit_id}"),
            ),
            Principal::External {
                origin_host,
                process,
            } => (
                {
                    let start = match process.start {
                        crate::identity::NativeStartIdentity::LinuxTicks(ticks) => {
                            format!("ticks:{ticks}")
                        }
                        crate::identity::NativeStartIdentity::MacOs {
                            seconds,
                            microseconds,
                        } => format!("time:{seconds}:{microseconds}"),
                    };
                    format!(
                        "external:{origin_host}:{}:{}:{start}",
                        process.boot_id, process.pid
                    )
                },
                if operator {
                    InspectionScope::Operator
                } else {
                    InspectionScope::External
                },
                format!("label:{}", label.unwrap_or("external")),
            ),
            _ => return Err(Error::Refused),
        };
        Ok(Self {
            principal_key,
            asker_key,
            policy_revision: 0,
            inspect,
        })
    }
}

impl Authorization {
    pub fn public_view(caller: &crate::identity::VerifiedCaller) -> Self {
        Self::for_caller(caller, false, None).unwrap_or_else(|_| Self {
            principal_key: "unverified".into(),
            asker_key: String::new(),
            policy_revision: 0,
            inspect: InspectionScope::Unverified,
        })
    }
}

pub fn authorize_callback<'a>(
    caller: &'a crate::identity::VerifiedCaller,
    invocation: &airship_protocol::ipc::Invocation,
    target_unit: Option<&str>,
) -> Result<&'a crate::identity::CallbackScope> {
    use airship_protocol::CommandId;
    caller.require_verified().map_err(|_| Error::Refused)?;
    let scope = caller.callback_scope().ok_or(Error::Refused)?;
    if let crate::identity::VerificationEvidence::Delegated(evidence) =
        caller.verification_evidence()
        && !evidence.allows_callback(invocation.command)
    {
        return Err(Error::Refused);
    }
    let spec = airship_protocol::catalog::COMMANDS
        .iter()
        .find(|spec| spec.id == invocation.command)
        .ok_or(Error::Refused)?;
    if spec.operator_only
        || invocation.arguments.get("operator") == Some(&serde_json::Value::Bool(true))
        || spec.args.iter().any(|arg| {
            invocation.arguments.get(arg.name).is_some_and(|value| {
                (arg.operator_only && value != &serde_json::Value::Bool(false))
                    || value
                        .as_str()
                        .is_some_and(|value| arg.operator_only_values.contains(&value))
            })
        })
    {
        return Err(Error::Refused);
    }
    match invocation.command {
        CommandId::Status
        | CommandId::Ls
        | CommandId::Show
        | CommandId::Whoami
        | CommandId::Guide
        | CommandId::Transcript
        | CommandId::DecisionsLs
        | CommandId::DecisionsGet => {}
        CommandId::Ask => {
            let restrictions = caller.restrictions();
            if restrictions.oneshot
                || restrictions.read_only
                || restrictions.capabilities.as_ref().is_some_and(|caps| {
                    !caps.contains("ask") || (scope.served.is_some() && !caps.contains("inbox"))
                })
                || invocation
                    .arguments
                    .get("as_")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|label| !label.is_empty())
            {
                return Err(Error::Refused);
            }
        }
        CommandId::Send => {
            if invocation.arguments.get("queue") != Some(&serde_json::Value::Bool(true))
                || caller.restrictions().read_only
                || scope
                    .served
                    .as_ref()
                    .is_none_or(|served| Some(served.unit_id.as_str()) != target_unit)
            {
                return Err(Error::Refused);
            }
        }
        _ => return Err(Error::Refused),
    }
    Ok(scope)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerStep {
    pub unit_id: String,
    pub launch_id: String,
    pub key: String,
    pub session_id: String,
    pub unfinished: bool,
    pub provider: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunnerRoute<'a> {
    Exec { key: &'a str },
    Rehydrate,
    Finish { key: &'a str },
    Dependency { key: &'a str },
    ProviderStep { key: &'a str, provider: &'a str },
}

pub fn authorize_runner<'a>(
    caller: &crate::identity::VerifiedCaller,
    current: &'a RunnerStep,
    target_unit: &str,
    route: RunnerRoute<'_>,
) -> Result<&'a RunnerStep> {
    use crate::identity::Principal;
    if !matches!(caller.principal(), Principal::Unit { unit_id, launch_id, .. }
        if unit_id == &current.unit_id && launch_id == &current.launch_id)
        || target_unit != current.unit_id
        || !current.unfinished
        || current.key.is_empty()
        || caller.restrictions().read_only
    {
        return Err(Error::Refused);
    }
    let key = match route {
        RunnerRoute::Exec { key }
        | RunnerRoute::Finish { key }
        | RunnerRoute::Dependency { key } => Some(key),
        RunnerRoute::Rehydrate => None,
        RunnerRoute::ProviderStep { key, provider } => {
            if current.provider.as_deref() != Some(provider) {
                return Err(Error::Refused);
            }
            Some(key)
        }
    };
    if key.is_some_and(|key| key != current.key) {
        return Err(Error::Refused);
    }
    Ok(current)
}

impl Authorization {
    pub fn at_policy(mut self, revision: u64) -> Self {
        self.policy_revision = revision;
        self
    }
    pub fn policy_revision(&self) -> u64 {
        self.policy_revision
    }
}
