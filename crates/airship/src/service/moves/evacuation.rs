use super::*;

pub(in crate::service) async fn movable_units(
    service: &Service,
) -> Result<Vec<airship_engine::units::Unit>, ErrorRecord> {
    let snapshot = units::snapshot(service).await?;
    let mut result = Vec::new();
    for unit in snapshot
        .units
        .iter()
        .filter(|unit| unit.closed.is_none() && unit.phase == "live")
        .cloned()
    {
        if !airship_engine::units::move_hooks::moving(&service.writer, &unit.id)
            .await
            .map_err(storage_error)?
            && move_policy(service, &unit)?.0 != "refuse"
        {
            result.push(unit);
        }
    }
    Ok(result)
}

pub(super) async fn evacuate(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
) -> DispatchResult {
    caller
        .require_verified()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot evacuate units",
        ));
    }
    let source = text(invocation, "source");
    if source != service.host {
        if input.is_some() {
            return Err(error(
                "delegation_invalid",
                "evacuation plan cannot be forwarded onward",
            ));
        }
        let plan = super::super::placement::evacuation(service, caller, invocation).await?;
        let data = Box::pin(forward_live(
            service,
            caller,
            invocation.clone(),
            source,
            Some(json!({"plan":plan}).to_string()),
            key,
        ))
        .await?;
        return Ok((data, None));
    }
    let plan = if let Some(input) = input {
        if !matches!(
            caller.verification_evidence(),
            identity::VerificationEvidence::Delegated(_)
        ) {
            return Err(error(
                "delegation_invalid",
                "evacuation plan requires an authenticated controller",
            ));
        }
        let data: Value = serde_json::from_str(input)
            .map_err(|_| error("delegation_invalid", "invalid evacuation plan"))?;
        let plan: Vec<Value> = serde_json::from_value(data["plan"].clone())
            .map_err(|_| error("delegation_invalid", "evacuation plan missing"))?;
        if plan.len() > 1000 {
            return Err(error(
                "content_too_large",
                "evacuation plan exceeds unit bound",
            ));
        }
        let snapshot = units::snapshot(service).await?;
        let config = Config::load(&service.home)?;
        let mut names = std::collections::BTreeSet::new();
        for assignment in &plan {
            let name = assignment["unit"]
                .as_str()
                .ok_or_else(|| error("delegation_invalid", "evacuation unit missing"))?;
            let unit = snapshot
                .units
                .iter()
                .find(|unit| unit.name == name && unit.closed.is_none() && unit.phase == "live")
                .ok_or_else(|| error("unit_not_found", "evacuation unit changed"))?;
            if !names.insert(name)
                || move_policy(service, unit)?.0 == "refuse"
                || airship_engine::units::move_hooks::moving(&service.writer, &unit.id)
                    .await
                    .map_err(storage_error)?
            {
                return Err(error("preflight_failed", "evacuation unit is unavailable"));
            }
            if let Some(destination) = assignment["to"].as_str()
                && (destination == service.host
                    || !config.hosts.iter().any(|host| host == destination))
            {
                return Err(error(
                    "host_not_found",
                    "evacuation destination is not a peer",
                ));
            }
        }
        plan
    } else {
        super::super::placement::evacuation(service, caller, invocation).await?
    };
    if invocation.options.get("dry_run") == Some(&Value::Bool(true)) || plan.is_empty() {
        return Ok((json!({"plan":plan,"units":[]}), None));
    }
    let key = key.ok_or_else(|| error("bad_args", "evacuation requires a request key"))?;
    let parallel = invocation
        .arguments
        .get("parallel")
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
        })
        .unwrap_or(2)
        .clamp(1, 16) as usize;
    let mut results = Vec::new();
    let mut active: Vec<(String, String, String, tokio::time::Instant)> = Vec::new();
    for assignment in &plan {
        let name = assignment["unit"].as_str().unwrap_or_default();
        let Some(destination) = assignment["to"].as_str() else {
            results.push(json!({"unit":name,"exit":8,"error":assignment["reason"]}));
            continue;
        };
        while active
            .iter()
            .filter(|(_, host, _, _)| host == destination)
            .count()
            >= parallel
        {
            collect_evacuation(service, &mut active, &mut results, true).await?;
        }
        let mut arguments = invocation.arguments.clone();
        for key in ["source", "only", "parallel", "include_orchestrators"] {
            arguments.remove(key);
        }
        arguments.insert("target".into(), json!(name));
        arguments.insert("to".into(), json!(destination));
        arguments.insert("detach".into(), json!(true));
        arguments.entry("when").or_insert(json!("idle"));
        let move_invocation = Invocation {
            command: CommandId::Move,
            arguments,
            options: Default::default(),
        };
        let random = airship_engine::operations::hash(
            format!("{}:{name}:{destination}", key.random).as_bytes(),
        )[..32]
            .to_owned();
        match mutate(
            service,
            caller,
            &move_invocation,
            Some(airship_protocol::ipc::RequestKey {
                random,
                issued_at: key.issued_at,
            }),
        )
        .await
        {
            Ok((data, _)) => {
                let id = data["move_id"]
                    .as_str()
                    .ok_or_else(|| error("internal", "evacuation move receipt missing"))?;
                active.push((
                    name.into(),
                    destination.into(),
                    id.into(),
                    tokio::time::Instant::now() + Duration::from_secs(120),
                ));
            }
            Err(failure) => {
                results.push(json!({"unit":name,"to":destination,"exit":8,"error":failure}))
            }
        }
        collect_evacuation(service, &mut active, &mut results, false).await?;
    }
    while !active.is_empty() {
        collect_evacuation(service, &mut active, &mut results, true).await?;
    }
    let exit = if results.iter().any(|result| result["exit"] == 11) {
        11
    } else if results.iter().any(|result| result["exit"] == 12) {
        12
    } else if results.iter().any(|result| result["exit"] != 0) {
        8
    } else {
        0
    };
    let data = json!({"plan":plan,"units":results,"exit":exit});
    if exit == 0 {
        return Ok((data, None));
    }
    let mut failure = error(
        if exit == 11 {
            "move_frozen"
        } else if exit == 12 {
            "move_release_pending"
        } else {
            "partial"
        },
        "evacuation completed with units requiring attention",
    );
    failure.details = data;
    Err(failure)
}

async fn collect_evacuation(
    service: &Service,
    active: &mut Vec<(String, String, String, tokio::time::Instant)>,
    results: &mut Vec<Value>,
    wait: bool,
) -> Result<(), ErrorRecord> {
    let before = active.len();
    loop {
        let mut index = 0;
        while index < active.len() {
            let (name, to, id, deadline) = &active[index];
            let view = view(service, id).await?;
            let data = outcome(&view, false)?;
            let state = view.source.as_ref().map(attention);
            let exit = match data["outcome"].as_str() {
                Some("moved" | "finished") => Some(0),
                Some("rolled_back" | "cancelled") => Some(8),
                _ if state == Some("frozen") => Some(11),
                _ if state == Some("release_pending") => Some(12),
                _ if tokio::time::Instant::now() >= *deadline => Some(8),
                _ => None,
            };
            if let Some(exit) = exit {
                results.push(json!({"unit":name,"to":to,"move_id":id,"exit":exit,"result":data}));
                active.remove(index);
            } else {
                index += 1;
            }
        }
        if !wait || active.len() < before {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
