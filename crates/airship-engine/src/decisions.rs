use crate::operations::{Authorization, RequestKey};
use crate::storage::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug)]
pub struct DecisionLimits {
    pub max_open: u32,
    pub max_open_external: u32,
}

impl Default for DecisionLimits {
    fn default() -> Self {
        Self {
            max_open: 5,
            max_open_external: 20,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Asker {
    Unit {
        unit: String,
    },
    External {
        label: String,
        caller_host: String,
        via_unit: Option<String>,
    },
    Core,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionInput {
    pub asker: Asker,
    pub question: String,
    pub recommendation: String,
    pub options: Vec<String>,
    pub context: String,
}

impl DecisionInput {
    pub(crate) fn validate(&self) -> Result<()> {
        for (field, text, limit) in [
            ("question", &self.question, 200),
            ("recommendation", &self.recommendation, 600),
            ("context", &self.context, 400),
        ] {
            if text.chars().count() > limit {
                return Err(Error::FieldTooLong(field));
            }
            if field != "context" && text.trim().is_empty() {
                return Err(Error::InvalidRequest(field));
            }
        }
        if self.options.len() > 6 || self.options.iter().any(|value| value.chars().count() > 200) {
            return Err(Error::FieldTooLong("options"));
        }
        if let Asker::External { label, .. } = &self.asker
            && (label.is_empty()
                || label.len() > 32
                || !label.as_bytes()[0].is_ascii_lowercase()
                    && !label.as_bytes()[0].is_ascii_digit()
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)))
        {
            return Err(Error::InvalidRequest("label"));
        }
        for text in std::iter::once(&self.question)
            .chain(std::iter::once(&self.recommendation))
            .chain(std::iter::once(&self.context))
            .chain(self.options.iter())
        {
            if text.match_indices('[').any(|(index, _)| {
                let tail = text[index + 1..].trim_start();
                tail.get(..6)
                    .is_some_and(|word| word.eq_ignore_ascii_case("answer"))
                    && tail[6..]
                        .chars()
                        .next()
                        .is_none_or(|next| !next.is_alphanumeric() && next != '_')
            }) {
                return Err(Error::AnswerForgery);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct CreateDecision {
    pub authorization: Authorization,
    pub generation: String,
    pub key: RequestKey,
    pub expected_policy_revision: u64,
    pub input: DecisionInput,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub id: String,
    pub host: String,
    pub input: DecisionInput,
    pub status: String,
    pub revision: u64,
    pub created_at: u64,
    pub updated_at: u64,
    pub answer: Option<String>,
    pub answered_at: Option<u64>,
    pub answered_by: Option<String>,
    pub delivery: String,
    pub delivered: bool,
    pub delivered_at: Option<u64>,
    pub delivered_via: Option<String>,
    pub moving_from_status: Option<String>,
    pub moving_to: Option<String>,
}
