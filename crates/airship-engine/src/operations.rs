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
    Operator,
    External,
    Unit(String),
}

impl Authorization {
    pub(crate) fn may_inspect(&self, principal: &str) -> bool {
        match &self.inspect {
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
}

pub(crate) fn random_hex(bytes: usize) -> Result<String> {
    let mut buffer = vec![0; bytes];
    getrandom::fill(&mut buffer).map_err(|_| Error::Random)?;
    Ok(buffer.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(crate) fn hash(payload: &[u8]) -> String {
    Sha256::digest(payload)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
