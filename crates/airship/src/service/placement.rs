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
        metrics: metrics::collect(&service.home).await,
        reasons: Vec::new(),
    })
}

pub(super) async fn publish(service: &Service, data: &mut Value) -> Result<(), ErrorRecord> {
    let candidate = local(service).await?;
    let capacity = candidate
        .capacity
        .ok_or_else(|| error("internal", "local capacity missing"))?;
    data["metrics"] = json!(candidate.metrics);
    data["capacity"] = json!(&capacity);
    data["capacity"]["available"] = json!(capacity.available());
    data["capacity"]["heavy_available"] =
        json!(capacity.heavy_slots.saturating_sub(capacity.heavy_used));
    data["version"] = json!(env!("CARGO_PKG_VERSION"));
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
    let role = active.roles.get(requested);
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
                arguments: Default::default(),
                options: [
                    ("host".into(), json!(host)),
                    ("brief".into(), json!(true)),
                ]
                .into_iter()
                .collect(),
            };
            let key = RequestKey::generate(now()).map_err(storage_error)?;
            let (accepted, _unused) = tokio::sync::mpsc::channel(1);
            match tokio::time::timeout(
                Duration::from_secs(3),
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
