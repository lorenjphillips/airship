use super::*;

pub const ARGV_JSON_LIMIT: usize = 512 * 1024;
pub const ARGV_COUNT_LIMIT: usize = 4096;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Binding {
    pub provider: String,
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}
pub struct ExecutionPermit {
    pub argv: Vec<String>,
    pub secret: SecretInput,
    pub key_env: String,
    pub env: BTreeMap<String, String>,
}
impl std::fmt::Debug for ExecutionPermit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ProviderExecution([redacted])")
    }
}
pub fn wrap_launch(
    plan: &mut super::super::LaunchPlan,
    step: Option<&str>,
) -> storage::Result<Option<Binding>> {
    if plan.secret_env.is_empty() {
        return Ok(None);
    }
    if plan.secret_env.len() != 1 {
        return Err(storage::Error::Refused);
    }
    let (key_env, provider) = plan
        .secret_env
        .first_key_value()
        .ok_or(storage::Error::Refused)?;
    let endpoint = super::super::ReadAdapter::ALL
        .into_iter()
        .filter_map(super::super::ReadAdapter::endpoint_spec)
        .find(|endpoint| endpoint.key_env == key_env)
        .ok_or(storage::Error::Refused)?;
    if !valid_id(provider) {
        return Err(storage::Error::Refused);
    }
    let provider = provider.clone();
    if plan.argv.len() > ARGV_COUNT_LIMIT || serde_json::to_vec(&plan.argv)?.len() > ARGV_JSON_LIMIT
    {
        return Err(storage::Error::InvalidRequest("provider_argv"));
    }
    let binding = Binding {
        provider: provider.clone(),
        argv: plan.argv.clone(),
        env: match endpoint.base_url {
            BaseUrlBinding::Env(name) => plan
                .env
                .get(name)
                .map(|value| BTreeMap::from([(name.into(), value.clone())]))
                .unwrap_or_default(),
            BaseUrlBinding::Argv(_) => BTreeMap::new(),
        },
    };
    let executable = std::env::current_exe()?;
    let mut argv = vec![
        executable.display().to_string(),
        "_provider-exec".into(),
        provider,
    ];
    if let Some(step) = step {
        argv.extend(["--key".into(), step.into()]);
    }
    argv.push("--".into());
    argv.extend(plan.argv.clone());
    plan.argv = argv;
    plan.secret_env.clear();
    for key in [
        "AIRSHIP_CALLER",
        "AIRSHIP_FORWARDED",
        "AIRSHIP_ORIGIN_HOST",
        "AIRSHIP_DELEGATED",
    ] {
        plan.env.remove(key);
    }
    Ok(Some(binding))
}
fn provider_id(value: &Value) -> Option<&str> {
    value.as_str().or_else(|| value["id"].as_str())
}
pub(super) fn execution_request(
    connection: &Connection,
    paths: &Paths,
    request: Request,
    now: u64,
) -> storage::Result<Result<Reply, ErrorRecord>> {
    use crate::{
        host::process::{NativeProcessInspector, ProcessInspector},
        operations::InspectionScope,
    };
    let (unit_id, launch, step_key) = match &request {
        Request::RecordLaunch {
            unit, launch, step, ..
        }
        | Request::Execution {
            unit, launch, step, ..
        } => (unit.clone(), launch.clone(), step.clone()),
        _ => return Err(storage::Error::Refused),
    };
    let unit_id = &unit_id;
    let launch = &launch;
    let step_key = &step_key;
    let snapshot = crate::units::store::snapshot(connection)?;
    let unit = snapshot
        .units
        .iter()
        .find(|unit| &unit.id == unit_id && &unit.launch_id == launch && unit.closed.is_none())
        .ok_or(storage::Error::Refused)?;
    let step = if let Some(key) = step_key {
        let value:Option<String>=connection.query_row("SELECT payload FROM runner_steps WHERE unit=?1 AND key=?2 ORDER BY revision DESC LIMIT 1",params![unit_id,key],|row|row.get(0)).optional()?;
        let step: crate::units::steps::Step =
            serde_json::from_str(&value.ok_or(storage::Error::Refused)?)?;
        if step.launch_id != *launch || step.phase == "finished" {
            return Err(storage::Error::Refused);
        }
        Some(step)
    } else {
        None
    };
    let selected_provider = step
        .as_ref()
        .and_then(|step| step.provider.as_deref())
        .or_else(|| unit.spec.launch.provider.as_ref().and_then(provider_id))
        .ok_or(storage::Error::Refused)?;
    let runtime = step
        .as_ref()
        .map(|step| step.runtime.as_str())
        .unwrap_or(&unit.spec.runtime);
    let Some((adapter, endpoint)) = super::super::roster::adapter(runtime)
        .and_then(|adapter| adapter.endpoint_spec().map(|endpoint| (adapter, endpoint)))
    else {
        return Ok(Err(error(
            "provider_unsupported",
            "runtime has no provider adapter; select a supported runtime",
        )));
    };
    let document = match Document::load(paths.home()) {
        Ok(document) => document,
        Err(error) => return Ok(Err(error)),
    };
    let config = match document.resolved(Some(&unit.host), "", paths.home()) {
        Ok(config) => config,
        Err(error) => return Ok(Err(error)),
    };
    let mut records = match configured(&config) {
        Ok(records) => records,
        Err(error) => return Ok(Err(error)),
    };
    let Some(provider) = records.remove(selected_provider) else {
        return Ok(Err(error(
            "provider_not_found",
            "provider metadata is not configured",
        )));
    };
    if let Err(failure) = require_support(adapter, &provider) {
        return Ok(Err(failure));
    }
    let step_name = step_key.as_deref().unwrap_or_default();
    match request {
        Request::RecordLaunch {
            binding, execution, ..
        } => {
            if binding.provider != selected_provider || binding.argv.is_empty() {
                return Err(storage::Error::Refused);
            }
            if !endpoint.matches(&provider, &binding) {
                return Err(storage::Error::RevisionChanged);
            }
            let argv = serde_json::to_string(&binding.argv)?;
            let metadata = serde_json::to_string(&provider)?;
            let previous:Option<(String,String)>=connection.query_row("SELECT argv,metadata FROM provider_launches WHERE unit=?1 AND launch=?2 AND step=?3 AND execution=?4",params![unit_id,launch,step_name,execution],|row|Ok((row.get(0)?,row.get(1)?))).optional()?;
            if let Some((saved, saved_metadata)) = previous {
                if saved != argv || saved_metadata != metadata {
                    return Err(storage::Error::RevisionChanged);
                }
            } else {
                connection.execute(
                    "INSERT INTO provider_launches VALUES(?1,?2,?3,?4,?5,?6,?7,NULL)",
                    params![
                        unit_id,
                        launch,
                        step_name,
                        execution,
                        provider.id,
                        argv,
                        metadata
                    ],
                )?;
            }
            Ok(Ok(Reply::Saved))
        }
        Request::Execution {
            authorization,
            peer,
            provider: requested,
            argv,
            ..
        } => {
            let policy: u64 = connection.query_row(
                "SELECT policy_revision FROM meta WHERE singleton=1",
                [],
                |row| storage::unsigned(row, 0),
            )?;
            if authorization.policy_revision != policy
                || !matches!(&authorization.inspect,InspectionScope::Unit(unit) if unit==unit_id)
                || requested != selected_provider
            {
                return Err(storage::Error::Refused);
            }
            let execution = if let Some(step) = &step {
                step.execution
                    .as_ref()
                    .filter(|execution| !execution.stopped)
                    .ok_or(storage::Error::Refused)?
                    .id
                    .as_str()
            } else {
                launch
            };
            let root = if let Some(step) = &step {
                step.execution
                    .as_ref()
                    .and_then(|execution| execution.root.as_ref())
            } else {
                snapshot
                    .launches
                    .iter()
                    .find(|saved| saved.id == *launch)
                    .and_then(|saved| saved.root.as_ref())
            }
            .ok_or(storage::Error::Refused)?
            .managed()?
            .process;
            if step.is_none() && root != peer {
                return Err(storage::Error::Refused);
            }
            if NativeProcessInspector.inspect_metadata(peer.pid)?.identity != peer {
                return Err(storage::Error::Refused);
            }
            if step.is_some() {
                let mut pid = peer.pid;
                let mut found = false;
                for _ in 0..64 {
                    let process = NativeProcessInspector.inspect_metadata(pid)?;
                    if process.identity == root {
                        found = true;
                        break;
                    }
                    if process.parent_pid <= 1 || process.parent_pid == pid {
                        break;
                    }
                    pid = process.parent_pid;
                }
                if !found {
                    return Err(storage::Error::Refused);
                }
            }
            let saved:Option<(String,String,Option<String>)>=connection.query_row("SELECT argv,metadata,claimed_by FROM provider_launches WHERE unit=?1 AND launch=?2 AND step=?3 AND execution=?4",params![unit_id,launch,step_name,execution],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
            let (saved, metadata, claimed) = saved.ok_or(storage::Error::Refused)?;
            let saved: Vec<String> = serde_json::from_str(&saved)?;
            let metadata: Provider = serde_json::from_str(&metadata)?;
            if saved != argv
                || claimed.is_some()
                || metadata.base_url != provider.base_url
                || metadata.wire_api != provider.wire_api
                || metadata.headers != provider.headers
            {
                return Err(storage::Error::Refused);
            }
            let marker = format!("{}:{}:{}", peer.boot_id, peer.pid, now);
            let transaction = connection.unchecked_transaction()?;
            transaction.execute("UPDATE provider_launches SET claimed_by=?5 WHERE unit=?1 AND launch=?2 AND step=?3 AND execution=?4 AND claimed_by IS NULL",params![unit_id,launch,step_name,execution,marker])?;
            transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'provider.execution_intent',?2,1,'public',?3,?4)",params![unit.operation_id,launch,json!({"provider":provider.id,"step":step_name}).to_string(),storage::db(now)?])?;
            transaction.commit()?;
            match crate::secrets::credential(paths, &provider.id) {
                Ok(Some(secret)) => Ok(Ok(Reply::Execution(ExecutionPermit {
                    argv,
                    secret,
                    key_env: endpoint.key_env.into(),
                    env: endpoint.environment(&provider),
                }))),
                Ok(None) => Ok(Err(error(
                    "provider_key_missing",
                    "provider key is missing on this host",
                ))),
                Err(_) => Ok(Err(error(
                    "provider_secret_unavailable",
                    "provider credential store is unavailable",
                ))),
            }
        }
        _ => Err(storage::Error::Refused),
    }
}

pub fn resolve_id(
    config: &Value,
    host: &str,
    runtime: &str,
    role: &str,
    tier: Option<&str>,
    explicit: Option<&str>,
    framework: Option<&str>,
) -> Option<String> {
    if let Some(explicit) = explicit {
        return (!explicit.is_empty()).then(|| explicit.to_owned());
    }
    let mut candidates = Vec::new();
    if let Some(tier) = tier {
        candidates.extend([
            &config["hosts"][host]["tiers"][tier][runtime]["provider"],
            &config["tiers"][tier][runtime]["provider"],
        ]);
    }
    candidates.extend([
        &config["hosts"][host]["models"][runtime][role]["provider"],
        &config["models"][runtime][role]["provider"],
        &config["hosts"][host]["models"][runtime]["default"]["provider"],
        &config["models"][runtime]["default"]["provider"],
    ]);
    if let Some(id) = candidates.into_iter().find_map(Value::as_str) {
        return (!id.is_empty()).then(|| id.into());
    }
    framework.filter(|id| !id.is_empty()).map(String::from)
}

pub fn ensure_key(paths: &Paths, id: &str) -> Result<(), super::super::AdapterError> {
    let code = match crate::secrets::credential(paths, id) {
        Ok(Some(_)) => return Ok(()),
        Ok(None) => "provider_key_missing",
        Err(_) => "provider_secret_unavailable",
    };
    Err(super::super::AdapterError {
        code: code.into(),
        message: "provider credential is unavailable on this host".into(),
    })
}
