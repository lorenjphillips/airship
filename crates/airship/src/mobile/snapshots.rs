use super::{MAX_RESPONSE, error, unavailable};
use airship_engine::config::valid_id;
use airship_protocol::{
    CommandId,
    ipc::Invocation,
    public::{Envelope, ErrorRecord},
};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{
    sync::{Mutex, OnceCell},
    time::Instant,
};

const CAPACITY: usize = 8;
const LIFETIME: Duration = Duration::from_secs(5);
const HOSTS: usize = 128;
const PROJECTS_PER_HOST: usize = 256;
const ROW_BUDGET: usize = MAX_RESPONSE - 64 * 1024;

pub(super) fn supports(command: CommandId) -> bool {
    matches!(
        command,
        CommandId::LaunchOptions
            | CommandId::Projects
            | CommandId::AccountsLs
            | CommandId::RoleLs
            | CommandId::TiersLs
    )
}

type Bytes = Arc<[u8]>;
type Flight = OnceCell<Option<Bytes>>;

struct Snapshot {
    at: Instant,
    bytes: Bytes,
}

#[derive(Default)]
struct Reads {
    cached: VecDeque<(Invocation, Snapshot)>,
    pending: Vec<(Invocation, Weak<Flight>)>,
}

#[derive(Default)]
pub(super) struct Cache(Mutex<Reads>);

impl Cache {
    pub(super) async fn read(
        &self,
        request: Invocation,
        fetch: impl Future<Output = Envelope>,
    ) -> Option<Bytes> {
        let flight = {
            let mut reads = self.0.lock().await;
            reads
                .cached
                .retain(|(_, entry)| entry.at.elapsed() < LIFETIME);
            if let Some(index) = reads.cached.iter().position(|(key, _)| *key == request)
                && let Some(entry) = reads.cached.remove(index)
            {
                let bytes = entry.1.bytes.clone();
                reads.cached.push_back(entry);
                return Some(bytes);
            }
            reads
                .pending
                .retain(|(_, flight)| flight.strong_count() > 0);
            if let Some(flight) = reads
                .pending
                .iter()
                .find(|(key, _)| *key == request)
                .and_then(|(_, flight)| flight.upgrade())
            {
                flight
            } else {
                let flight = Arc::new(Flight::new());
                reads
                    .pending
                    .push((request.clone(), Arc::downgrade(&flight)));
                flight
            }
        };
        flight
            .get_or_init(|| async {
                let projected = project(&request, fetch.await).and_then(|reply| {
                    let encoded = serde_json::to_vec(&reply).ok()?;
                    (encoded.len() <= MAX_RESPONSE).then(|| (reply.ok, Bytes::from(encoded)))
                });
                let mut reads = self.0.lock().await;
                reads.pending.retain(|(key, _)| *key != request);
                if let Some((true, bytes)) = &projected {
                    reads
                        .cached
                        .retain(|(_, entry)| entry.at.elapsed() < LIFETIME);
                    if reads.cached.len() == CAPACITY {
                        reads.cached.pop_front();
                    }
                    reads.cached.push_back((
                        request,
                        Snapshot {
                            at: Instant::now(),
                            bytes: bytes.clone(),
                        },
                    ));
                }
                projected.map(|(_, bytes)| bytes)
            })
            .await
            .clone()
    }
}

#[derive(Deserialize, Serialize)]
struct Role {
    name: String,
    kind: String,
    summary: Option<String>,
    default_tier: Option<String>,
    runtime: Option<String>,
    requires_unattended: Option<String>,
    r#ref: Option<Reference>,
    flags: Vec<Flag>,
}

#[derive(Deserialize, Serialize)]
struct Reference {
    r#type: String,
    pattern: Option<String>,
    help: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Flag {
    name: String,
    r#type: String,
    help: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Tier {
    name: String,
    r#use: String,
    source: String,
    effort: BTreeMap<String, Option<String>>,
    model: BTreeMap<String, Option<String>>,
    options: Vec<airship_protocol::tiers::TierOption>,
}

#[derive(Deserialize, Serialize)]
struct Tiers {
    default: Option<String>,
    order: Vec<String>,
    tiers: Vec<Tier>,
    role_tiers: BTreeMap<String, String>,
    #[serde(default)]
    warnings: Vec<airship_protocol::public::Warning>,
}

#[derive(Deserialize, Serialize)]
struct Last {
    cwd: Option<String>,
    runtime: String,
    account: String,
    model: Option<String>,
    effort: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Project {
    host: String,
    path: String,
    name: String,
    branch: Option<String>,
    repository: bool,
    last_used: Option<i64>,
    uses: u64,
    last: Option<Last>,
}

#[derive(Deserialize, Serialize)]
struct Model {
    id: String,
    label: Option<String>,
    provider: Option<String>,
    provider_name: Option<String>,
    window: Option<u64>,
    efforts: Vec<String>,
    default_effort: Option<String>,
    hidden: bool,
}

#[derive(Deserialize, Serialize)]
struct Agent {
    runtime: String,
    account: String,
    label: Option<String>,
    default: Option<bool>,
    installed: Option<bool>,
    signed_in: Option<bool>,
    default_model: Option<String>,
    default_provider: Option<String>,
    default_effort: Option<String>,
    models: Vec<Model>,
}

#[derive(Deserialize, Serialize)]
struct Capacity {
    slots: u64,
    used: u64,
}

#[derive(Deserialize, Serialize)]
struct Host {
    host: String,
    reachable: bool,
    accepts: Vec<String>,
    capacity: Capacity,
    agents: Vec<Agent>,
    last: Option<Last>,
    roster_at: Option<i64>,
}

#[derive(Deserialize, Serialize)]
struct Window {
    id: String,
    #[serde(default, deserialize_with = "optional")]
    used_percent: Option<f64>,
    resets_at: Option<i64>,
    observed_at: Option<i64>,
    window_minutes: Option<u64>,
    state: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Account {
    id: String,
    runtime: String,
    name: String,
    default: bool,
    signed_in: Option<bool>,
    #[serde(default, deserialize_with = "optional")]
    plan: Option<String>,
    windows: Option<Vec<Window>>,
    exhausted_until: Option<i64>,
}

fn optional<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    value: D,
) -> Result<Option<T>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(value)?).ok())
}

fn diagnostic(code: &str) -> ErrorRecord {
    error(code, "Host snapshot unavailable")
}

fn failure(raw: ErrorRecord) -> Option<ErrorRecord> {
    let mut safe = diagnostic(&raw.code);
    if raw.code == "partial" {
        let hosts = raw.details["hosts"].as_object()?;
        if hosts.is_empty() || hosts.len() > HOSTS {
            return None;
        }
        safe.details = json!({"hosts":{}});
        for (host, value) in hosts {
            if !valid_id(host) {
                return None;
            }
            safe.details["hosts"][host] = json!(diagnostic(value["code"].as_str()?));
        }
    }
    Some(safe)
}

fn launch_options(rows: Vec<Value>, malformed: &mut BTreeSet<String>) -> Option<Value> {
    if rows.len() > HOSTS {
        return None;
    }
    let limit = ROW_BUDGET / rows.len().max(1);
    let mut hosts = Vec::new();
    let mut truncated = BTreeSet::new();
    for row in rows {
        let host = row["host"]
            .as_str()
            .filter(|host| valid_id(host))?
            .to_owned();
        let reachable = row["reachable"].as_bool();
        let projected = if let Some(raw) = row.get("error") {
            reachable.zip(raw["code"].as_str()).map(|(reachable, code)| {
                json!({"host":host, "reachable":reachable, "error":diagnostic(code)})
            })
        } else {
            serde_json::from_value::<Host>(row)
                .ok()
                .map(|host| json!(host))
        };
        let Some(projected) = projected else {
            hosts.push(json!({
                "host":host, "reachable":reachable.unwrap_or(false), "error":diagnostic("internal")
            }));
            malformed.insert(host);
            continue;
        };
        if serde_json::to_vec(&projected).ok()?.len() + 1 > limit {
            truncated.insert(host);
        } else {
            hosts.push(projected);
        }
    }
    Some(json!({"hosts":hosts, "truncated_hosts":truncated}))
}

fn projects(rows: Vec<Value>, malformed: &mut BTreeSet<String>) -> Option<Value> {
    let mut budgets = BTreeMap::new();
    for row in &rows {
        let host = row["host"].as_str().filter(|host| valid_id(host))?;
        budgets.entry(host.to_owned()).or_insert((0, 0));
        if budgets.len() > HOSTS {
            return None;
        }
    }
    let limit = ROW_BUDGET / budgets.len().max(1);
    let mut kept = Vec::new();
    let mut truncated = BTreeSet::new();
    for row in rows {
        let host = row["host"].as_str()?;
        let (count, bytes) = budgets.get_mut(host)?;
        if *count == PROJECTS_PER_HOST || *bytes >= limit {
            truncated.insert(host.to_owned());
            continue;
        }
        let host = host.to_owned();
        let Ok(project) = serde_json::from_value::<Project>(row) else {
            malformed.insert(host);
            continue;
        };
        *bytes += serde_json::to_vec(&project).ok()?.len() + 1;
        if *bytes > limit {
            truncated.insert(project.host);
            continue;
        }
        *count += 1;
        kept.push(project);
    }
    Some(json!({"projects":kept, "truncated_hosts":truncated}))
}

fn project(request: &Invocation, mut reply: Envelope) -> Option<Envelope> {
    if unavailable(&reply) || reply.command != request.command.wire() || !valid_id(&reply.host) {
        return None;
    }
    let accounts = request.command == CommandId::AccountsLs;
    if accounts && request.options.get("host")?.as_str()? != reply.host {
        return None;
    }
    reply.warnings.clear();
    if !reply.ok {
        let safe = failure(reply.error.take()?)?;
        let partial = safe.code == "partial" && !accounts;
        reply.error = Some(safe);
        if !partial {
            reply.data = Value::Null;
            return Some(reply);
        }
    } else if reply.error.is_some() {
        return None;
    }
    let data = reply.data.as_object_mut()?;
    let mut malformed = BTreeSet::new();
    reply.data = match request.command {
        CommandId::RoleLs => {
            let roles: Vec<Role> = serde_json::from_value(data.remove("roles")?).ok()?;
            json!({"roles":roles})
        }
        CommandId::TiersLs => json!(serde_json::from_value::<Tiers>(reply.data).ok()?),
        CommandId::LaunchOptions => launch_options(
            serde_json::from_value(data.remove("hosts")?).ok()?,
            &mut malformed,
        )?,
        CommandId::Projects => projects(
            serde_json::from_value(data.remove("projects")?).ok()?,
            &mut malformed,
        )?,
        CommandId::AccountsLs => {
            let accounts: Vec<Account> = serde_json::from_value(data.remove("accounts")?).ok()?;
            let mut out = json!({"accounts":accounts});
            if let Some(complete) = data.get("complete").and_then(Value::as_bool) {
                out["complete"] = json!(complete);
            }
            out
        }
        _ => return None,
    };
    if !malformed.is_empty() {
        reply.ok = false;
        let failure = reply.error.get_or_insert_with(|| diagnostic("partial"));
        for host in malformed {
            let entry = &mut failure.details["hosts"][host];
            if entry.is_null() {
                *entry = json!(diagnostic("internal"));
            }
        }
        if failure.details["hosts"].as_object()?.len() > HOSTS {
            return None;
        }
    }
    Some(reply)
}

#[cfg(test)]
mod tests;
