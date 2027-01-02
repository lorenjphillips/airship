use super::*;
use airship_framework_default::native;
use engine_units::{Unit, lineage};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    hash::{Hash, Hasher},
};
use tokio::time::Instant;

pub(in crate::service) const FLOOR: u64 = 60;

#[derive(Default)]
pub(in crate::service) struct Schedule {
    seen: u64,
    pub(in crate::service) due: Option<Instant>,
}

impl Schedule {
    pub(in crate::service) fn observe(&mut self, revision: u64) {
        if self.seen != revision {
            self.seen = revision;
            self.retry(FLOOR);
        }
    }

    pub(in crate::service) fn take_due(
        &mut self,
        gate: &Arc<tokio::sync::Mutex<Forwarding>>,
    ) -> Option<tokio::sync::OwnedMutexGuard<Forwarding>> {
        if Instant::now() < self.due? {
            return None;
        }
        let forwarding = gate.clone().try_lock_owned().ok()?;
        self.due = None;
        Some(forwarding)
    }

    pub(in crate::service) fn retry(&mut self, seconds: u64) {
        self.merge(deadline(Instant::now(), seconds));
    }

    fn merge(&mut self, due: Option<Instant>) {
        self.due = sooner(self.due, due);
    }
}

pub(super) fn deadline(start: Instant, seconds: u64) -> Option<Instant> {
    start.checked_add(Duration::from_secs(seconds.max(1)))
}

pub(super) fn schedule(service: &Service, due: Option<Instant>) {
    if due.is_some() {
        service
            .completion_schedule
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .merge(due);
    }
}

fn sooner<T: Ord>(first: Option<T>, second: Option<T>) -> Option<T> {
    first.into_iter().chain(second).min()
}

pub(super) fn held(last: u64, gap: u64) -> u64 {
    if last == 0 {
        return 0;
    }
    last.saturating_add(gap).saturating_sub(now())
}

pub(in crate::service) async fn pass(service: &Service, forwarding: &mut Forwarding) {
    let scope = super::framework_jobs::Scope::Completions;
    let mut actions = Vec::new();
    if service
        .maintenance
        .load(std::sync::atomic::Ordering::Acquire)
        || boxed(|| framework_pass(service, scope, &mut actions, forwarding))
            .await
            .is_err()
    {
        schedule(service, deadline(Instant::now(), FLOOR));
    }
}

#[derive(Default)]
struct Results<'a> {
    rows: BTreeMap<&'a str, Vec<Value>>,
    settling: bool,
}

fn bytes(value: &impl serde::Serialize) -> Result<usize, ErrorRecord> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|e| error("internal", e.to_string()))
}

pub(in crate::service) async fn candidates(
    service: &Service,
) -> Result<session_ops::CompletionUnits, ErrorRecord> {
    match session_ops::request(&service.writer, Request::CompletionUnits)
        .await
        .map_err(failure)?
    {
        Reply::CompletionUnits(source) => Ok(source),
        _ => Err(error("internal", "missing completion units")),
    }
}

pub(super) async fn local(
    service: &Service,
    source: &session_ops::CompletionUnits,
    eligible: &[(&Unit, u64)],
    framework: &airship_engine::framework::Framework,
) -> Result<(Vec<Value>, Option<u64>), ErrorRecord> {
    let owners = eligible.iter().map(|(unit, _)| unit.id.as_str()).collect();
    let Results { mut rows, settling } = completion_rows(service, source, &owners, false).await?;
    let mut retry = settling.then_some(FLOOR);
    let input = |recipients: Vec<Value>, lanes: Vec<Value>| {
        let mut input = json!({"all":{"hosts":[{"id":service.host}]}});
        input["units"] = Value::Array(recipients);
        input["all"]["hosts"][0]["units"] = Value::Array(lanes);
        input
    };
    const MAX_STATE: usize = 64 * 1024;
    const MAX_HEADER_AND_SLEEPS: usize = 16 * 1024;
    let limit = (crate::framework_builtin::LIMIT as usize).saturating_sub(
        MAX_STATE
            + MAX_HEADER_AND_SLEEPS
            + bytes(&framework.values)?
            + bytes(&input(vec![], vec![]))?,
    );
    let mut inputs = Vec::new();
    let mut recipients = Vec::new();
    let mut lanes = Vec::new();
    let mut used = 0;
    for &(unit, wait) in eligible {
        let Some(mut batch) = rows.remove(unit.id.as_str()) else {
            continue;
        };
        if wait > 0 {
            retry = sooner(retry, Some(wait));
            continue;
        }
        if batch.len() > native::COMPLETION_BATCH {
            batch.truncate(native::COMPLETION_BATCH);
            retry = sooner(retry, Some(native::completion_gap(&framework.document)));
        }
        let recipient = json!({"unit_id":unit.id,"name":unit.name,"role":unit.spec.role});
        let mut size = bytes(&(&recipient, &batch))?;
        while size > limit && !batch.is_empty() {
            batch.pop();
            retry = sooner(retry, Some(FLOOR));
            size = bytes(&(&recipient, &batch))?;
        }
        if batch.is_empty() {
            continue;
        }
        if used + size > limit {
            inputs.push(input(
                std::mem::take(&mut recipients),
                std::mem::take(&mut lanes),
            ));
            used = 0;
        }
        used += size;
        recipients.push(recipient);
        lanes.extend(batch);
    }
    if !recipients.is_empty() || inputs.is_empty() {
        inputs.push(input(recipients, lanes));
    }
    Ok((inputs, retry))
}

#[cfg(test)]
pub(in crate::service) async fn completion_input(
    service: &Service,
    units: &[Unit],
    owners: &[&Unit],
) -> Result<Value, ErrorRecord> {
    let eligible = owners.iter().map(|&owner| (owner, 0)).collect::<Vec<_>>();
    let framework = load_framework(service, Some("default"))?;
    let mut source = candidates(service).await?;
    source.units = units.to_vec();
    let (inputs, _) = local(service, &source, &eligible, &framework).await?;
    let [input] = <[_; 1]>::try_from(inputs)
        .map_err(|_| error("internal", "expected one completion input"))?;
    Ok(input)
}

async fn completion_rows<'a>(
    service: &Service,
    source: &'a session_ops::CompletionUnits,
    owners: &BTreeSet<&str>,
    forwarded: bool,
) -> Result<Results<'a>, ErrorRecord> {
    let mut results = Results::default();
    if owners.is_empty() {
        return Ok(results);
    }
    let mut lanes = lineage::reportable(&source.units, owners, forwarded);
    lanes.retain(|lane| source.pending.contains(&lane.id));
    if let Some(checked) = units::settle::checked(service)? {
        results.settling = lanes
            .iter()
            .any(|lane| lane.phase == "stopped" && !checked.contains_key(&lane.launch_id));
    }
    let mut lanes = lanes.into_iter();
    loop {
        let chunk = lanes
            .by_ref()
            .filter(|lane| {
                lineage::completion_parent(lane, forwarded)
                    .and_then(|parent| results.rows.get(parent))
                    .is_none_or(|batch| batch.len() <= native::COMPLETION_BATCH)
            })
            .take(8)
            .collect::<Vec<_>>();
        if chunk.is_empty() {
            return Ok(results);
        }
        let request = Request::Completions {
            units: chunk.iter().map(|lane| lane.id.clone()).collect(),
            forwarded,
        };
        let Reply::Completions(saved) = session_ops::request(&service.writer, request)
            .await
            .map_err(failure)?
        else {
            return Err(error("internal", "missing completion batch"));
        };
        for lane in chunk {
            let Some(saved) = saved.get(&lane.launch_id) else {
                continue;
            };
            let plain;
            let result = if engine_units::plain::is_plain(&lane.spec) {
                let Some(context) = &service.units else {
                    continue;
                };
                let paths = context.launcher.paths.clone();
                let unit = lane.clone();
                let Ok(Ok(Some(done))) =
                    tokio::task::spawn_blocking(move || engine_units::plain::result(&paths, &unit))
                        .await
                else {
                    continue;
                };
                plain = engine_units::plain::outcome(&done);
                &plain
            } else {
                saved
            };
            let result = if units::settle::interrupted(service, lane)? {
                json!({"status":"interrupted","summary":engine_units::lane::INTERRUPTED})
            } else if let Some(result) = native::completion_result(result) {
                result
            } else {
                continue;
            };
            let task = lane
                .spec
                .runner
                .as_ref()
                .map(|runner| {
                    ["role", "ref"]
                        .map(|key| runner.specification[key].as_str().unwrap_or_default())
                        .into_iter()
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(256)
                        .collect::<String>()
                })
                .unwrap_or_default();
            let Some(parent) = lineage::completion_parent(lane, forwarded) else {
                continue;
            };
            results.rows.entry(parent).or_default().push(json!({
                "task":task,"unit_id":lane.id,"launch_id":lane.launch_id,"name":lane.name,
                "parent":parent,"role":lane.spec.role,"result":result
            }));
        }
    }
}

#[derive(Default)]
pub(in crate::service) struct Forwarding {
    cursor: usize,
    deferred: BTreeMap<(String, String), Deferral>,
}

type LaunchKey = (String, String);

fn matches_launch(row: &Value, launches: &[LaunchKey]) -> bool {
    launches
        .iter()
        .any(|(id, launch)| row["unit_id"] == *id && row["launch_id"] == *launch)
}

fn launch_key(row: &Value) -> Option<LaunchKey> {
    Some((
        row["unit_id"].as_str()?.into(),
        row["launch_id"].as_str()?.into(),
    ))
}

fn acknowledged(reply: &Value) -> Option<Vec<LaunchKey>> {
    serde_json::from_value(reply["completions"].clone()).ok()
}

fn retry_only(reply: &Value) -> bool {
    reply["retry_after_s"].is_u64() && acknowledged(reply).is_none()
}

struct Batch<'a> {
    host: String,
    remaining: Vec<&'a Value>,
    receipts: Vec<LaunchKey>,
}

impl Batch<'_> {
    async fn request(
        &self,
        service: &Service,
        owner: &str,
        rows: Value,
    ) -> Result<Value, ErrorRecord> {
        let mut caller = service_caller(service)?;
        super::super::config::remote(
            service,
            &mut caller,
            units::lanes::targeting(CommandId::InternalLaneDone, owner),
            &self.host,
            Some(rows.to_string()),
        )
        .await
    }

    async fn redirected(&self, service: &Service, owner: &str) -> Result<Value, ErrorRecord> {
        let probe = self.request(service, owner, json!([])).await?;
        if retry_only(&probe) {
            return Ok(probe);
        }
        if probe["completions"] == json!([]) && probe.get("moved_to").is_none() {
            return self.request(service, owner, json!(self.remaining)).await;
        }
        let Some(next) = probe["moved_to"].as_str() else {
            return Err(error("unreachable", "completion owner not confirmed"));
        };
        if probe["completions"] != json!([]) || probe.get("retry_after_s").is_some() {
            return Err(error("unreachable", "invalid completion redirect reply"));
        }
        let identities = self
            .remaining
            .iter()
            .map(|row| {
                json!({
                    "unit_id":row["unit_id"], "launch_id":row["launch_id"], "parent":owner
                })
            })
            .collect();
        let reply = self
            .request(service, owner, Value::Array(identities))
            .await?;
        if reply["moved_to"] != next && !retry_only(&reply) {
            return Err(error(
                "unreachable",
                "completion owner moved during receipt lookup",
            ));
        }
        Ok(reply)
    }

    async fn send(&mut self, service: &Service, owner: &str) -> Result<Option<u64>, ErrorRecord> {
        const MAX_REDIRECTS: usize = 4;
        let mut visited = BTreeSet::from([service.host.clone()]);
        for hop in 0..=MAX_REDIRECTS {
            if !visited.insert(self.host.clone()) {
                return Err(error("unreachable", "lane completion redirect cycle"));
            }
            let reply = if hop == 0 {
                self.request(service, owner, json!(self.remaining)).await?
            } else {
                self.redirected(service, owner).await?
            };
            let Some(acknowledged) = acknowledged(&reply) else {
                return Ok(reply["retry_after_s"].as_u64());
            };
            self.remaining.retain(|row| {
                if matches_launch(row, &acknowledged)
                    && let Some(key) = launch_key(row)
                {
                    self.receipts.push(key);
                    return false;
                }
                true
            });
            let Some(next) = reply["moved_to"].as_str() else {
                return Ok(reply["retry_after_s"].as_u64());
            };
            if self.remaining.is_empty() {
                return Ok(None);
            }
            if next == service.host
                || !Config::load(&service.home)?
                    .hosts
                    .iter()
                    .any(|host| host == next)
            {
                return Err(error("unreachable", "invalid lane completion redirect"));
            }
            self.host = next.to_owned();
        }
        Err(error("unreachable", "too many lane completion redirects"))
    }
}

enum Deferral {
    Wait(Instant, u64),
    Held(u64),
}

impl Forwarding {
    pub(super) fn recheck(&mut self) {
        self.deferred.clear();
    }

    fn deferral(&self, (host, owner): (&str, &str)) -> Option<&Deferral> {
        self.deferred.get(&(host.into(), owner.into()))
    }
}

fn offered<'a>(rows: impl Iterator<Item = &'a Value>) -> u64 {
    let mut keys = rows
        .map(|row| (row["unit_id"].as_str(), row["launch_id"].as_str()))
        .collect::<Vec<_>>();
    keys.sort_unstable();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    keys.hash(&mut hasher);
    hasher.finish()
}

pub(in crate::service) async fn forward(
    service: &Service,
    source: &session_ops::CompletionUnits,
    forwarding: &mut Forwarding,
    actions: &mut Vec<Value>,
) -> Result<Option<Instant>, ErrorRecord> {
    let mut routes = BTreeMap::new();
    for lane in &source.units {
        if source.pending.contains(&lane.id)
            && let Some(parent) = lane.spec.parent.as_deref()
            && let lineage::Owner::Elsewhere { host, unit } = lineage::owner(&source.units, lane)
        {
            routes.insert(parent, (host, unit));
        }
    }
    let destinations: BTreeSet<_> = routes.values().copied().collect();
    let mut retry = None;
    forwarding.deferred.retain(|(host, owner), delay| {
        if !destinations.contains(&(host.as_str(), owner.as_str())) {
            return false;
        }
        if let Deferral::Wait(start, seconds) = delay {
            let due = deadline(*start, *seconds);
            if due.is_some_and(|at| at <= Instant::now()) {
                return false;
            }
            retry = sooner(retry, due);
        }
        true
    });
    let owners = routes
        .iter()
        .filter_map(|(&parent, &route)| {
            (!matches!(forwarding.deferral(route), Some(Deferral::Wait(..)))).then_some(parent)
        })
        .collect::<BTreeSet<_>>();
    let Results { rows, settling } = completion_rows(service, source, &owners, true).await?;
    if settling {
        retry = sooner(retry, deadline(Instant::now(), FLOOR));
    }
    let mut waiting = BTreeMap::<_, Vec<Value>>::new();
    for (parent, lanes) in rows {
        waiting.entry(routes[parent]).or_default().extend(lanes);
    }
    let mut batches = Vec::new();
    for (route, rows) in &waiting {
        if let Some(Deferral::Held(refused)) = forwarding.deferral(*route)
            && *refused == offered(rows.iter())
        {
            continue;
        }
        batches.push((*route, &rows[..rows.len().min(native::COMPLETION_BATCH)]));
    }
    if !batches.is_empty() {
        let offset = forwarding.cursor % batches.len();
        batches.rotate_left(offset);
        forwarding.cursor = (offset + 8) % batches.len();
    }
    let attempt = Duration::from_secs(5) / batches.len().div_ceil(8).max(1) as u32;
    let cutoff = tokio::time::Instant::now() + Duration::from_secs(5);
    for chunk in batches.chunks(8) {
        let mut pending = Vec::new();
        for ((host, owner), rows) in chunk {
            let mut batch = Batch {
                host: (*host).to_owned(),
                remaining: rows.iter().collect(),
                receipts: Vec::new(),
            };
            pending.push(Box::pin(async move {
                let until = cutoff.min(tokio::time::Instant::now() + attempt);
                let response = tokio::time::timeout_at(until, batch.send(service, owner)).await;
                ((*host, *owner), batch, response)
            }));
        }
        while !pending.is_empty() {
            let (index, (route, batch, response)) = std::future::poll_fn(|context| {
                for (index, request) in pending.iter_mut().enumerate() {
                    if let std::task::Poll::Ready(result) = request.as_mut().poll(context) {
                        return std::task::Poll::Ready((index, result));
                    }
                }
                std::task::Poll::Pending
            })
            .await;
            drop(pending.swap_remove(index));
            let (via, owner) = route;
            let destination = (via.to_owned(), owner.to_owned());
            forwarding.deferred.remove(&destination);
            let Batch {
                host,
                remaining,
                receipts,
            } = batch;
            let all = &waiting[&route];
            let held = || {
                let refused = all.iter().filter(|row| !matches_launch(row, &receipts));
                Deferral::Held(offered(refused))
            };
            let received = Instant::now();
            let delay = match response {
                Ok(Ok(Some(wait))) => Some(Deferral::Wait(received, wait)),
                Ok(Ok(None)) if !receipts.is_empty() && all.len() > native::COMPLETION_BATCH => {
                    Some(Deferral::Wait(received, FLOOR))
                }
                Ok(Ok(None)) => (!remaining.is_empty()).then(held),
                response => {
                    let failure = response.ok().and_then(Result::err);
                    actions.push(json!({"step":"framework","check":"lane-done","host":host,
                    "result":"deferred","error":failure}));
                    if failure
                        .as_ref()
                        .is_some_and(|failure| failure.code == "unit_not_found")
                    {
                        Some(held())
                    } else {
                        retry = sooner(retry, deadline(received, FLOOR));
                        None
                    }
                }
            };
            if let Some(Deferral::Wait(_, seconds)) = delay {
                retry = sooner(retry, deadline(received, seconds));
            }
            if let Some(delay) = delay {
                forwarding.deferred.insert(destination, delay);
            }
            if !receipts.is_empty() {
                session_ops::request(&service.writer, Request::Reported(receipts))
                    .await
                    .map_err(failure)?;
            }
        }
    }
    Ok(retry)
}

pub(in crate::service) async fn receive(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    input: Option<&str>,
) -> DispatchResult {
    let Principal::External { origin_host, .. } = caller.principal() else {
        return Err(error(
            "operator_only",
            "lane completion requires a host service",
        ));
    };
    if !matches!(
        caller.verification_evidence(),
        identity::VerificationEvidence::Delegated(_)
    ) {
        return Err(error(
            "delegation_invalid",
            "lane completion requires an authenticated peer",
        ));
    }
    let input = input
        .filter(|input| input.len() <= 256 * 1024)
        .ok_or_else(|| error("bad_args", "bounded completion input required"))?;
    let rows: Vec<Value> =
        serde_json::from_str(input).map_err(|_| error("bad_args", "invalid completion input"))?;
    if rows.len() > 128 {
        return Err(error("bad_args", "completion batch exceeds 128 lanes"));
    }
    let target = text(invocation, "target");
    let missing = || error("unit_not_found", "completion owner is not open here");
    let owner = units::by_id(service, target).await?.ok_or_else(missing)?;
    let moved_to = if owner.closed.is_some() {
        Some(engine_units::move_hooks::moved_to(&owner).ok_or_else(missing)?)
    } else {
        None
    };
    let state = state(service, &owner.id).await?;
    let mut acknowledged = Vec::<(String, String)>::new();
    let mut pending = Vec::new();
    for row in rows {
        let id = row["unit_id"].as_str().unwrap_or_default();
        let launch = row["launch_id"].as_str().unwrap_or_default();
        if !session_ops::valid_completion(id, launch)
            || row["parent"].as_str().map(lineage::unit_id) != Some(&owner.id)
        {
            return Err(error("bad_args", "invalid completion identity"));
        }
        if state.has_receipt(id, launch) {
            acknowledged.push((id.into(), launch.into()));
            continue;
        }
        if moved_to.is_some() {
            continue;
        }
        let result = if row["result"]["status"] == "interrupted" {
            json!({"status":"interrupted","summary":engine_units::lane::INTERRUPTED})
        } else {
            native::completion_result(&row["result"])
                .ok_or_else(|| error("bad_args", "invalid completion result"))?
        };
        let name = row["name"].as_str().unwrap_or_default();
        let name: String = name.chars().filter(|c| !c.is_control()).take(128).collect();
        pending.push(
            json!({"unit_id":format!("{origin_host}:{id}"),"launch_id":launch,
            "parent":owner.id,"role":"lane","task":row["task"],"name":name,"result":result}),
        );
    }
    if let Some(host) = moved_to {
        return Ok((json!({"completions":acknowledged,"moved_to":host}), None));
    }
    if pending.is_empty() {
        return Ok((json!({"completions":acknowledged}), None));
    }
    let framework = load_framework(service, None)?;
    let check = framework.document["ticks"]["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|check| check["enabled"] != false && native::completion_check(check));
    let Some(check) = check else {
        return Ok((json!({"completions":acknowledged}), None));
    };
    let role = owner
        .spec
        .runner
        .as_ref()
        .and_then(|r| r.specification["role"].as_str())
        .unwrap_or(&owner.spec.role);
    if owner.spec.role != "orchestrator"
        || state.disabled
        || !airship_engine::tick::framework::applies(&check["applies_to"], role, &owner.spec.role)
    {
        return Ok((json!({"completions":acknowledged}), None));
    }
    let gap = native::completion_gap(&framework.document);
    let wait = held(state.framework_sent_at, gap);
    if state.refresh.is_some() || wait > 0 {
        let wait = if wait > 0 { wait } else { FLOOR };
        return Ok((
            json!({"completions":acknowledged,"retry_after_s":wait}),
            None,
        ));
    }
    let (body, receipts) = native::completion_message(&pending.iter().collect::<Vec<_>>());
    let time = super::framework_jobs::message_time(service).await;
    let Some(message) = airship_engine::tick::framework::message(&body, &time, "lane-done") else {
        return Ok((json!({"completions":acknowledged}), None));
    };
    let send = airship_engine::delivery::FrameworkMessage {
        check: "lane-done".into(),
        min_gap: gap,
        completions: receipts.clone(),
        nudge: None,
        finding: None,
    };
    let admitted = super::framework_jobs::send_framework(service, &owner, &message, send)
        .await
        .ok()
        .and_then(|(_, receipt)| receipt);
    if admitted.is_none() {
        return Ok((
            json!({"completions":acknowledged,"retry_after_s":FLOOR}),
            None,
        ));
    }
    acknowledged.extend(
        receipts
            .into_iter()
            .map(|(id, launch)| (lineage::unit_id(&id).into(), launch)),
    );
    Ok((json!({"completions":acknowledged}), admitted))
}
