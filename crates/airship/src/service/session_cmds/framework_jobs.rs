use super::*;
use airship_framework_default::native;
use engine_units::Unit;
use std::collections::{BTreeMap, BTreeSet};

const MAX_GATE_LOOKUPS: usize = 256;
const NUDGE_ECHO_SECONDS: u64 = 30;

async fn repository_identity(cwd: String) -> Option<(u64, u64)> {
    tokio::task::spawn_blocking(move || {
        engine_units::worktree::common_identity(&units::executable("git"), Path::new(&cwd))
    })
    .await
    .ok()?
    .ok()
}

pub(in crate::service) async fn gate_input(
    service: &Service,
    units: &[Unit],
    applicable: &[&Unit],
    framework: &airship_engine::framework::Framework,
    last_sent: &Value,
) -> Result<Value, ErrorRecord> {
    let at = now();
    let since = native::gate_since(at, &framework.values);
    let role = &framework.document["roles"]["gate"];
    let mut owners = BTreeMap::new();
    let mut recipients = Vec::new();
    let mut repositories = BTreeMap::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    for owner in applicable {
        let cwd = &owner.spec.cwd;
        if repositories.len() < MAX_GATE_LOOKUPS
            && tokio::time::Instant::now() < deadline
            && !repositories.contains_key(cwd)
        {
            let identity = tokio::time::timeout_at(deadline, repository_identity(cwd.clone()))
                .await
                .unwrap_or_default();
            repositories.insert(cwd, identity);
        }
        let identity = repositories.get(cwd).copied().flatten().filter(|identity| {
            owner
                .spec
                .worktree
                .as_ref()
                .is_none_or(|w| w.common_identity == *identity)
        });
        if let Some(identity) = identity {
            owners.insert(owner.id.as_str(), (owner.started, identity));
        }
        let state = state(service, &owner.id).await?;
        let former_names = state
            .former_names(at)
            .filter(|name| {
                !units
                    .iter()
                    .any(|unit| unit.closed.is_none() && unit.id != owner.id && unit.name == *name)
            })
            .collect::<Vec<_>>();
        recipients.push(json!({
            "former_names":former_names,"unit_id":owner.id,"name":owner.name,"role":owner.spec.role,
            "dir":cwd,"started":owner.started,"common_identity":identity
        }));
    }
    let mut candidates = units
        .iter()
        .filter_map(|lane| {
            let owner = lane.spec.parent.as_deref()?;
            let &(started, identity) = owners.get(owner)?;
            let runner = lane.spec.runner.as_ref()?;
            let intent = lane.spec.worktree.as_ref()?;
            let fetch_started = intent.default_fetch_started?;
            (lane.spec.role == "lane"
                && (since.max(started)..=at.min(lane.started)).contains(&fetch_started)
                && intent.common_identity == identity
                && intent.detach
                && runner.specification["base"] == intent.base
                && runner.failure.is_none()
                && runner.specification["framework"] == framework.identity
                && native::main_gate_runner(&runner.argv, &runner.specification, role))
            .then_some((fetch_started, lane, owner))
        })
        .collect::<Vec<_>>();
    candidates.sort_unstable_by_key(|(fetch_started, ..)| std::cmp::Reverse(*fetch_started));
    let mut verified = json!({});
    let mut remaining = MAX_GATE_LOOKUPS;
    for (fetch_started, lane, owner) in candidates {
        if remaining == 0 {
            break;
        }
        if verified.get(owner).is_some() {
            continue;
        }
        remaining -= 1;
        if let Some(result) = super::super::runners::completion(service, lane).await?
            && result["status"] == "done"
            && result["launch_id"] == lane.launch_id
        {
            verified[owner] = json!(fetch_started);
        }
    }
    Ok(json!({"units":recipients,"main_gates":verified,"last_sent":last_sent}))
}

fn lanes_fingerprint(units: &[Unit], owner: &str) -> Result<String, ErrorRecord> {
    let mut lanes = units
        .iter()
        .filter(|unit| {
            unit.spec.role == "lane"
                && unit
                    .spec
                    .parent
                    .as_deref()
                    .is_some_and(|parent| engine_units::lineage::unit_id(parent) == owner)
        })
        .map(|lane| {
            let failed = lane
                .spec
                .runner
                .as_ref()
                .is_some_and(|runner| runner.failure.is_some());
            let finished = failed
                || lane.closed.is_some()
                || matches!(lane.phase.as_str(), "stopped" | "closed");
            (lane.launch_id.as_str(), finished)
        })
        .collect::<Vec<_>>();
    lanes.sort_unstable();
    let lanes = serde_json::to_vec(&lanes).map_err(|e| error("internal", e.to_string()))?;
    Ok(airship_engine::operations::hash(&lanes))
}

pub(in crate::service) fn changed_at(
    owner: &Unit,
    queue: &airship_engine::delivery::Queue,
    decisions: &[airship_engine::decisions::Decision],
    submitted: Option<u64>,
    last_sent: u64,
) -> u64 {
    use airship_engine::decisions::Asker;
    let mut nudged = last_sent;
    let mut changed = 0;
    for message in &queue.messages {
        let Some(at) = message
            .delivered_at
            .filter(|_| message.status == "delivered")
        else {
            continue;
        };
        let timed = message.tick.as_deref().is_some_and(native::timed_check);
        let latest = if timed { &mut nudged } else { &mut changed };
        *latest = at.max(*latest);
    }
    let answers = decisions.iter().filter(|decision| {
        decision.delivered
            && matches!(&decision.input.asker, Asker::Unit { unit }
                if *unit == owner.id || *unit == owner.name)
    });
    let typed = submitted.filter(|at| *at > nudged.saturating_add(NUDGE_ECHO_SECONDS));
    answers
        .filter_map(|decision| decision.delivered_at)
        .chain(typed)
        .fold(changed, u64::max)
}

pub(in crate::service) async fn nudge_activity(
    service: &Service,
    units: &[Unit],
    owners: &[(&Unit, Option<u64>)],
    last_sent: &Value,
) -> Result<Value, ErrorRecord> {
    let mut activity = json!({});
    if owners.is_empty() {
        return Ok(activity);
    }
    let decisions = delivery::decisions(service).await?;
    for &(owner, submitted) in owners {
        let queue = delivery::queue(service, &owner.id).await?;
        let sent = last_sent[&owner.name].as_u64().unwrap_or(0);
        activity[&owner.id] = json!({
            "changed_at":changed_at(owner, &queue, &decisions, submitted, sent),
            "lanes":lanes_fingerprint(units, &owner.id)?
        });
    }
    Ok(activity)
}

pub(in crate::service) async fn completion_input(
    service: &Service,
    units: &[Unit],
    applicable: &[&Unit],
    cursor: &mut usize,
) -> Result<Value, ErrorRecord> {
    let owners: BTreeSet<_> = applicable.iter().map(|u| u.id.as_str()).collect();
    let rows = completion_rows(service, units, &owners, cursor, false).await?;
    let recipients = applicable
        .iter()
        .filter(|unit| rows.iter().any(|lane| lane["parent"] == unit.id))
        .map(|unit| json!({"unit_id":unit.id,"name":unit.name,"role":unit.spec.role}))
        .collect::<Vec<_>>();
    Ok(json!({"units":recipients,"all":{"hosts":[{"id":service.host,"units":rows}]}}))
}

pub(super) async fn completion_rows(
    service: &Service,
    units: &[Unit],
    owners: &BTreeSet<&str>,
    cursor: &mut usize,
    forwarded: bool,
) -> Result<Vec<Value>, ErrorRecord> {
    let mut rows = vec![];
    let mut page = engine_units::lineage::reportable(units, owners)
        .into_iter()
        .skip(*cursor)
        .take(129)
        .collect::<Vec<_>>();
    *cursor = if page.len() > 128 { *cursor + 128 } else { 0 };
    page.truncate(128);
    for chunk in page.chunks(8) {
        let request = Request::Completions {
            units: chunk.iter().map(|lane| lane.id.clone()).collect(),
            forwarded,
        };
        let Reply::Completions(results) = session_ops::request(&service.writer, request)
            .await
            .map_err(failure)?
        else {
            return Err(error("internal", "missing completion batch"));
        };
        for &lane in chunk {
            let Some(saved) = results.get(&lane.launch_id) else {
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
            rows.push(json!({
                "task":task,"unit_id":lane.id,"launch_id":lane.launch_id,"name":lane.name,
                "parent":lane.spec.parent,"role":lane.spec.role,"result":result
            }));
        }
    }
    Ok(rows)
}

pub(in crate::service) async fn notification_channels(
    service: &Service,
) -> Result<(), ErrorRecord> {
    use airship_engine::notifications::{self, Reply, Request};
    notifications::request(&service.writer, Request::Escalate)
        .await
        .map_err(storage_error)?;
    let raw = units::raw_config(&service.home)?;
    for _ in 0..16 {
        let Reply::Claimed(Some((event, seen))) =
            notifications::request(&service.writer, Request::Claim)
                .await
                .map_err(storage_error)?
        else {
            break;
        };
        let home = service.home.clone();
        let config = raw["notify"].clone();
        let seq = event["seq"]
            .as_u64()
            .ok_or_else(|| error("internal", "notification sequence unavailable"))?;
        let delivered = tokio::task::spawn_blocking(move || {
            notifications::channels::deliver(&home, &event, &config, seen, now())
        })
        .await
        .is_ok_and(|result| result.is_ok());
        notifications::request(&service.writer, Request::Finish { seq, delivered })
            .await
            .map_err(storage_error)?;
        if !delivered {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let logs = service.home.join("logs");
            if logs.is_dir()
                && let Ok(mut log) = std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .mode(0o600)
                    .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
                    .open(logs.join("airship.log"))
            {
                let _ = writeln!(
                    log,
                    "notification {seq}: channel delivery failed or is unknown"
                );
            }
        }
    }
    Ok(())
}

pub(in crate::service) async fn framework_hook(
    service: &Service,
    framework: &airship_engine::framework::Framework,
    pointer: &str,
    hook: &str,
    id: &str,
    input: Value,
    timeout: u64,
) -> Result<Value, ErrorRecord> {
    let Some(entry) = framework
        .entry_point(pointer)
        .map_err(|failure| error(&failure.code, failure.message))?
    else {
        return Ok(json!({}));
    };
    let context = super::super::framework::context(&service.home, &service.host, None)?;
    let writer = service.writer.clone();
    let cancelled = service.stop.subscribe();
    let label = framework.document["name"]
        .as_str()
        .unwrap_or("framework")
        .to_owned();
    let hook = hook.to_owned();
    let id = id.to_owned();
    let framework_identity = framework.identity.clone();
    let settings = framework.values.clone();
    tokio::task::spawn_blocking(move || {
        super::super::framework::dispatch(&writer,&context,super::super::framework::Hook {entry:&entry,hook:&hook,id:&id,job_id:format!("helper-{}",engine_units::new_launch_id().map_err(storage_error)?),request:json!({"api":1,"hook":hook,"id":id,"now":now(),"sleeps":airship_engine::awake::intervals(),"dry_run":false,"core":{"version":env!("CARGO_PKG_VERSION")},"framework":{"identity":framework_identity},"settings":settings,"input":input}),scope:identity::CallbackScope {framework_label:label,served:None},restrictions:identity::Restrictions {read_only:true,..Default::default()},timeout:Duration::from_secs(timeout.clamp(1,300)),cancelled}).map(super::super::framework::Outcome::value)
    }).await.map_err(|_|error("internal","framework tick worker failed"))?
}

pub(super) async fn framework_due(
    service: &Service,
    framework: &airship_engine::framework::Framework,
    hook: &str,
    id: &str,
    interval: u64,
) -> Result<bool, ErrorRecord> {
    use airship_engine::framework::jobs::{self, Reply, Request};
    Ok(matches!(
        jobs::request(
            &service.writer,
            Request::Due {
                framework: framework.identity.clone(),
                hook: hook.into(),
                hook_id: id.into(),
                interval
            }
        )
        .await
        .map_err(storage_error)?,
        Reply::Due(true)
    ))
}

pub(super) async fn framework_pass(
    service: &Service,
    dry_run: bool,
    actions: &mut Vec<Value>,
    cursor: &mut (usize, (usize, usize)),
) -> Result<(), ErrorRecord> {
    let snapshot = units::snapshot(service).await?;
    let framework = match load_framework(service, None) {
        Ok(framework) => framework,
        Err(failure) => {
            actions.push(json!({"step":"framework","result":"skipped","error":failure}));
            return Ok(());
        }
    };
    let checks = framework.document["ticks"]["checks"]
        .as_array()
        .into_iter()
        .flatten();
    let applies = |check: &Value, unit: &Unit| {
        airship_engine::tick::framework::applies(
            &check["applies_to"],
            unit.spec
                .runner
                .as_ref()
                .and_then(|runner| runner.specification["role"].as_str())
                .unwrap_or(&unit.spec.role),
            &unit.spec.role,
        )
    };
    let mut candidates = Vec::new();
    let mut ready = BTreeMap::new();
    let min_gap = framework.document["ticks"]["min_gap_minutes"]
        .as_u64()
        .unwrap_or(20)
        .saturating_mul(60);
    let mut last_sent = json!({});
    let mut submitted = Vec::new();
    let mut activity = None;
    for unit in snapshot
        .units
        .iter()
        .filter(|unit| unit.closed.is_none() && unit.phase == "live")
    {
        if !checks
            .clone()
            .any(|check| check["enabled"] != false && applies(check, unit))
        {
            continue;
        }
        let state = state(service, &unit.id).await?;
        if state.disabled
            || state.refresh.is_some()
            || engine_units::move_hooks::moving(&service.writer, &unit.id)
                .await
                .map_err(storage_error)?
        {
            continue;
        }
        last_sent[&unit.name] = json!(state.framework_sent_at);
        candidates.push(unit);
        if let Ok((reason, projection)) = delivery::gate(service, unit).await
            && reason.is_empty()
        {
            submitted.push((unit, projection.data["submitted_at"].as_u64()));
            let mut public = engine_units::public_unit(unit);
            let observed = &projection.data["observation"];
            if let Some(activity) = observed["activity"].as_str() {
                public["activity"] = json!(activity);
                public["since"] = observed["since"].clone();
            }
            ready.insert(&unit.id, public);
        }
    }
    let mut sent = std::collections::BTreeSet::new();
    let time = if dry_run {
        "00:00".into()
    } else {
        message_time(service).await
    };
    for (index, check) in checks.enumerate() {
        if check["enabled"] == false {
            continue;
        }
        let Some(id) = check["id"].as_str() else {
            continue;
        };
        let completion = native::completion_check(check);
        let interval = check["every_minutes"]
            .as_u64()
            .unwrap_or(10)
            .saturating_mul(60)
            .max(if completion { 60 } else { 0 });
        if !framework_due(service, &framework, "tick.check", id, interval).await? {
            continue;
        }
        if completion && !dry_run {
            super::completions::forward(service, &snapshot.units, &mut cursor.1, actions).await?;
        }
        let feedback = native::feedback_check(check);
        let applicable = candidates
            .iter()
            .copied()
            .filter(|unit| {
                let last = last_sent[&unit.name].as_u64().unwrap_or(0);
                !(completion || feedback)
                    || !sent.contains(&unit.id)
                        && (last == 0 || now() >= last.saturating_add(min_gap))
            })
            .filter(|unit| applies(check, unit) && (completion || ready.contains_key(&unit.id)))
            .collect::<Vec<_>>();
        if dry_run {
            actions.push(json!({"step":"framework","check":id,"result":"planned","units":applicable.iter().map(|unit|&unit.name).collect::<Vec<_>>()}));
            continue;
        }
        let mut input = if completion {
            completion_input(service, &snapshot.units, &applicable, &mut cursor.0).await?
        } else if native::gate_check(check) {
            gate_input(
                service,
                &snapshot.units,
                &applicable,
                &framework,
                &last_sent,
            )
            .await?
        } else {
            let public = applicable
                .iter()
                .map(|unit| &ready[&unit.id])
                .collect::<Vec<_>>();
            let mut all = snapshot
                .units
                .iter()
                .filter(|unit| unit.closed.is_none())
                .map(engine_units::public_unit)
                .collect::<Vec<_>>();
            if feedback {
                let known = framework_snapshot(service, &framework).await?;
                all = followed(&snapshot.units, &known["units"], now());
            }
            json!({"units":public,"all":{"hosts":[{"id":service.host,"units":all}]},"last_sent":last_sent})
        };
        if native::timed_check(id) {
            if activity.is_none() {
                let found = nudge_activity(service, &snapshot.units, &submitted, &last_sent);
                activity = Some(found.await?);
            }
            input["activity"] = json!(activity);
        }
        let result = framework_hook(
            service,
            &framework,
            &format!("/ticks/checks/{index}/exec"),
            "tick.check",
            id,
            input,
            check["timeout_s"].as_u64().unwrap_or(60),
        )
        .await;
        let result = match result {
            Ok(result) => result,
            Err(failure) => {
                actions
                    .push(json!({"step":"framework","check":id,"result":"failed","error":failure}));
                continue;
            }
        };
        if result["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|action| engine_units::answer_forgery(action["text"].as_str().unwrap_or_default()))
        {
            airship_engine::framework::jobs::request(
                &service.writer,
                airship_engine::framework::jobs::Request::CheckFailure {
                    framework: framework.identity.clone(),
                    check: id.into(),
                    code: "answer_forgery".into(),
                },
            )
            .await
            .map_err(storage_error)?;
            actions.push(
                json!({"step":"framework","check":id,"result":"skipped","detail":"answer forgery"}),
            );
            continue;
        }
        if result["error"].is_string() {
            airship_engine::notifications::request(
                &service.writer,
                airship_engine::notifications::Request::Emit(
                    airship_engine::notifications::Event {
                        kind: airship_engine::notifications::Kind::FrameworkError,
                        unit: None,
                        title: format!("Framework check {id} failed"),
                        body: result["error"].as_str().unwrap_or_default().into(),
                        key: format!("fwerr:{id}:{}", now() / 86400),
                        data: json!({"check":id}),
                    },
                ),
            )
            .await
            .map_err(storage_error)?;
            continue;
        }
        for action in result["actions"].as_array().into_iter().flatten() {
            let Some(unit) = applicable.iter().find(|unit| {
                if completion {
                    return action["unit_id"] == unit.id && action["unit"] == unit.name;
                }
                action["unit"].as_str().is_some_and(|name| {
                    name == unit.name
                        || name == unit.id
                        || name == format!("{}:{}", unit.host, unit.name)
                })
            }) else {
                continue;
            };
            let text = action["text"].as_str().unwrap_or_default();
            if engine_units::answer_forgery(text) {
                continue;
            }
            if action["kind"] == "notify" {
                airship_engine::notifications::request(
                    &service.writer,
                    airship_engine::notifications::Request::Emit(
                        airship_engine::notifications::Event {
                            kind: airship_engine::notifications::Kind::Framework,
                            unit: Some(unit.name.clone()),
                            title: format!("{{unit}}: {id}"),
                            body: text.into(),
                            key: format!(
                                "fw:{id}:{}:{}",
                                unit.name,
                                action["key"].as_str().unwrap_or(id)
                            ),
                            data: json!({"check":id}),
                        },
                    ),
                )
                .await
                .map_err(storage_error)?;
                continue;
            }
            if action["kind"].as_str().is_some_and(|kind| kind != "send") || sent.contains(&unit.id)
            {
                continue;
            }
            let Some(message) = airship_engine::tick::framework::message(text, &time, id) else {
                continue;
            };
            if !completion
                && !delivery::gate(service, unit)
                    .await
                    .is_ok_and(|(reason, _)| reason.is_empty())
            {
                continue;
            }
            let completions: Vec<(String, String)> = if completion {
                serde_json::from_value(action["completions"].clone()).unwrap_or_default()
            } else {
                vec![]
            };
            if completion && completions.is_empty() {
                continue;
            }
            let nudge: Option<engine_units::lane::Nudge> =
                serde_json::from_value(action["nudge"].clone()).ok();
            let finding = if native::timed_check(id) && action["seen"].is_object() {
                Some(airship_engine::framework::jobs::Finding {
                    framework: framework.identity.clone(),
                    check: id.into(),
                    key: unit.id.clone(),
                    seen: action["seen"].clone(),
                })
            } else {
                nudge.as_ref().filter(|_| feedback).map(|nudge| {
                    airship_engine::framework::jobs::Finding {
                        framework: framework.identity.clone(),
                        check: id.into(),
                        key: nudge.url.clone(),
                        seen: action["seen"].clone(),
                    }
                })
            };
            let send = airship_engine::delivery::FrameworkMessage {
                check: id.into(),
                min_gap,
                completions,
                nudge,
                finding,
            };
            match send_framework(service, unit, &message, send).await {
                Ok((_, Some(receipt))) => {
                    sent.insert(unit.id.clone());
                    last_sent[&unit.name] = json!(now());
                    if let Some(operation) = receipt.delivery
                        && let Err(failure) = delivery::run_job(service, &operation).await
                    {
                        actions.push(json!({"unit":unit.name,"step":"framework","check":id,
                            "result":"unconfirmed","operation":operation,"error":failure}));
                    }
                }
                Ok(_) => {}
                Err(failure) => actions.push(
                    json!({"unit":unit.name,"step":"framework","check":id,"result":"dropped","error":failure})
                ),
            }
        }
    }
    if dry_run {
        if !framework.document["status"]["exec"].is_null() {
            actions.push(json!({"step":"status","result":"planned"}));
        }
    } else {
        collect_status(service).await?;
    }
    Ok(())
}

pub(super) async fn send_framework(
    service: &Service,
    unit: &Unit,
    text: &str,
    send: airship_engine::delivery::FrameworkMessage,
) -> DispatchResult {
    let mut caller = service_caller(service)?;
    let key = RequestKey::generate(now()).map_err(storage_error)?;
    let mut invocation = send_invocation(unit, text, !send.completions.is_empty());
    invocation
        .arguments
        .insert("launch_id".into(), json!(unit.launch_id));
    invocation.arguments.insert(
        "conversation_revision".into(),
        json!(unit.conversation_revision.to_string()),
    );
    let request = airship_protocol::ipc::RequestKey {
        random: key.random,
        issued_at: key.issued_at,
    };
    delivery::dispatch_with_framework(service, &mut caller, &invocation, Some(request), Some(send))
        .await
}

pub(super) async fn message_time(service: &Service) -> String {
    let mut time = "00:00".to_owned();
    let home = service.home.clone();
    if let Ok(Ok(output)) = tokio::task::spawn_blocking(move || {
        session_ops::run_command(
            Path::new("/bin/date"),
            &["+%H:%M".into()],
            &home,
            Duration::from_secs(1),
        )
    })
    .await
        && output.status.success()
    {
        time = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    }
    time
}
