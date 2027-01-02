use super::*;

const MAX_FORMER_NAMES: usize = 4;
const FORMER_NAME_SECONDS: u64 = 7 * 24 * 60 * 60;
pub(crate) const MAX_REMOTE_RECEIPTS: usize = 4096;

pub fn valid_completion(id: &str, launch: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.contains(':')
        && launch.len() == 32
        && launch.bytes().all(|c| c.is_ascii_hexdigit())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Cycle {
    pub id: String,
    pub launch: String,
    pub session: Option<String>,
    pub phase: String,
    pub started: u64,
    pub operation: Option<String>,
    pub handoff: String,
    #[serde(default)]
    pub handoff_before: Option<(u64, u64, u64, i64, i64)>,
    pub asks: u64,
    #[serde(default)]
    pub sends: u64,
    #[serde(default)]
    pub sent_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Transition {
    pub unit: String,
    pub launch: String,
    pub expected: Option<String>,
    pub cycle: Option<Cycle>,
    pub cooldown_until: u64,
    pub failure: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub adoption: Option<crate::host::tmux::Adoption>,
    #[serde(default)]
    pub alias_launches: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub former_names: BTreeMap<String, u64>,
    #[serde(default)]
    pub framework_sent_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_launch: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remote_reported: Vec<String>,
    pub disabled: bool,
    pub in_place: bool,
    pub origin: Option<String>,
    pub refresh: Option<Cycle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_failure: Option<String>,
    #[serde(default)]
    pub cooldown_until: u64,
    #[serde(default)]
    pub exited_seen: Option<u64>,
    #[serde(default)]
    pub restart_times: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_restarts: Vec<u64>,
    #[serde(default)]
    pub restart_launch: Option<String>,
    #[serde(default)]
    pub restart_giveup: bool,
}

impl State {
    pub fn has_receipt(&self, lane: &str, launch: &str) -> bool {
        !self.remote_reported.is_empty()
            && self.remote_reported.contains(&format!("{lane}:{launch}"))
    }

    pub fn local_receipts(&self, owner: &str, source: &CompletionUnits) -> Vec<(String, String)> {
        if source.pending.is_empty() {
            return Vec::new();
        }
        let pending: BTreeSet<_> = self
            .remote_reported
            .iter()
            .filter_map(|receipt| receipt.split_once(':'))
            .filter(|(lane, _)| source.pending.contains(*lane))
            .collect();
        if pending.is_empty() {
            return Vec::new();
        }
        source
            .units
            .iter()
            .filter(|lane| {
                lane.spec.parent.as_deref().map(lineage::unit_id) == Some(owner)
                    && pending.contains(&(lane.id.as_str(), lane.launch_id.as_str()))
            })
            .map(|lane| (lane.id.clone(), lane.launch_id.clone()))
            .collect()
    }

    pub(crate) fn merge_receipts(&mut self, incoming: &[String]) {
        let mut seen = BTreeSet::new();
        let mut receipts: Vec<_> = incoming
            .iter()
            .rev()
            .chain(self.remote_reported.iter().rev())
            .filter(|key| seen.insert(key.as_str()))
            .take(MAX_REMOTE_RECEIPTS)
            .cloned()
            .collect();
        receipts.reverse();
        self.remote_reported = receipts;
    }

    pub(super) fn remember_name(&mut self, prior: &str, current: &str, now: u64) {
        self.former_names.insert(prior.into(), now);
        self.former_names.remove(current);
        while self.former_names.len() > MAX_FORMER_NAMES {
            let oldest = self.former_names.iter().min_by_key(|(_, at)| **at);
            let Some(oldest) = oldest.map(|(name, _)| name.clone()) else {
                return;
            };
            self.former_names.remove(&oldest);
        }
    }
    pub fn former_names(&self, now: u64) -> impl Iterator<Item = &str> {
        self.former_names
            .iter()
            .filter(move |(_, at)| now.saturating_sub(**at) <= FORMER_NAME_SECONDS)
            .map(|(name, _)| name.as_str())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Title {
        title: Option<String>,
        fence: crate::titles::Fence,
    },
    Rename {
        name: String,
        spec: Box<Spec>,
    },
    Auto(bool),
    Refresh(Cycle),
    Work(Value),
    Release,
    Forget(String),
}

#[derive(Clone, Debug)]
pub struct Mutation {
    pub authorization: Authorization,
    pub generation: String,
    pub key: RequestKey,
    pub command: String,
    pub payload: Value,
    pub unit: Option<String>,
    pub revision: u64,
    pub action: Action,
    pub dry_run: bool,
}

#[derive(Clone, Debug)]
pub enum Request {
    Titles(crate::titles::Request),
    WorkFailure {
        operation: String,
        error: Value,
    },
    RetireAlias {
        unit: String,
        alias: String,
        launch: String,
    },
    AdoptionComplete {
        operation: String,
        replacement: String,
        result: Value,
    },
    Adopted {
        unit: String,
        launch: String,
        adoption: crate::host::tmux::Adoption,
    },
    CompletionUnits,
    Completions {
        units: Vec<String>,
        forwarded: bool,
    },
    Reported(Vec<(String, String)>),
    Read(String),
    Claim(String),
    ClaimAtPolicy {
        operation: String,
        policy: u64,
    },
    WorkResult {
        operation: String,
        result: Value,
    },
    Submitted(String),
    Refresh(Box<Transition>),
    Health {
        unit: String,
        launch: String,
        revision: u64,
        state: Box<State>,
    },
    Mutate(Box<Mutation>),
    Finish {
        operation: String,
        result: Value,
    },
}

#[derive(Clone, Debug)]
pub enum Reply {
    Titles(Value),
    CompletionUnits(CompletionUnits),
    Completions(BTreeMap<String, Value>),
    State(Box<State>),
    Submitted(Option<String>),
    Work(Value),
    Intent(String),
    Complete { operation: String, result: Value },
    Validated,
}

impl Request {
    pub(in crate::units) fn changes_state(&self) -> bool {
        match self {
            Self::CompletionUnits
            | Self::Read(_)
            | Self::Submitted(_)
            | Self::Completions { .. } => false,
            Self::Titles(
                crate::titles::Request::Read(_)
                | crate::titles::Request::NextBackfill
                | crate::titles::Request::Valid { .. },
            ) => false,
            Self::Titles(_) => true,
            Self::Mutate(mutation) => !mutation.dry_run,
            Self::Reported(_)
            | Self::WorkFailure { .. }
            | Self::RetireAlias { .. }
            | Self::AdoptionComplete { .. }
            | Self::Adopted { .. }
            | Self::Claim(_)
            | Self::ClaimAtPolicy { .. }
            | Self::WorkResult { .. }
            | Self::Refresh(_)
            | Self::Health { .. }
            | Self::Finish { .. } => true,
        }
    }
    #[deny(clippy::wildcard_enum_match_arm)]
    pub(in crate::units) fn changes_completions(&self) -> bool {
        match self {
            Self::Titles(_)
            | Self::RetireAlias { .. }
            | Self::Reported(_)
            | Self::Health { .. }
            | Self::CompletionUnits
            | Self::Completions { .. }
            | Self::Read(_)
            | Self::Submitted(_) => false,
            Self::WorkFailure { .. }
            | Self::AdoptionComplete { .. }
            | Self::Adopted { .. }
            | Self::Claim(_)
            | Self::ClaimAtPolicy { .. }
            | Self::WorkResult { .. }
            | Self::Refresh(_)
            | Self::Mutate(_)
            | Self::Finish { .. } => true,
        }
    }
    pub(in crate::units) fn bytes(&self) -> Result<usize> {
        Ok(match self {
            Self::Titles(request) => serde_json::to_vec(request)?.len(),
            Self::WorkFailure { operation, error } => {
                operation.len() + serde_json::to_vec(error)?.len()
            }
            Self::RetireAlias {
                unit,
                alias,
                launch,
            } => unit.len() + alias.len() + launch.len(),
            Self::AdoptionComplete { result, .. } => serde_json::to_vec(result)?.len() + 4096,
            Self::Adopted { adoption, .. } => serde_json::to_vec(adoption)?.len() + 4096,
            Self::CompletionUnits => 0,
            Self::Completions { units, .. } => serde_json::to_vec(units)?.len(),
            Self::Reported(ids) => serde_json::to_vec(ids)?.len(),
            Self::Read(value) | Self::Submitted(value) | Self::Claim(value) => value.len(),
            Self::ClaimAtPolicy { operation, .. } => operation.len() + 8,
            Self::WorkResult { operation, result } => {
                operation.len() + serde_json::to_vec(result)?.len()
            }
            Self::Refresh(next) => serde_json::to_vec(next)?.len() + 4096,
            Self::Health { unit, state, .. } => {
                unit.len() + serde_json::to_vec(state)?.len() + 4096
            }
            Self::Mutate(mutation) => {
                serde_json::to_vec(&mutation.payload)?.len()
                    + serde_json::to_vec(&mutation.action)?.len()
                    + 4096
            }
            Self::Finish { operation, result } => {
                operation.len() + serde_json::to_vec(result)?.len()
            }
        })
    }
}
