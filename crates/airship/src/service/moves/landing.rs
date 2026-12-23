use super::*;
use airship_engine::runtimes::accounts::{self, Registry};

const RUNTIME_FACTS: Duration = Duration::from_secs(10);
const SIGN_IN_FACTS: Duration = Duration::from_secs(5);

pub(super) fn explained(source: &Record, message: &str) -> String {
    if message != moves::sign_in::SCREEN {
        return message.into();
    }
    let spec = &source.spec["unit"]["spec"];
    let runtime = spec["runtime"].as_str().unwrap_or_default();
    let account = spec["launch"]["env"][accounts::VARIABLE]
        .as_str()
        .filter(|account| {
            source.binding.source == source.binding.destination
                && *account != accounts::of(runtime, &BTreeMap::new())
        });
    let host = &source.binding.destination;
    format!(
        "{message}: {runtime} is signed out on {host}. {}",
        moves::sign_in::remedy(runtime, host, account)
    )
}

async fn runtime_facts(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    saved: &airship_engine::units::Unit,
    selected: &str,
) -> Result<Value, ErrorRecord> {
    let runtime = &saved.spec.runtime;
    let fresh = flag(invocation, "fresh");
    let deadline = tokio::time::Instant::now() + RUNTIME_FACTS;
    if !fresh && !invocation.options.contains_key("fan_out") {
        let request = destination_facts(
            service,
            caller,
            selected,
            CommandId::RuntimesSignInStatus,
            json!({"runtime":runtime}),
        );
        let _ = tokio::time::timeout(SIGN_IN_FACTS, Box::pin(request)).await;
    }
    let request = Box::pin(destination_facts(
        service,
        caller,
        selected,
        CommandId::ModelsLs,
        json!({"runtime":runtime,"all":true,"refresh":fresh}),
    ));
    if selected != service.host {
        return tokio::time::timeout_at(deadline, request)
            .await
            .map_err(|_| error("unreachable", "destination move facts timed out"))?;
    }
    let mut facts = request.await?;
    if selected == saved.host {
        let row = &mut facts["hosts"][0]["runtimes"][runtime];
        account_facts(service, saved, row).await?;
    }
    Ok(facts)
}

async fn account_facts(
    service: &Service,
    saved: &airship_engine::units::Unit,
    row: &mut Value,
) -> Result<(), ErrorRecord> {
    let runtime = &saved.spec.runtime;
    let id = accounts::of(runtime, &saved.spec.launch.env);
    if !row.is_object() || id == accounts::of(runtime, &BTreeMap::new()) {
        return Ok(());
    }
    let registry = Registry::load(&service.home).map_err(adapter_error)?;
    let adapter = service
        .units
        .as_ref()
        .and_then(|context| context.read_adapters.get(runtime));
    if let (Ok(account), Some(adapter)) = (registry.get(&id), adapter)
        && super::super::runtime_cmds::signed_out(service, *adapter, account).await
    {
        row["logged_in"] = json!(false);
        row["account"] = json!(id);
    } else if row["logged_in"] == false {
        row["logged_in"] = Value::Null;
    }
    Ok(())
}

pub(super) async fn preflight_destination(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    source: &PreflightInspection,
) -> Result<
    (
        airship_engine::units::Unit,
        moves::session::SessionRef,
        String,
        Value,
    ),
    ErrorRecord,
> {
    let saved = source.saved.clone();
    let reference = source.reference.clone();
    let identity = source.identity.clone();
    let ready = source.ready;
    let native_failure = source.native_failure.clone();
    let on_move = source.on_move.as_str();
    let mut strategy = source.carry.clone();
    if text(invocation, "carry") == "handoff" {
        strategy.strategy = moves::session::CarryStrategy::Handoff;
        strategy.reason = "explicit handoff request".into();
    }
    if text(invocation, "carry") == "resume"
        && strategy.strategy != moves::session::CarryStrategy::Resume
        && saved.spec.runner.is_none()
        && invocation.command != CommandId::MoveCheck
    {
        return Err(error(
            "preflight_failed",
            "exact resume requires an established session",
        ));
    }
    let selected = selected_destination(service, invocation, &saved).await?;
    let raw = airship_engine::config::document::Document::load(&service.home)?.resolved(
        Some(&selected),
        "",
        &service.home,
    )?;
    use moves::options::{check, complete_checks, context_check, runtime_check, version_check};
    let runtime_facts = Box::pin(runtime_facts(
        service, caller, invocation, &saved, &selected,
    ))
    .await;
    let projection = &source.projection;
    let observed_tokens = projection["ctx_tokens"]
        .as_u64()
        .or_else(|| projection["observation"]["ctx_tokens"].as_u64());
    let mut target_spec = saved.spec.clone();
    let roster: Vec<_> = runtime_facts
        .as_ref()
        .ok()
        .and_then(|facts| facts["hosts"][0]["runtimes"][&saved.spec.runtime]["models"].as_array())
        .into_iter()
        .flatten()
        .filter(|model| model["provider"].is_null())
        .filter_map(|model| {
            Some(airship_engine::config::models::RosterModel {
                id: model["id"].as_str()?.into(),
                window: model["window"].as_u64(),
                efforts: model["efforts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect(),
            })
        })
        .collect();
    let resolution = moves::options::apply_with_roster(
        &raw,
        &selected,
        &mut target_spec,
        &json!(invocation.arguments),
        &roster,
    );
    let mut checks = vec![
        check("unit.exists", "pass", "Managed source unit exists", ""),
        check(
            "unit.alive",
            if saved.phase == "live" {
                "pass"
            } else {
                "fail"
            },
            if saved.phase == "live" {
                "Source unit is live"
            } else {
                "Source unit is finished; nothing to move"
            },
            "Restart the source unit before moving",
        ),
        check(
            "unit.not_moving",
            if source.moving { "fail" } else { "pass" },
            "Source move lease",
            "Inspect the active move with airship move ls before starting another",
        ),
        check(
            "unit.on_move",
            if on_move == "refuse" { "fail" } else { "pass" },
            format!("Role move policy is {on_move}"),
            "",
        ),
        check(
            "unit.runtime_movable",
            "pass",
            "Runtime provided a native carry strategy",
            "",
        ),
        check(
            "unit.adopted",
            "pass",
            "Runtime process and pane ownership are verified",
            "",
        ),
        check(
            "unit.self",
            "info",
            "Moving callers must detach from the source",
            "Use --detach when moving your own unit",
        ),
        check(
            "session.id",
            if reference.id.is_some() {
                "pass"
            } else {
                "info"
            },
            if reference.id.is_some() {
                "Exact native session is available"
            } else {
                "No established session; destination starts fresh"
            },
            "",
        ),
        check(
            "session.strategy",
            if strategy.strategy == moves::session::CarryStrategy::Handoff {
                "warn"
            } else {
                "info"
            },
            &strategy.reason,
            if strategy.strategy == moves::session::CarryStrategy::Handoff {
                "Use --carry resume only when the runtime supports exact resume"
            } else {
                ""
            },
        ),
        check(
            "session.exclusive",
            "pass",
            "Native session ownership is verified; freeze will recheck quiescence",
            "",
        ),
        check(
            "shared.idle",
            if ready {
                "pass"
            } else if text(invocation, "when") == "now" {
                "info"
            } else {
                "wait"
            },
            if ready {
                "Ready for freeze"
            } else {
                "Source is not idle"
            },
            if ready {
                ""
            } else {
                "Wait for turn end or use --when now to interrupt the current turn"
            },
        ),
        check(
            "shared.hard_wait",
            "pass",
            "Verified process tree has no detected irreversible workspace operation",
            "",
        ),
        check(
            "shared.children",
            "info",
            "Source runtime descendants stop at freeze; managed child units remain on their hosts",
            "",
        ),
    ];
    if let Some(failure) = &native_failure {
        let waiting = failure.kind == airship_protocol::errors::ExitKind::NotReady;
        for check in checks.iter_mut().filter(|check| {
            matches!(
                check["id"].as_str(),
                Some("session.id" | "session.exclusive" | "unit.adopted" | "shared.hard_wait")
            )
        }) {
            check["level"] = json!(if waiting { "wait" } else { "fail" });
            check["title"] = json!(failure.message);
            check["remedy"] = json!(if waiting {
                "Wait for the active source operation or dialog to finish"
            } else {
                "Restore verified source session and runtime process ownership before moving"
            });
        }
    }
    if !reference.warnings.is_empty()
        && let Some(check) = checks.iter_mut().find(|check| check["id"] == "session.id")
    {
        check["level"] = json!("warn");
        check["detail"] = json!(reference.warnings);
        check["remedy"] = json!("Remove unsupported session sidecars before using --strict");
    }
    match resolution {
        Ok(warnings) => {
            checks.push(context_check(&saved.spec, &target_spec, observed_tokens));
            let changed = target_spec.model != saved.spec.model
                || target_spec.launch.provider != saved.spec.launch.provider;
            checks.push(check(
                "session.model",
                if changed { "warn" } else { "pass" },
                format!(
                    "Landing model: {}; provider: {}",
                    target_spec.model.as_deref().unwrap_or("runtime default"),
                    target_spec
                        .launch
                        .provider
                        .as_ref()
                        .and_then(|provider| provider["id"].as_str())
                        .unwrap_or("native")
                ),
                if changed {
                    "Use --model MODEL to select the landing model explicitly"
                } else {
                    ""
                },
            ));
            for warning in warnings
                .into_iter()
                .filter(|warning| warning.message == "the context ceiling could not be checked")
            {
                if let Some(check) = checks
                    .iter_mut()
                    .find(|check| check["id"] == "session.ctx_limit")
                {
                    check["level"] = json!("warn");
                    check["detail"] = json!(warning.message);
                }
            }
        }
        Err(failure) => {
            let id = if failure.code == "invalid_ctx_limit" {
                "session.ctx_limit"
            } else {
                "session.model"
            };
            let mut failed = check(
                id,
                "fail",
                failure.message,
                if id == "session.ctx_limit" {
                    format!(
                        "Choose --ctx-limit N in the valid range: {}",
                        failure.details
                    )
                } else {
                    "Choose a model, provider and effort supported on the destination".into()
                },
            );
            failed["details"] = failure.details;
            checks.push(failed);
        }
    }
    checks.extend(source.workspace.clone());
    let leaves = moves::options::leaves(invocation.arguments.get("leave").unwrap_or(&Value::Null));
    checks.push(check(
        "ws.left_behind",
        "info",
        if leaves.is_empty() {
            "No explicit exclusions".into()
        } else {
            format!(
                "Explicit exclusions: {}",
                leaves.into_iter().collect::<Vec<_>>().join(", ")
            )
        },
        "",
    ));
    let facts = Box::pin(destination_facts(
        service,
        caller,
        &selected,
        CommandId::Status,
        json!({"brief":true}),
    ))
    .await;
    let host = &raw["hosts"][&selected];
    match facts {
        Ok(facts) => {
            let facts = facts["hosts"]
                .as_array()
                .and_then(|hosts| hosts.iter().find(|host| host["id"] == selected))
                .cloned()
                .unwrap_or(facts);
            checks.push(check(
                "dest.reachable",
                "pass",
                "Destination service replied over its verified channel",
                "",
            ));
            checks.push(version_check(&selected, &facts));
            let capacity = &facts["capacity"];
            let accepts = capacity["accepts"]
                .as_array()
                .or_else(|| host["accepts"].as_array());
            checks.push(check(
                "dest.accepts",
                if accepts.is_some_and(|roles| {
                    !roles
                        .iter()
                        .any(|role| role == &saved.spec.role || role == "all")
                }) || host["enabled"] == false
                {
                    "fail"
                } else {
                    "pass"
                },
                "Destination role admission",
                "Choose a host that accepts this role",
            ));
            let own = u64::from(selected == saved.host && saved.phase == "live");
            let heavy = saved.spec.weight.as_deref() == Some("heavy");
            let available = capacity["slots"].as_u64().map(|slots| {
                slots.saturating_sub(
                    capacity["used"]
                        .as_u64()
                        .unwrap_or(0)
                        .saturating_sub(own)
                        .saturating_add(capacity["reserved"].as_u64().unwrap_or(0)),
                )
            });
            let heavy_available = capacity["heavy_slots"].as_u64().map(|slots| {
                slots.saturating_sub(
                    capacity["heavy_used"]
                        .as_u64()
                        .unwrap_or(0)
                        .saturating_sub(if heavy { own } else { 0 }),
                )
            });
            checks.push(check(
                "dest.capacity",
                if available == Some(0) || heavy && heavy_available == Some(0) {
                    "fail"
                } else if available.is_none() || heavy && heavy_available.is_none() {
                    "warn"
                } else {
                    "pass"
                },
                format!(
                    "Destination slots available: {}; heavy: {}; reservations: {}",
                    available.map_or("unknown".into(), |n| n.to_string()),
                    heavy_available.map_or("unknown".into(), |n| n.to_string()),
                    capacity["reserved"]
                ),
                "Free a destination slot or choose --to auto",
            ));
            for (id, field, minimum) in [
                (
                    "dest.memory",
                    "mem_free_pct",
                    host["min_free_pct"].as_f64().unwrap_or(10.0),
                ),
                (
                    "dest.disk",
                    "disk_free_gb",
                    host["min_disk_gb"].as_f64().unwrap_or(5.0).max(5.0),
                ),
            ] {
                let value = facts["metrics"][field]
                    .as_f64()
                    .filter(|value| value.is_finite() && *value >= 0.0);
                checks.push(check(
                    id,
                    match value {
                        Some(value) if value >= minimum => "pass",
                        Some(_) => "fail",
                        None => "warn",
                    },
                    format!(
                        "Destination {field}: {}; minimum {minimum}",
                        value.map_or("unknown".into(), |value| value.to_string())
                    ),
                    "Free destination resources or choose another host",
                ));
            }
        }
        Err(failure) => {
            checks.push(check(
                "dest.reachable",
                "fail",
                failure.message,
                "Restore the enrolled destination service channel or choose another host",
            ));
            checks.push(version_check(&selected, &Value::Null));
        }
    }
    checks.push(check(
        "dest.same_host",
        "info",
        if selected == saved.host {
            "Both move roles use this service"
        } else {
            "Move uses separate enrolled host services"
        },
        "",
    ));
    let permissions = permission_mode(&host["permissions"]);
    let framework = &source.framework;
    let role = &framework["roles"][&saved.spec.role];
    let required = role["permissions"]["requires_unattended"]
        .as_str()
        .or_else(|| role["requires_unattended"].as_str());
    let stricter = |mode| match mode {
        "unattended" => 2,
        "auto" => 1,
        _ => 0,
    };
    let mut permission_check = check(
        "dest.permissions",
        if required == Some("required") && permissions != "unattended" {
            "fail"
        } else if stricter(permissions) < stricter(saved.spec.permissions.as_str())
            || required == Some("recommended") && permissions != "unattended"
        {
            "warn"
        } else {
            "pass"
        },
        format!(
            "Destination permissions: {permissions}; source: {}",
            saved.spec.permissions
        ),
        format!(
            "Choose another host or run airship host set {selected} --permissions unattended --confirm 'unattended {selected}'"
        ),
    );
    permission_check["command"] = json!([
        "airship",
        "host",
        "set",
        selected,
        "--permissions",
        "unattended",
        "--confirm",
        format!("unattended {selected}")
    ]);
    permission_check["operator_only"] = json!(true);
    checks.push(permission_check);
    match runtime_facts {
        Ok(facts) => {
            let runtime = &facts["hosts"][0]["runtimes"][&saved.spec.runtime];
            checks.push(runtime_check(
                &selected,
                &saved.spec.runtime,
                reference.runtime_version.as_deref(),
                runtime,
                target_spec.launch.provider.is_some(),
            ));
            let provider = target_spec.launch.provider_id();
            if let Some(model) = target_spec.model.as_deref()
                && runtime["models"].as_array().is_some_and(|models| {
                    !models.is_empty()
                        && !models.iter().any(|entry| {
                            entry["id"] == model && entry["provider"].as_str() == provider
                        })
                })
                && let Some(check) = checks
                    .iter_mut()
                    .find(|check| check["id"] == "session.model")
            {
                check["level"] = json!("warn");
                check["detail"] = json!(format!(
                    "{model} is absent from the destination roster; explicit models are still attempted"
                ));
                check["remedy"] = json!("Choose --model MODEL from the destination roster");
            }
        }
        Err(failure) => checks.push(check(
            "session.dest_cli",
            "warn",
            failure.message,
            "Check destination runtime installation and login with airship runtimes ls",
        )),
    }
    let names = if selected == service.host {
        Ok(json!({"units":units::snapshot(service).await?.units}))
    } else {
        let all = json!({"all":true});
        destination_facts(service, caller, &selected, CommandId::Ls, all).await
    };
    let name = if text(invocation, "rename").is_empty() {
        saved.name.as_str()
    } else {
        text(invocation, "rename")
    };
    checks.push(check(
        "dest.name",
        match names {
            Ok(ref names)
                if names["units"].as_array().is_some_and(|units| {
                    units.iter().any(|unit| {
                        unit["name"] == name
                            && unit["closed"].is_null()
                            && !(selected == service.host && unit["id"] == saved.id)
                    })
                }) =>
            {
                "fail"
            }
            Ok(_) => "pass",
            Err(_) => "warn",
        },
        format!("Destination unit name: {name}"),
        "Choose --rename NEW for an unused destination name",
    ));
    let conversation = conversation::subject(&reference);
    let probe_request = json!({"schema":"airship/move-probe/v1","conversation":conversation,"source":source.auxiliary,"unit":saved,"move_id":source.move_id,"workspace":invocation.arguments.get("workspace")});
    let auxiliary_facts = if selected == service.host {
        preflight_probe(service, &probe_request).await
    } else {
        let probe = Invocation {
            command: CommandId::MoveCheck,
            arguments: json!({"target":saved.name,"to":selected})
                .as_object()
                .cloned()
                .unwrap_or_default(),
            options: Default::default(),
        };
        match tokio::time::timeout(
            Duration::from_secs(10),
            super::super::config::remote(
                service,
                caller,
                probe,
                &selected,
                Some(probe_request.to_string()),
            ),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(error(
                "unreachable",
                "Destination preflight probe timed out",
            )),
        }
    };
    let auxiliary_facts = match auxiliary_facts {
        Ok(facts) => facts,
        Err(failure) => {
            checks.push(check(
                "dest.probe",
                "warn",
                failure.message,
                "Upgrade the peer service and restore preflight probe capability",
            ));
            Value::Null
        }
    };
    let required = moves::preflight::requirements(framework, &saved.spec.role);
    checks.extend(moves::preflight::checks(
        &source.auxiliary,
        &auxiliary_facts,
        &required,
    ));
    checks.push(if auxiliary_facts["trust_check"].is_object() {
        auxiliary_facts["trust_check"].clone()
    } else {
        check(
            "session.trust",
            "fail",
            "Destination trust inspection is unavailable",
            "Restore destination trust inspection before moving",
        )
    });
    if native_failure.is_none() {
        let earlier = &auxiliary_facts["earlier_copy"];
        let stays = strategy.strategy == moves::session::CarryStrategy::Handoff
            && saved.spec.runner.is_none();
        let continues = if stays {
            None
        } else {
            Box::pin(conversation::compare(
                service, caller, source, &selected, earlier,
            ))
            .await
        };
        checks.push(conversation::verdict(
            &conversation,
            earlier,
            stays,
            continues,
        ));
    }
    let landing = auxiliary_facts["lands_at"].clone();
    if auxiliary_facts["workspace_check"].is_object() {
        checks.push(auxiliary_facts["workspace_check"].clone());
    } else {
        checks.push(check(
            "dest.path",
            if invocation.arguments.contains_key("workspace") {
                "fail"
            } else if landing.is_string() {
                "info"
            } else {
                "warn"
            },
            landing
                .as_str()
                .map(|path| format!("Planned destination workspace: {path}"))
                .unwrap_or_else(|| "Destination workspace could not be inspected".into()),
            "Restore destination path inspection or choose the managed checkout before moving",
        ));
    }
    moves::preflight::apply_case(&mut checks, &auxiliary_facts);
    for extra in auxiliary_facts["framework_checks"]
        .as_array()
        .into_iter()
        .flatten()
    {
        checks.push(extra.clone());
    }
    checks.push(check(
        "dest.branch",
        "info",
        "The project lands on the same commit and branch",
        "",
    ));
    checks.push(check(
        "dest.repo",
        "info",
        "Destination reconstructs the repository from the verified bundle",
        "",
    ));
    if text(invocation, "carry") == "resume"
        && strategy.strategy != moves::session::CarryStrategy::Resume
        && saved.spec.runner.is_none()
        && let Some(check) = checks
            .iter_mut()
            .find(|check| check["id"] == "session.strategy")
    {
        check["level"] = json!("fail");
        check["title"] = json!("Exact resume requires an established session");
        check["remedy"] = json!("Wait for an exact native session or use --carry handoff");
    }
    checks.extend(framework_preflight_checks(&source.framework_checks));

    for check in checks
        .iter_mut()
        .filter(|check| check["id"] == "session.ctx_limit")
    {
        if let Some(command) = check["command"].as_array_mut()
            && command.len() > 4
        {
            command[2] = json!(format!("{}:{}", saved.host, saved.name));
            command[4] = json!(selected);
        }
    }
    let verdict = complete_checks(&mut checks, &json!(invocation.arguments));
    if invocation.command != CommandId::MoveCheck && verdict == "fail" {
        let mut failure = error("preflight_failed", "Move preflight has failing checks");
        failure.details = json!({"checks":checks});
        failure.hint = checks
            .iter()
            .find(|check| check["level"] == "fail")
            .and_then(|check| check["remedy"].as_str())
            .map(String::from);
        return Err(failure);
    }
    let report = json!({"schema":"airship/move-check/v1","unit":format!("{}:{}",saved.host,saved.name),"from":saved.host,"to":selected,"when":if text(invocation,"when").is_empty(){"idle"}else{text(invocation,"when")},"verdict":verdict,"checks":checks,"plan":{"session":{"runtime":saved.spec.runtime,"id":reference.id,"strategy":strategy.strategy,"bytes":reference.bytes},"workspace":{"lands_at":landing,"provisional":invocation.command==CommandId::MoveCheck,"missing":auxiliary_facts["workspace_missing"],"explicit":auxiliary_facts["workspace_explicit"]},"model":{"value":target_spec.model,"provider":target_spec.launch.provider.as_ref().and_then(|provider| provider["id"].as_str()),"source":target_spec.inputs.model_source,"changed":target_spec.model!=saved.spec.model},"ctx_limit":target_spec.inputs.ctx_limit,"permissions":{"source":saved.spec.permissions,"dest":permissions}},"session":{"id":reference.id,"strategy":strategy.strategy},"warnings":reference.warnings});
    Ok((saved, reference, identity, report))
}
