use super::*;
use airship_engine::{
    config::document::Document,
    host::metrics::{self, Metrics},
    placement::{self, Candidate, Capacity, Requirements},
};
use std::collections::{BTreeMap, BTreeSet};

fn strings(value: &Value) -> BTreeSet<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(String::from)
        .collect()
}

fn capacity(config: &Value, used: u64, reserved: u64, heavy_used: u64) -> Capacity {
    Capacity {
        slots: config["slots"].as_u64().unwrap_or(2),
        used,
        reserved,
        heavy_slots: config["heavy_slots"].as_u64().unwrap_or(1),
        heavy_used,
        accepts: config.get("accepts").map(strings).unwrap_or_else(|| {
            BTreeSet::from(["agent".into(), "lane".into(), "orchestrator".into()])
        }),
        tags: strings(&config["tags"]),
        min_free_pct: config["min_free_pct"].as_f64().unwrap_or(10.0),
        min_disk_gb: config["min_disk_gb"].as_f64().unwrap_or(5.0),
    }
}

pub(super) async fn local(service: &Service) -> Result<Candidate, ErrorRecord> {
    local_with_metrics(service, metrics::collect(&service.home).await).await
}

async fn local_with_metrics(service: &Service, metrics: Metrics) -> Result<Candidate, ErrorRecord> {
    let document = Document::load(&service.home)?;
    let reply =
        airship_engine::units::request(&service.writer, airship_engine::units::Request::Capacity)
            .await
            .map_err(storage_error)?;
    let airship_engine::units::Reply::Capacity {
        used,
        reserved,
        heavy_used,
    } = reply
    else {
        return Err(error("internal", "unexpected capacity reply"));
    };
    Ok(Candidate {
        host: service.host.clone(),
        capacity: Some(capacity(
            &document.raw["hosts"][&service.host],
            used,
            reserved,
            heavy_used,
        )),
        metrics,
        reasons: Vec::new(),
    })
}

pub(super) async fn publish(service: &Service, data: &mut Value) -> Result<(), ErrorRecord> {
    static METRICS: tokio::sync::Mutex<Option<(PathBuf, tokio::time::Instant, Metrics)>> =
        tokio::sync::Mutex::const_new(None);
    let metrics = {
        let mut cached = METRICS.lock().await;
        if let Some((home, sampled, metrics)) = cached.as_ref()
            && home == &service.home
            && sampled.elapsed() < Duration::from_secs(30)
        {
            metrics.clone()
        } else {
            let metrics = metrics::collect(&service.home).await;
            *cached = Some((
                service.home.clone(),
                tokio::time::Instant::now(),
                metrics.clone(),
            ));
            metrics
        }
    };
    let candidate = local_with_metrics(service, metrics).await?;
    let capacity = candidate
        .capacity
        .ok_or_else(|| error("internal", "local capacity missing"))?;
    data["metrics"] = json!(candidate.metrics);
    data["capacity"] = json!(&capacity);
    data["capacity"]["available"] = json!(capacity.available());
    data["capacity"]["heavy_available"] =
        json!(capacity.heavy_slots.saturating_sub(capacity.heavy_used));
    data["version"] = json!(env!("CARGO_PKG_VERSION"));
    data["move_api"] = json!(airship_protocol::MOVE_API);
    let document = Document::load(&service.home)?;
    data["label"] = document.raw["hosts"][&service.host]["label"]
        .as_str()
        .map_or_else(|| json!(service.host), |label| json!(label));
    data["permissions"] = document.raw["hosts"][&service.host]["permissions"].clone();
    Ok(())
}

fn framework(home: &Path, raw: &Value) -> airship_engine::framework::Framework {
    let mut loader = airship_engine::framework::Loader::new(home);
    loader.native_modes = airship_framework_default::NATIVE_MODES
        .iter()
        .copied()
        .collect();
    loader.bundled = airship_framework_default::RESOURCES
        .iter()
        .map(|resource| (resource.path, resource.bytes))
        .collect();
    loader.setting_overrides = raw["framework_settings"].clone();
    loader.active(
        raw["framework"].as_str().unwrap_or("default"),
        &raw["framework_overrides"],
    )
}

pub(super) fn requirements(
    home: &Path,
    invocation: &Invocation,
) -> Result<Requirements, ErrorRecord> {
    let raw = Document::load(home)?.raw;
    let active = framework(home, &raw);
    let lane = invocation.command == CommandId::LaneRun;
    let requested = if lane {
        "lane"
    } else {
        text(invocation, "role")
    };
    let requested = if requested.is_empty() {
        "agent"
    } else {
        requested
    };
    let role = if lane {
        None
    } else {
        active.roles.get(requested)
    };
    if let Some(failure) = active
        .failure
        .as_ref()
        .filter(|_| invocation.command == CommandId::Lane || role.is_some())
    {
        return Err(error(&failure.code, &failure.message));
    }
    if !lane && role.is_none() && !["agent", "lane", "orchestrator"].contains(&requested) {
        return Err(error("role_not_found", "unknown framework role"));
    }
    let kind = role.map_or(requested, |role| role.kind.as_str());
    let mut request = Requirements {
        role: kind.into(),
        weight: invocation
            .arguments
            .get("weight")
            .and_then(Value::as_str)
            .or_else(|| {
                role.and_then(|role| role.fields.get("weight"))
                    .and_then(Value::as_str)
            })
            .map(String::from),
        tags: role
            .map(|role| strings(&role.fields.get("needs").unwrap_or(&Value::Null)["host_tags"]))
            .unwrap_or_default(),
        ..Requirements::default()
    };
    if kind == "lane" {
        request.excluded_tags.insert("operator".into());
    }
    Ok(request)
}

fn remote(
    host: &str,
    envelope: airship_protocol::public::Envelope,
) -> Result<Candidate, ErrorRecord> {
    if !envelope.ok {
        return Err(envelope
            .error
            .unwrap_or_else(|| error("delegation_invalid", "host status failed without error")));
    }
    let row = envelope.data["hosts"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == host))
        .ok_or_else(|| error("delegation_invalid", "host omitted capacity status"))?;
    if row["reachable"] == false || !row["error"].is_null() {
        return Err(error("unreachable", "host status is unavailable"));
    }
    let capacity: Capacity = serde_json::from_value(row["capacity"].clone())
        .map_err(|_| error("delegation_invalid", "host returned invalid capacity"))?;
    let metrics: Metrics = serde_json::from_value(row["metrics"].clone())
        .map_err(|_| error("delegation_invalid", "host returned invalid metrics"))?;
    Ok(Candidate {
        host: host.into(),
        capacity: Some(capacity),
        metrics,
        reasons: Vec::new(),
    })
}

pub(super) async fn candidates(
    service: &Service,
    caller: &mut VerifiedCaller,
    exclude: Option<&str>,
    evacuate: bool,
) -> Result<Vec<Candidate>, ErrorRecord> {
    let document = Document::load(&service.home)?;
    let config = Config::load(&service.home)?;
    let mut candidates = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    for host in config.hosts {
        if exclude == Some(host.as_str()) {
            continue;
        }
        if evacuate && document.raw["hosts"][&host]["evacuate_target"] == false {
            candidates.push(Candidate {
                host,
                capacity: None,
                metrics: Metrics::default(),
                reasons: vec!["host is not an evacuation target".into()],
            });
            continue;
        }
        let result = if host == service.host {
            local(service).await
        } else {
            let probe = Invocation {
                command: CommandId::Status,
                arguments: [("brief".into(), json!(true))].into_iter().collect(),
                options: [("host".into(), json!(host))].into_iter().collect(),
            };
            let key = RequestKey::generate(now()).map_err(storage_error)?;
            let (accepted, _unused) = tokio::sync::mpsc::channel(1);
            match tokio::time::timeout_at(
                deadline.min(tokio::time::Instant::now() + Duration::from_secs(3)),
                bridge::forward(
                    service,
                    caller,
                    probe,
                    airship_protocol::ipc::RequestKey {
                        random: key.random,
                        issued_at: key.issued_at,
                    },
                    &host,
                    None,
                    accepted,
                ),
            )
            .await
            {
                Ok(Ok(Message::Reply { envelope, .. })) => remote(&host, envelope),
                Ok(Ok(_)) => Err(error("delegation_invalid", "invalid host status reply")),
                Ok(Err(failure)) => Err(failure),
                Err(_) => Err(error("unreachable", "host capacity probe timed out")),
            }
        };
        candidates.push(result.unwrap_or_else(|failure| Candidate {
            host,
            capacity: None,
            metrics: Metrics::default(),
            reasons: vec![format!("{}: {}", failure.code, failure.message)],
        }));
    }
    Ok(candidates)
}

pub(super) fn choose(
    candidates: &[Candidate],
    requirements: &Requirements,
) -> Result<String, ErrorRecord> {
    placement::select(candidates, requirements).map_err(|hosts| {
        let mut failure = error("no_capacity", "no host satisfies placement requirements");
        failure.hint = Some("Free a slot or restore host memory/disk capacity, then retry --host auto".into());
        failure.details = json!({"hosts":hosts,"capacity":candidates.iter().filter_map(|host|host.capacity.as_ref().map(|capacity|(host.host.clone(),capacity))).collect::<BTreeMap<_,_>>()});
        failure
    })
}

pub(super) async fn select(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> Result<String, ErrorRecord> {
    let request = requirements(&service.home, invocation)?;
    choose(&candidates(service, caller, None, false).await?, &request)
}

pub(super) async fn admit(
    service: &Service,
    role: &str,
    weight: Option<&str>,
) -> Result<(), ErrorRecord> {
    let mut request = Requirements {
        role: role.into(),
        weight: weight.map(String::from),
        ..Requirements::default()
    };
    if role == "lane" {
        request.excluded_tags.insert("operator".into());
    }
    choose(&[local(service).await?], &request).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_status_requires_matching_host_and_complete_capacity() {
        let valid = json!({"hosts":[{"id":"box-a","reachable":true,"capacity":capacity(&json!({}),1,1,1),"metrics":{"mem_free_pct":40.0,"disk_free_gb":20.0}}]});
        let envelope = Envelope::success("status", "box-a", valid);
        assert!(remote("box-a", envelope.clone()).is_ok());
        assert!(remote("box-b", envelope).is_err());
        assert!(
            remote(
                "box-a",
                Envelope::success(
                    "status",
                    "box-a",
                    json!({"hosts":[{"id":"box-a","capacity":{},"metrics":{}}]})
                )
            )
            .is_err()
        );
    }

    #[test]
    fn refused_candidates_report_all_reasons_and_operator_lane_policy() {
        let candidate = Candidate {
            host: "box-a".into(),
            capacity: Some(capacity(&json!({"tags":["operator"],"slots":2}), 0, 0, 0)),
            metrics: Metrics {
                mem_free_pct: Some(50.0),
                disk_free_gb: Some(20.0),
                ..Metrics::default()
            },
            reasons: Vec::new(),
        };
        let lane = Requirements {
            role: "lane".into(),
            excluded_tags: BTreeSet::from(["operator".into()]),
            ..Requirements::default()
        };
        let refused = choose(&[candidate.clone()], &lane).err();
        assert!(refused.is_some_and(|failure| failure.code == "no_capacity"
            && failure.details["hosts"]["box-a"] == json!(["excluded host tag: operator"])));
        assert!(
            choose(
                &[candidate],
                &Requirements {
                    role: "agent".into(),
                    ..Requirements::default()
                }
            )
            .is_ok()
        );
        assert_eq!(capacity(&json!({"slots":4}), 1, 2, 0).available(), 1);
    }
}

fn moving_requirements(
    home: &Path,
    unit: &airship_engine::units::Unit,
) -> Result<Requirements, ErrorRecord> {
    let document = Document::load(home)?;
    let active = framework(home, &document.raw);
    let role = unit
        .spec
        .tags
        .get("role")
        .and_then(|role| active.roles.get(role));
    let mut request = Requirements {
        role: unit.spec.role.clone(),
        weight: unit.spec.weight.clone(),
        tags: role
            .map(|role| strings(&role.fields.get("needs").unwrap_or(&Value::Null)["host_tags"]))
            .unwrap_or_default(),
        ..Requirements::default()
    };
    if request.role == "lane" {
        request.excluded_tags.insert("operator".into());
    }
    Ok(request)
}

pub(super) async fn move_target(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> Result<(String, Value), ErrorRecord> {
    let target = text(invocation, "target");
    let target = target
        .strip_prefix(&format!("{}:", service.host))
        .unwrap_or(target);
    let unit = units::snapshot(service)
        .await?
        .units
        .into_iter()
        .find(|unit| unit.closed.is_none() && (unit.name == target || unit.id == target))
        .ok_or_else(|| error("unit_not_found", "move target is unavailable"))?;
    let request = moving_requirements(&service.home, &unit)?;
    let candidates = candidates(service, caller, Some(&service.host), false).await?;
    let host = choose(&candidates, &request)?;
    let considered: Vec<_> = candidates.iter().map(|candidate| {
        let why = placement::assess(candidate, &request);
        json!({"host":candidate.host,"verdict":if why.is_empty(){"ok"}else{"fail"},"headline":if why.is_empty(){"Capacity available".into()}else{why.join("; ")}})
    }).collect();
    Ok((host, json!(considered)))
}

pub(super) async fn move_check(
    service: &Service,
    caller: &mut VerifiedCaller,
    unit: &airship_engine::units::Unit,
    invocation: &Invocation,
    source: Value,
) -> Result<Value, ErrorRecord> {
    let request = moving_requirements(&service.home, unit)?;
    let candidates = candidates(service, caller, Some(&service.host), false).await?;
    let mut hosts = BTreeMap::new();
    for candidate in &candidates {
        let why = placement::assess(candidate, &request);
        let capacity_passes = why.is_empty();
        let headline = if capacity_passes {
            "Destination has capacity and an enrolled move channel".into()
        } else {
            why.join("; ")
        };
        hosts.insert(candidate.host.clone(), json!({"verdict":if capacity_passes{"ok"}else{"fail"},"headline":headline,"lands_at":null,"checks":[{"id":"dest.capacity","level":if capacity_passes{"pass"}else{"fail"},"title":if capacity_passes{"Destination has capacity".into()}else{why.join("; ")}}, {"id":"dest.transport","level":"pass","title":"Move host operations use the enrolled service channel"}]}));
    }
    if text(invocation, "to") == "all" {
        return Ok(
            json!({"unit":unit.name,"from":service.host,"source":{"checks":source["checks"]},"hosts":hosts}),
        );
    }
    let mut report = source;
    report["verdict"] = source_verdict(&report);
    if let Some(checks) = report["checks"].as_array_mut() {
        checks.retain(|check| check["id"] != "dest.same_host");
    }
    match choose(&candidates, &request) {
        Ok(destination) => {
            report["to"] = json!(destination);
            report["headline"] = hosts[&destination]["headline"].clone();
            if let Some(checks) = report["checks"].as_array_mut() {
                checks.extend(
                    hosts[&destination]["checks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .cloned(),
                );
            }
        }
        Err(failure) => {
            report["verdict"] = json!("fail");
            report["to"] = Value::Null;
            report["headline"] = json!(failure.message);
            if let Some(checks) = report["checks"].as_array_mut() {
                checks.push(json!({"id":"dest.capacity","level":"fail","title":failure.message,"details":failure.details}));
            }
        }
    }
    report["considered"] = json!(candidates.iter().map(|candidate|json!({"host":candidate.host,"verdict":hosts[&candidate.host]["verdict"],"headline":hosts[&candidate.host]["headline"]})).collect::<Vec<_>>());
    Ok(report)
}

fn source_verdict(report: &Value) -> Value {
    report
        .get("verdict")
        .cloned()
        .unwrap_or_else(|| json!("fail"))
}

fn assign(candidates: &mut [Candidate], request: &Requirements) -> Result<String, ErrorRecord> {
    let host = choose(candidates, request)?;
    if let Some(capacity) = candidates
        .iter_mut()
        .find(|candidate| candidate.host == host)
        .and_then(|candidate| candidate.capacity.as_mut())
    {
        capacity.reserved = capacity.reserved.saturating_add(1);
        if request.weight.as_deref() == Some("heavy") {
            capacity.heavy_used = capacity.heavy_used.saturating_add(1);
        }
    }
    Ok(host)
}

pub(super) fn plan_units(
    home: &Path,
    units: &[airship_engine::units::Unit],
    candidates: &mut [Candidate],
) -> Result<Vec<Value>, ErrorRecord> {
    let mut plan = Vec::new();
    for unit in units {
        let request = moving_requirements(home, unit)?;
        match assign(candidates, &request) {
            Ok(host) => {
                plan.push(json!({"unit":unit.name,"to":host,"reason":null,"runnable":true,"blocker":null}));
            }
            Err(failure) => plan.push(json!({"unit":unit.name,"to":null,"reason":failure.message,"details":failure.details})),
        }
    }
    Ok(plan)
}

fn evacuation_destinations(
    home: &Path,
    invocation: &Invocation,
) -> Result<BTreeSet<String>, ErrorRecord> {
    let inventory = Config::load(home)?;
    if !inventory
        .hosts
        .iter()
        .any(|host| host == text(invocation, "source"))
    {
        return Err(error(
            "host_not_found",
            "evacuation source is absent from inventory",
        ));
    }
    let explicit: BTreeSet<_> = text(invocation, "to")
        .split(',')
        .filter(|host| !host.is_empty() && *host != "auto")
        .map(String::from)
        .collect();
    if explicit.iter().any(|host| !inventory.hosts.contains(host)) {
        return Err(error(
            "host_not_found",
            "evacuation destination is absent from inventory",
        ));
    }
    Ok(explicit)
}

fn evacuation_inventory(
    source: &str,
    data: Value,
) -> Result<Vec<airship_engine::units::Unit>, ErrorRecord> {
    let units: Vec<airship_engine::units::Unit> = serde_json::from_value(data["units"].clone())
        .map_err(|_| error("delegation_invalid", "source unit inventory missing"))?;
    if units.iter().any(|unit| unit.host != source) {
        return Err(error(
            "delegation_invalid",
            "source unit inventory host differs",
        ));
    }
    Ok(units)
}

fn evacuation_plan(
    home: &Path,
    invocation: &Invocation,
    mut units: Vec<airship_engine::units::Unit>,
    candidates: &mut Vec<Candidate>,
    explicit: &BTreeSet<String>,
) -> Result<Vec<Value>, ErrorRecord> {
    let source = text(invocation, "source");
    let only: BTreeSet<_> = text(invocation, "only")
        .split(',')
        .filter(|name| !name.is_empty())
        .collect();
    units.retain(|unit| {
        unit.closed.is_none()
            && unit.phase == "live"
            && (unit.spec.role != "orchestrator" || flag(invocation, "include_orchestrators"))
            && (only.is_empty()
                || only.contains(unit.name.as_str())
                || only.contains(format!("{}:{}", source, unit.name).as_str()))
    });
    units.sort_by_key(|unit| {
        (
            unit.spec.weight.as_deref() != Some("heavy"),
            unit.name.clone(),
        )
    });
    candidates.retain(|candidate| {
        candidate.host != source && (explicit.is_empty() || explicit.contains(&candidate.host))
    });
    plan_units(home, &units, candidates)
}

pub(super) async fn evacuation(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> Result<Vec<Value>, ErrorRecord> {
    let explicit = evacuation_destinations(&service.home, invocation)?;
    let source = text(invocation, "source");
    let units = if source == service.host {
        super::moves::movable_units(service).await?
    } else {
        let probe = Invocation {
            command: CommandId::InternalMoveUnits,
            arguments: Default::default(),
            options: Default::default(),
        };
        let data = super::moves::forward_live(service, caller, probe, source, None, None).await?;
        evacuation_inventory(source, data)?
    };
    let mut candidates = candidates(service, caller, Some(source), explicit.is_empty()).await?;
    evacuation_plan(&service.home, invocation, units, &mut candidates, &explicit)
}

#[cfg(test)]
mod evacuation_tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Result<Self, Box<dyn std::error::Error>> {
            let home = std::env::temp_dir().join(airship_engine::units::new_launch_id()?);
            std::fs::create_dir(&home)?;
            let fixture = Self(home);
            std::fs::write(
                fixture.0.join("config.json"),
                json!({"self":"box-a","framework":"none","hosts":{
                    "box-a":{},"box-b":{},"box-c":{"evacuate_target":false}
                }})
                .to_string(),
            )?;
            Ok(fixture)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn invocation(arguments: Value) -> Invocation {
        Invocation {
            command: CommandId::Evacuate,
            arguments: arguments.as_object().cloned().unwrap_or_default(),
            options: Default::default(),
        }
    }

    fn remote_unit(name: &str, role: &str, weight: &str) -> Value {
        let launch = json!({"unit":name,"cwd":"/fixture/work","unit_dir":"/fixture/unit","mode":"tui",
            "model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,
            "session_id":null,"resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}});
        let spec = json!({"role":role,"runtime":"stub","cwd":"/fixture/work","tier":null,"weight":weight,
            "model":null,"effort":null,"permissions":"ask","framework":"none","parent":null,
            "tags":{},"capabilities":[],"oneshot":false,"launch":launch});
        json!({
            "id":format!("u-{name}"),"name":name,"host":"box-b","launch_id":format!("launch-{name}"),
            "session_id":null,"pane":null,"phase":"live","diagnostic":null,"revision":1,
            "started":1,"closed":null,"operation_id":format!("op-{name}"),"spec":spec
        })
    }

    fn host(name: &str, slots: u64) -> Candidate {
        Candidate {
            host: name.into(),
            capacity: Some(capacity(&json!({"slots":slots,"heavy_slots":1}), 0, 0, 0)),
            metrics: Metrics {
                mem_free_pct: Some(50.0),
                disk_free_gb: Some(20.0),
                ..Metrics::default()
            },
            reasons: Vec::new(),
        }
    }

    #[test]
    fn remote_source_revalidates_caller_before_transport() -> TestResult {
        let fixture = Fixture::new()?;
        let uid = std::fs::metadata(&fixture.0)?.uid();
        let writer = Arc::new(Writer::open(
            Paths::resolve(&fixture.0, uid)?,
            "box-a".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )?);
        let runtime = crate::client::runtime().map_err(|failure| failure.message)?;
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                let (stop, _) = watch::channel(false);
                let service = Service {
                    writer,
                    home: fixture.0.clone(),
                    host: "box-a".into(),
                    uid,
                    roots: Default::default(),
                    units: None,
                    generation: String::new(),
                    stop,
                    ingress: Arc::new(Semaphore::new(1024)),
                    jobs: Default::default(),
                    tick_gate: Default::default(),
                    maintenance: false.into(),
                    maintenance_owner: false,
                    identity_maintenance: false.into(),
                    upgrade_maintenance: false.into(),
                    config_retry: false.into(),
                    uninstall: Default::default(),
                };
                let mut caller = identity::verify_local(
                    PeerCredentials {
                        uid,
                        gid: uid,
                        pid: None,
                    },
                    &NativeProcessInspector,
                    &scope("box-a", uid, &[]),
                )?;
                let outcome = evacuation(
                    &service,
                    &mut caller,
                    &invocation(json!({"source":"box-b","to":"box-a"})),
                )
                .await;
                let failure = outcome
                    .err()
                    .ok_or("unenrolled source unexpectedly succeeded")?;
                assert_eq!(failure.code, "caller_unverified");
                Ok(())
            })
            .await?
        })
    }

    #[test]
    fn remote_evacuation_plans_to_controller_and_reserves_heavy_capacity() -> TestResult {
        let fixture = Fixture::new()?;
        let request = invocation(json!({"source":"box-b","to":"box-a"}));
        let destinations =
            evacuation_destinations(&fixture.0, &request).map_err(|failure| failure.message)?;
        let inventory = evacuation_inventory(
            "box-b",
            json!({"units":[
                remote_unit("light", "agent", "light"),
                remote_unit("heavy-b", "agent", "heavy"),
                remote_unit("heavy-a", "agent", "heavy"),
                remote_unit("leader", "orchestrator", "light")
            ]}),
        )
        .map_err(|failure| failure.message)?;
        let mut candidates = vec![host("box-b", 10), host("box-a", 2), host("box-c", 10)];
        let plan = evacuation_plan(
            &fixture.0,
            &request,
            inventory,
            &mut candidates,
            &destinations,
        )
        .map_err(|failure| failure.message)?;
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0]["unit"], "heavy-a");
        assert_eq!(plan[0]["to"], "box-a");
        assert_eq!(plan[1]["unit"], "heavy-b");
        assert!(plan[1]["to"].is_null());
        assert_eq!(
            plan[1]["details"]["hosts"]["box-a"],
            json!(["no heavy slots"])
        );
        assert_eq!(plan[2]["unit"], "light");
        assert_eq!(plan[2]["to"], "box-a");
        assert_eq!(candidates.len(), 1);
        assert_eq!(
            candidates[0].capacity.as_ref().map(Capacity::available),
            Some(0)
        );
        Ok(())
    }

    #[test]
    fn remote_evacuation_filters_host_qualified_names_and_inactive_units() -> TestResult {
        let fixture = Fixture::new()?;
        let request = invocation(
            json!({"source":"box-b","only":"box-b:leader,closed,starting,other:light",
            "include_orchestrators":true}),
        );
        let mut closed = remote_unit("closed", "agent", "light");
        closed["closed"] = json!(2);
        let mut starting = remote_unit("starting", "agent", "light");
        starting["phase"] = json!("starting");
        let inventory = evacuation_inventory(
            "box-b",
            json!({"units":[
                remote_unit("leader", "orchestrator", "light"),
                remote_unit("light", "agent", "light"), closed, starting
            ]}),
        )
        .map_err(|failure| failure.message)?;
        let mut candidates = vec![host("box-b", 10), host("box-a", 2)];
        let plan = evacuation_plan(
            &fixture.0,
            &request,
            inventory,
            &mut candidates,
            &BTreeSet::new(),
        )
        .map_err(|failure| failure.message)?;
        assert_eq!(
            plan,
            vec![
                json!({"unit":"leader","to":"box-a","reason":null,"runnable":true,"blocker":null})
            ]
        );
        Ok(())
    }

    #[test]
    fn remote_evacuation_refuses_unknown_hosts_and_invalid_inventory() -> TestResult {
        let fixture = Fixture::new()?;
        for arguments in [
            json!({"source":"missing"}),
            json!({"source":"box-b","to":"missing"}),
        ] {
            assert!(
                evacuation_destinations(&fixture.0, &invocation(arguments))
                    .is_err_and(|failure| failure.code == "host_not_found")
            );
        }
        assert_eq!(
            evacuation_destinations(
                &fixture.0,
                &invocation(json!({"source":"box-b","to":"box-c"}))
            )
            .map_err(|failure| failure.message)?,
            BTreeSet::from(["box-c".into()])
        );
        for data in [
            json!({}),
            json!({"units":[{}]}),
            json!({"units":[{"host":"box-c"}]}),
        ] {
            assert!(
                evacuation_inventory("box-b", data)
                    .is_err_and(|failure| failure.code == "delegation_invalid")
            );
        }
        let mut foreign = remote_unit("sample", "agent", "light");
        foreign["host"] = json!("box-c");
        assert!(
            evacuation_inventory("box-b", json!({"units":[foreign]}))
                .is_err_and(|failure| failure.code == "delegation_invalid")
        );
        Ok(())
    }

    #[test]
    fn remote_evacuation_keeps_unreachable_destination_as_per_unit_failure() -> TestResult {
        let fixture = Fixture::new()?;
        let request = invocation(json!({"source":"box-b","to":"box-c"}));
        let inventory = evacuation_inventory(
            "box-b",
            json!({"units":[remote_unit("sample", "agent", "light")]}),
        )
        .map_err(|failure| failure.message)?;
        let mut unavailable = host("box-c", 2);
        unavailable.capacity = None;
        unavailable.reasons.push("unreachable".into());
        let plan = evacuation_plan(
            &fixture.0,
            &request,
            inventory,
            &mut vec![unavailable],
            &evacuation_destinations(&fixture.0, &request).map_err(|failure| failure.message)?,
        )
        .map_err(|failure| failure.message)?;
        assert_eq!(plan[0]["unit"], "sample");
        assert!(plan[0]["to"].is_null());
        assert_eq!(plan[0]["details"]["hosts"]["box-c"], json!(["unreachable"]));
        Ok(())
    }

    #[test]
    fn planned_assignments_consume_slots_and_heavy_capacity_without_writes() {
        let mut candidates = [Candidate {
            host: "box-a".into(),
            capacity: Some(capacity(&json!({"slots":2,"heavy_slots":1}), 0, 0, 0)),
            metrics: Metrics {
                mem_free_pct: Some(50.0),
                disk_free_gb: Some(20.0),
                ..Metrics::default()
            },
            reasons: Vec::new(),
        }];
        let heavy = Requirements {
            role: "agent".into(),
            weight: Some("heavy".into()),
            ..Requirements::default()
        };
        assert!(assign(&mut candidates, &heavy).is_ok());
        assert!(assign(&mut candidates, &heavy).is_err());
        let light = Requirements {
            weight: Some("light".into()),
            ..heavy
        };
        assert!(assign(&mut candidates, &light).is_ok());
        assert!(assign(&mut candidates, &light).is_err());
        assert_eq!(
            candidates[0].capacity.as_ref().map(Capacity::available),
            Some(0)
        );
    }
}
