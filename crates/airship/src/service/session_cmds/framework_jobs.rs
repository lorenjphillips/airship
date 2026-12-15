use super::*;
use airship_framework_default::native;
use engine_units::Unit;
use std::collections::BTreeMap;

pub(in crate::service) fn tick_candidate(
    unit: &Unit,
    projection: &airship_engine::observations::Projection,
) -> Value {
    let mut public = engine_units::public_unit(unit);
    let observed = &projection.data["observation"];
    if let Some(activity) = observed["activity"].as_str() {
        public["activity"] = json!(activity);
        public["since"] = observed["since"].clone();
    }
    public
}

pub(in crate::service) async fn completion_input(
    service: &Service,
    units: &[Unit],
    applicable: &[&Unit],
) -> Result<Value, ErrorRecord> {
    let mut owners: BTreeMap<_, usize> = applicable
        .iter()
        .map(|unit| (unit.id.as_str(), 0))
        .collect();
    let mut rows = vec![];
    for lane in units.iter().filter(|lane| {
        lane.closed.is_none() && lane.spec.role == "lane" && lane.spec.runner.is_some()
    }) {
        let Some(count) = lane
            .spec
            .parent
            .as_deref()
            .and_then(|owner| owners.get_mut(owner))
        else {
            continue;
        };
        if *count >= native::COMPLETION_BATCH
            || state(service, &lane.id).await?.reported_launch.as_ref() == Some(&lane.launch_id)
        {
            continue;
        }
        let mut public = engine_units::public_unit(lane);
        if engine_units::plain::is_plain(&lane.spec) {
            if super::super::lane_run::decorate(service, lane, &mut public).is_err() {
                continue;
            }
        } else if let Some(result) = super::super::runners::completion(service, lane).await? {
            public["result"] = result;
        }
        let Some(result) = native::completion_result(&public["result"]) else {
            continue;
        };
        rows.push(json!({
            "unit_id":lane.id,"launch_id":lane.launch_id,"name":lane.name,
            "parent":lane.spec.parent,"role":lane.spec.role,"result":result,"reported":false
        }));
        *count += 1;
        if rows.len() >= 128 {
            break;
        }
    }
    let recipients = applicable
        .iter()
        .filter(|unit| owners.get(unit.id.as_str()).is_some_and(|count| *count > 0))
        .map(|unit| json!({"name":unit.name,"role":unit.spec.role,"unit_id":unit.id}))
        .collect::<Vec<_>>();
    Ok(json!({"units":recipients,"all":{"hosts":[{"id":service.host,"units":rows}]}}))
}

pub(in crate::service) async fn notification_channels(
    service: &Service,
) -> Result<(), ErrorRecord> {
    use airship_engine::notifications::{self, Reply, Request};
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
        super::super::framework::dispatch(&writer,&context,super::super::framework::Hook {entry:&entry,hook:&hook,id:&id,job_id:format!("helper-{}",engine_units::new_launch_id().map_err(storage_error)?),request:json!({"api":1,"hook":hook,"id":id,"now":now(),"dry_run":false,"core":{"version":env!("CARGO_PKG_VERSION")},"framework":{"identity":framework_identity},"settings":settings,"input":input}),scope:identity::CallbackScope {framework_label:label,served:None},restrictions:identity::Restrictions {read_only:true,..Default::default()},timeout:Duration::from_secs(timeout.clamp(1,300)),cancelled}).map(super::super::framework::Outcome::value)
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
) -> Result<(), ErrorRecord> {
    let snapshot = units::snapshot(service).await?;
    let framework = match load_framework(service, None) {
        Ok(framework) => framework,
        Err(failure) => {
            actions.push(json!({"step":"framework","result":"skipped","error":failure}));
            return Ok(());
        }
    };
    let mut candidates = Vec::new();
    let mut ready = BTreeMap::new();
    let min_gap = framework.document["ticks"]["min_gap_minutes"]
        .as_u64()
        .unwrap_or(20)
        .saturating_mul(60);
    let mut last_sent = json!({});
    for unit in snapshot
        .units
        .iter()
        .filter(|unit| unit.closed.is_none() && unit.phase == "live")
    {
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
        if let Ok((reason, projection)) = delivery::gate(service, unit).await
            && reason.is_empty()
        {
            candidates.push(unit);
            ready.insert(&unit.id, tick_candidate(unit, &projection));
        }
    }
    let mut sent = std::collections::BTreeSet::new();
    let mut time = "00:00".to_owned();
    if !dry_run {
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
    }
    for (index, check) in framework.document["ticks"]["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if check["enabled"] == false {
            continue;
        }
        let Some(id) = check["id"].as_str() else {
            continue;
        };
        let interval = check["every_minutes"]
            .as_u64()
            .unwrap_or(10)
            .saturating_mul(60);
        if !framework_due(service, &framework, "tick.check", id, interval).await? {
            continue;
        }
        let completion = native::completion_check(check);
        let applicable = candidates
            .iter()
            .copied()
            .filter(|unit| {
                !completion
                    || !sent.contains(&unit.id)
                        && now()
                            >= last_sent[&unit.name]
                                .as_u64()
                                .unwrap_or(0)
                                .saturating_add(min_gap)
            })
            .filter(|unit| {
                airship_engine::tick::framework::applies(
                    &check["applies_to"],
                    unit.spec
                        .runner
                        .as_ref()
                        .and_then(|runner| runner.specification["role"].as_str())
                        .unwrap_or(&unit.spec.role),
                    &unit.spec.role,
                )
            })
            .collect::<Vec<_>>();
        if dry_run {
            actions.push(json!({"step":"framework","check":id,"result":"planned","units":applicable.iter().map(|unit|&unit.name).collect::<Vec<_>>()}));
            continue;
        }
        let input = if completion {
            completion_input(service, &snapshot.units, &applicable).await?
        } else {
            let public = applicable
                .iter()
                .map(|unit| &ready[&unit.id])
                .collect::<Vec<_>>();
            let all = snapshot
                .units
                .iter()
                .filter(|unit| unit.closed.is_none())
                .map(engine_units::public_unit)
                .collect::<Vec<_>>();
            json!({"units":public,"all":{"hosts":[{"id":service.host,"units":all}]},"last_sent":last_sent})
        };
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
                        kind: "framework_error".into(),
                        level: "normal".into(),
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
                            kind: "framework".into(),
                            level: "normal".into(),
                            unit: Some(unit.name.clone()),
                            title: format!("{}: {id}", unit.name),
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
            if !delivery::gate(service, unit)
                .await
                .is_ok_and(|(reason, _)| reason.is_empty())
            {
                continue;
            }
            let completions = if completion {
                let Ok(batch) =
                    serde_json::from_value::<Vec<(String, String)>>(action["completions"].clone())
                else {
                    continue;
                };
                if batch.is_empty() {
                    continue;
                }
                batch
            } else {
                vec![]
            };
            let mut caller = service_caller(service)?;
            let key = RequestKey::generate(now()).map_err(storage_error)?;
            let mut invocation = send_invocation(unit, &message, false);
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
            let send = airship_engine::delivery::FrameworkMessage {
                min_gap,
                completions,
            };
            let delivery = delivery::dispatch_with_framework(
                service,
                &mut caller,
                &invocation,
                Some(request),
                Some(send),
            )
            .await;
            match delivery {
                Ok((_, Some(receipt))) => {
                    sent.insert(unit.id.clone());
                    if let Some(operation) = receipt.delivery {
                        delivery::run_job(service, &operation).await?;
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
