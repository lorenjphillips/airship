use super::*;
use airship_engine::{
    config::write::{Action, Edit, HostAction, Request},
    operations::{Authorization, RequestKey},
};

pub async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    caller
        .require_verified()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot change configuration",
        ));
    }
    let key =
        key.ok_or_else(|| error("bad_args", "configuration mutation requires a request key"))?;
    let host = invocation
        .options
        .get("host")
        .and_then(Value::as_str)
        .map(String::from);
    if invocation.command == CommandId::HostRm
        && !flag(invocation, "force")
        && !flag(invocation, "uninstall")
    {
        let id = text(invocation, "id");
        if id == service.host {
            return Err(error("invalid_value", "cannot remove the controller"));
        }
        let query = Invocation {
            command: CommandId::Ls,
            arguments: Default::default(),
            options: Default::default(),
        };
        let data = remote(service, caller, query, id, None).await?;
        super::host_cmds::check_removal_snapshot(id, &data)?;
    }
    let action = match invocation.command {
        CommandId::ConfigSet | CommandId::ConfigUnset => {
            let value = (invocation.command == CommandId::ConfigSet).then(|| {
                let value = text(invocation, "value");
                serde_json::from_str(value).unwrap_or_else(|_| json!(value))
            });
            Action::Edit(Edit {
                key: text(invocation, "key").into(),
                value,
                host,
            })
        }
        CommandId::ConfigPush => Action::Push { host },
        CommandId::HostAdd | CommandId::HostSet | CommandId::HostRm => {
            if invocation.arguments.contains_key("permissions") {
                external(caller)?;
                let mode = text(invocation, "permissions");
                if invocation.command != CommandId::HostSet {
                    return Err(error("invalid_value", "use host set for permissions"));
                }
                return permission(service, caller, invocation, key, mode).await;
            }
            if flag(invocation, "uninstall") {
                external(caller)?;
                let id = text(invocation, "id");
                if id == service.host {
                    return Err(error("invalid_value", "cannot remove the controller"));
                }
                let body = json!({"schema":"airship/uninstall/v1","controller":service.host,"self":id,"keep_data":false,"stop_units":false});
                let apply = Invocation {
                    command: CommandId::InternalHostApply,
                    arguments: Default::default(),
                    options: invocation
                        .options
                        .iter()
                        .filter(|(key, _)| key.as_str() == "dry_run")
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                };
                let mut result =
                    remote(service, caller, apply.clone(), id, Some(body.to_string())).await?;
                if invocation.options.get("dry_run") != Some(&json!(true)) {
                    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
                    while result["completed"] != true {
                        if result["maintenance"] != true || tokio::time::Instant::now() >= deadline
                        {
                            return Err(error(
                                "unreachable",
                                "remote uninstall completion is unconfirmed; inventory retained",
                            ));
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        match remote(service, caller, apply.clone(), id, Some(body.to_string()))
                            .await
                        {
                            Ok(data) => result = data,
                            Err(failure)
                                if ["unreachable", "service_unavailable", "busy", "store_busy"]
                                    .contains(&failure.code.as_str()) => {}
                            Err(failure) => return Err(failure),
                        }
                    }
                }
            }
            let mut fields = serde_json::Map::new();
            for name in [
                "ssh",
                "label",
                "slots",
                "heavy_slots",
                "min_free_pct",
                "min_disk_gb",
                "tags",
                "accepts",
                "evacuate_target",
                "extra_path",
            ] {
                if let Some(value) = invocation
                    .arguments
                    .get(name)
                    .filter(|value| !value.is_null())
                {
                    let value = if ["tags", "accepts", "extra_path"].contains(&name) {
                        json!(
                            value
                                .as_str()
                                .unwrap_or_default()
                                .split(',')
                                .filter(|part| !part.is_empty())
                                .collect::<Vec<_>>()
                        )
                    } else if name == "evacuate_target" {
                        json!(value == "on")
                    } else if ["slots", "heavy_slots", "min_free_pct", "min_disk_gb"]
                        .contains(&name)
                    {
                        let number = value
                            .as_i64()
                            .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
                            .ok_or_else(|| error("invalid_value", "invalid host capacity"))?;
                        json!(number)
                    } else {
                        value.clone()
                    };
                    fields.insert(name.into(), value);
                }
            }
            Action::Host {
                id: text(invocation, "id").into(),
                fields,
                action: match invocation.command {
                    CommandId::HostAdd => HostAction::Add,
                    CommandId::HostSet => HostAction::Set,
                    _ if !flag(invocation, "force") => HostAction::RemoveChecked,
                    _ => HostAction::Remove { force: true },
                },
            }
        }
        _ => return Err(error("bad_args", "unknown configuration mutation")),
    };
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(storage_error)?
        .at_policy(framework::policy(service).await?);
    if invocation.command == CommandId::HostAdd
        && service.host == "local"
        && service.home.join("identity").exists()
        && invocation.options.get("dry_run") != Some(&json!(true))
    {
        external(caller)?;
        let preview = service
            .writer
            .submit(DbRequest::ConfigWrite(Request {
                authorization: authorization.clone(),
                generation: service.generation.clone(),
                key: RequestKey {
                    random: key.random.clone(),
                    issued_at: key.issued_at,
                },
                action: action.clone(),
                dry_run: true,
            }))
            .await
            .map_err(storage_error)?;
        let DbReply::ConfigWritten(preview) = preview else {
            return Err(error("internal", "unexpected host addition preview reply"));
        };
        let preview = preview?;
        let target = preview["config"]["self"].as_str().ok_or_else(|| {
            error(
                "internal",
                "host addition preview omitted controller identity",
            )
        })?;
        rotate_controller(service, caller, target).await?;
    }
    let reply = service
        .writer
        .submit(DbRequest::ConfigWrite(Request {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random.clone(),
                issued_at: key.issued_at,
            },
            action,
            dry_run: invocation.options.get("dry_run") == Some(&Value::Bool(true)),
        }))
        .await
        .map_err(storage_error)?;
    match reply {
        DbReply::ConfigWritten(result) => {
            let renamed = match &result {
                Ok(data) => !data["controller_renamed"].is_null(),
                Err(e) => !e.details["controller_renamed"].is_null(),
            };
            if renamed {
                service.stop.send_replace(true);
                return Ok((result?, None));
            }
            if invocation.options.get("dry_run") == Some(&json!(true)) {
                return Ok((result?, None));
            }
            let mut data = match result {
                Ok(data) => data,
                Err(failure) if failure.code == "partial" => failure.details,
                Err(failure) => return Err(failure),
            };
            refresh_path(service).await?;
            if invocation.command == CommandId::HostAdd && flag(invocation, "no_deploy") {
                data["deployed"] = json!(false);
                return Ok((data, None));
            }
            if invocation.command == CommandId::HostAdd && !flag(invocation, "no_deploy") {
                let id = text(invocation, "id");
                let deployed =
                    super::host_cmds::deploy_one(service, caller, id, key.clone(), false, None)
                        .await?;
                let mut check = Invocation {
                    command: CommandId::HostCheck,
                    arguments: Default::default(),
                    options: Default::default(),
                };
                check.arguments.insert("id".into(), json!(id));
                let (health, _) = super::host_cmds::dispatch(service, caller, &check, None).await?;
                data["deployed"] = deployed["ok"].clone();
                data["check"] = health["hosts"][id].clone();
                return Ok((data, None));
            }
            let (pushed, stale, reasons) = push_pending_detailed(service, caller, false).await?;
            data["remote_pushed"] = json!(pushed);
            data["stale"] = json!(stale);
            data["hosts"] = json!(reasons);
            if !stale.is_empty() {
                let mut failure = error("partial", stale_message("configuration saved", &reasons));
                failure.details = data;
                return Err(failure);
            }
            Ok((data, None))
        }
        _ => Err(error("internal", "unexpected configuration writer reply")),
    }
}

async fn permission(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: airship_protocol::ipc::RequestKey,
    mode: &str,
) -> DispatchResult {
    let action = Action::Permissions {
        id: text(invocation, "id").into(),
        mode: mode.into(),
        confirmation: invocation
            .arguments
            .get("confirm")
            .and_then(Value::as_str)
            .map(String::from),
        apply: invocation
            .arguments
            .get("apply")
            .and_then(Value::as_str)
            .map(String::from),
    };
    let reply = service
        .writer
        .submit(DbRequest::ConfigWrite(Request {
            authorization: Authorization::for_caller(caller, false, None)
                .map_err(storage_error)?
                .at_policy(framework::policy(service).await?),
            generation: service.generation.clone(),
            key: RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            },
            action,
            dry_run: invocation.options.get("dry_run") == Some(&json!(true)),
        }))
        .await
        .map_err(storage_error)?;
    match reply {
        DbReply::ConfigWritten(result) => {
            if invocation.options.get("dry_run") == Some(&json!(true)) {
                return Ok((result?, None));
            }
            let mut data = match result {
                Ok(data) => data,
                Err(failure) if failure.code == "partial" => failure.details,
                Err(failure) => return Err(failure),
            };
            let (pushed, stale, reasons) = push_pending_detailed(service, caller, false).await?;
            data["remote_pushed"] = json!(pushed);
            data["stale"] = json!(stale);
            data["hosts"] = json!(reasons);
            if !stale.is_empty() {
                let mut failure = error(
                    "partial",
                    stale_message("permission change saved", &reasons),
                );
                failure.details = data;
                return Err(failure);
            }
            Ok((data, None))
        }
        _ => Err(error("internal", "unexpected permission reply")),
    }
}

async fn control(
    service: &Service,
    request: airship_engine::config::control::Request,
) -> Result<Value, ErrorRecord> {
    match service
        .writer
        .submit(DbRequest::ConfigControl(request))
        .await
        .map_err(storage_error)?
    {
        DbReply::ConfigControlled(data) => Ok(data),
        _ => Err(error("internal", "unexpected configuration control reply")),
    }
}
pub(super) async fn show(service: &Service, invocation: &Invocation) -> DispatchResult {
    let id = text(invocation, "id");
    let mut data = control(
        service,
        airship_engine::config::control::Request::Show(id.into()),
    )
    .await
    .map_err(|e| {
        if e.code == "operation_not_found" {
            error("host_not_found", "unknown inventory host")
        } else {
            e
        }
    })?;
    let adapter = airship_engine::runtimes::claude::Claude {
        capabilities: Default::default(),
        efforts: Vec::new(),
        effort_source: airship_engine::runtimes::claude::EffortSource::Explicit,
        hook_command: Vec::new(),
        statusline_settings: Value::Null,
    };
    let other = airship_engine::runtimes::codex::Codex::default();
    let mut flags = json!({});
    for mode in ["ask", "auto", "unattended"] {
        flags["claude"][mode] = adapter
            .permission_argv(mode, false)
            .map(|v| json!(v))
            .unwrap_or(Value::Null);
        flags["codex"][mode] = other
            .permission_argv(mode, "tui")
            .map(|v| json!(v))
            .unwrap_or(Value::Null);
    }
    data["permissions"]["flags"] = flags;
    Ok((data, None))
}
pub(super) async fn notify(service: &Service) -> Result<(), ErrorRecord> {
    if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1")
        || std::env::var("AIRSHIP_TEST").as_deref() == Ok("1")
    {
        return Ok(());
    }
    let raw = units::raw_config(&service.home)?;
    if raw["notify"]["desktop"] == false {
        return Ok(());
    }
    let notice = control(
        service,
        airship_engine::config::control::Request::Notification,
    )
    .await?;
    if notice.is_null() {
        return Ok(());
    }
    let message = notice["message"].as_str().unwrap_or_default().to_owned();
    let delivered = tokio::task::spawn_blocking(move || {
        use std::process::{Command, Stdio};
        let mut command = if cfg!(target_os="macos") {
            let mut command = Command::new("/usr/bin/osascript");
            command.args(["-e", "on run argv\ndisplay notification (item 1 of argv) with title \"Airship\"\nend run", "--", &message]);
            command
        } else {
            let mut command = Command::new("/usr/bin/notify-send");
            command.args(["Airship", &message]);
            command
        };
        let Ok(mut child) = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return false; };
        let deadline = std::time::Instant::now()+Duration::from_secs(5);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if std::time::Instant::now()<deadline => std::thread::sleep(Duration::from_millis(10)),
                _ => { let _=child.kill(); let _=child.wait(); return false; }
            }
        }
    }).await.map_err(|e| error("internal", e.to_string()))?;
    control(
        service,
        airship_engine::config::control::Request::NotificationFinished {
            operation: notice["operation"].as_str().unwrap_or_default().into(),
            host: notice["host"].as_str().unwrap_or_default().into(),
            delivered,
        },
    )
    .await?;
    Ok(())
}

pub(super) async fn tags(service: &Service) -> Result<(), ErrorRecord> {
    let Some(context) = &service.units else {
        return Ok(());
    };
    let rows = control(
        service,
        airship_engine::config::control::Request::PendingTags,
    )
    .await?;
    for row in rows.as_array().into_iter().flatten() {
        let saved = row.clone();
        let server = context.launcher.server.clone();
        let published = tokio::task::spawn_blocking(move || {
            server.publish_host_tag(
                saved["pane"].as_str().unwrap_or_default(),
                saved["name"].as_str().unwrap_or_default(),
                saved["launch"].as_str().unwrap_or_default(),
                saved["host"].as_str().unwrap_or_default(),
            )
        })
        .await
        .map_err(|e| error("internal", e.to_string()))?;
        if published.is_ok() {
            control(
                service,
                airship_engine::config::control::Request::TagApplied {
                    unit: row["unit"].as_str().unwrap_or_default().into(),
                    launch: row["launch"].as_str().unwrap_or_default().into(),
                },
            )
            .await?;
        }
    }
    Ok(())
}

pub(super) async fn remote(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: Invocation,
    host: &str,
    body: Option<String>,
) -> Result<Value, ErrorRecord> {
    remote_context(service, caller, invocation, host, body, None).await
}

async fn remote_context(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: Invocation,
    host: &str,
    body: Option<String>,
    alternate: Option<airship_engine::transport::inventory::Context>,
) -> Result<Value, ErrorRecord> {
    let key = RequestKey::generate(SystemClock.now()).map_err(storage_error)?;
    let (accepted, mut notices) = tokio::sync::mpsc::channel(8);
    let forwarded = bridge::forward_with_context(
        service,
        caller,
        bridge::ForwardInput {
            invocation,
            key: airship_protocol::ipc::RequestKey {
                random: key.random,
                issued_at: key.issued_at,
            },
            body,
        },
        host,
        accepted,
        alternate,
    );
    let mut forwarded = Box::pin(forwarded);
    loop {
        match race(forwarded.as_mut(), notices.recv()).await {
            Left(result) => {
                return match result? {
                    Message::Reply { envelope, .. } if envelope.ok => Ok(envelope.data),
                    Message::Reply { envelope, .. } => Err(envelope.error.unwrap_or_else(|| {
                        error("unreachable", "remote request failed without details")
                    })),
                    _ => Err(error("unreachable", "remote request did not complete")),
                };
            }
            Right(Some((_, delivered))) => {
                let _ = delivered.send(());
            }
            Right(None) => {
                return match forwarded.await? {
                    Message::Reply { envelope, .. } if envelope.ok => Ok(envelope.data),
                    Message::Reply { envelope, .. } => Err(envelope
                        .error
                        .unwrap_or_else(|| error("unreachable", "remote request failed"))),
                    _ => Err(error("unreachable", "remote request did not complete")),
                };
            }
        }
    }
}
fn stale_message(
    prefix: &str,
    reasons: &std::collections::BTreeMap<String, ErrorRecord>,
) -> String {
    format!(
        "{prefix}; {}",
        reasons
            .iter()
            .map(|(host, failure)| format!("{host}: {} ({})", failure.message, failure.code))
            .collect::<Vec<_>>()
            .join("; ")
    )
}

pub(super) async fn push_pending(
    service: &Service,
    caller: &mut VerifiedCaller,
    retry: bool,
) -> Result<(Vec<String>, Vec<String>), ErrorRecord> {
    let (pushed, stale, _) = push_pending_detailed(service, caller, retry).await?;
    Ok((pushed, stale))
}

async fn push_pending_detailed(
    service: &Service,
    caller: &mut VerifiedCaller,
    retry: bool,
) -> Result<
    (
        Vec<String>,
        Vec<String>,
        std::collections::BTreeMap<String, ErrorRecord>,
    ),
    ErrorRecord,
> {
    let rows = control(
        service,
        if retry {
            airship_engine::config::control::Request::RetryPush
        } else {
            airship_engine::config::control::Request::PendingPush
        },
    )
    .await?;
    let mut pushed = Vec::new();
    let mut stale = Vec::new();
    let mut reasons = std::collections::BTreeMap::new();
    for row in rows
        .as_array()
        .into_iter()
        .flatten()
        .take(if retry { 1 } else { 64 })
    {
        let host = row["host"]
            .as_str()
            .ok_or_else(|| error("internal", "pending push host missing"))?;
        let digest = row["digest"]
            .as_str()
            .ok_or_else(|| error("internal", "pending push digest missing"))?;
        control(
            service,
            airship_engine::config::control::Request::PushAttempt {
                host: host.into(),
                digest: digest.into(),
            },
        )
        .await?;
        let invocation = Invocation {
            command: CommandId::InternalHostApply,
            arguments: Default::default(),
            options: Default::default(),
        };
        let result = remote(
            service,
            caller,
            invocation,
            host,
            row["body"].as_str().map(String::from),
        )
        .await;
        let result = result.and_then(|data| {
            if data["digest"] == digest {
                Ok(data)
            } else {
                Err(error(
                    "delegation_invalid",
                    "host publication digest was not acknowledged",
                ))
            }
        });
        if result.is_ok() {
            control(
                service,
                airship_engine::config::control::Request::PushAcknowledged {
                    host: host.into(),
                    digest: digest.into(),
                },
            )
            .await?;
            pushed.push(host.into());
        } else if let Err(failure) = result {
            reasons.insert(host.into(), failure);
            stale.push(host.into());
        }
    }
    Ok((pushed, stale, reasons))
}
pub(super) async fn apply_host(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    body: Option<&str>,
) -> DispatchResult {
    external(caller)?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only caller cannot apply host configuration",
        ));
    }
    let airship_engine::identity::VerificationEvidence::Delegated(evidence) =
        caller.verification_evidence()
    else {
        return Err(error(
            "delegation_invalid",
            "host apply requires authenticated controller delegation",
        ));
    };
    let binding = evidence.binding();
    if binding.destination.identity.host != service.host {
        return Err(error("delegation_invalid", "delegated target mismatch"));
    }
    if let Some(body) = body.and_then(|body| serde_json::from_str::<Value>(body).ok()) {
        if body["schema"] == "airship/host-upgrade/v1" {
            return super::host_cmds::upgrade_control(service, caller, &body, key).await;
        }
        if body["schema"] == "airship/controller-rename/v1" {
            let previous: airship_protocol::ipc::HostHome =
                serde_json::from_value(body["previous"].clone())
                    .map_err(|_| error("bad_args", "invalid previous controller"))?;
            let replacement: airship_engine::transport::Enrollment =
                serde_json::from_value(body["replacement"].clone())
                    .map_err(|_| error("bad_args", "invalid replacement controller"))?;
            let migration = body["phase"] == "migrate";
            if body["self"] != service.host
                || (!migration && binding.origin.identity != previous)
                || (migration && binding.origin != replacement.endpoint)
                || !["rotate", "migrate"].contains(&body["phase"].as_str().unwrap_or_default())
            {
                return Err(error(
                    "delegation_invalid",
                    "controller rotation channel does not match its phase",
                ));
            }
            let action = if migration {
                airship_engine::transport::inventory::Request::MigrateHost {
                    previous,
                    replacement,
                }
            } else {
                airship_engine::transport::inventory::Request::RotateHost {
                    previous,
                    replacement,
                }
            };
            airship_engine::transport::inventory::request(&service.writer, action)
                .await
                .map_err(storage_error)?;
            return Ok((
                json!({"phase":body["phase"],"replacement":body["replacement"],"host":service.host}),
                None,
            ));
        }
        if body["schema"] == "airship/uninstall/v1" {
            let document = airship_engine::config::document::Document::load(&service.home)?;
            let enrolled = airship_engine::config::document::read(&service.home.join("host.json"))?;
            if document.controller
                || body["controller"] != binding.origin.identity.host
                || body["self"] != service.host
                || enrolled["controller"] != binding.origin.identity.host
            {
                return Err(error(
                    "delegation_invalid",
                    "uninstall does not match enrolled controller and destination",
                ));
            }
            let mut uninstall = Invocation {
                command: CommandId::Uninstall,
                arguments: Default::default(),
                options: invocation.options.clone(),
            };
            for key in ["keep_data", "stop_units"] {
                if body[key] == true {
                    uninstall.arguments.insert(key.into(), json!(true));
                }
            }
            return install::uninstall(service, caller, &uninstall).await;
        }
    }
    let key = key.ok_or_else(|| error("bad_args", "host apply requires a request key"))?;
    super::framework_cmds::validate_sync(
        body.ok_or_else(|| error("bad_args", "delegated host document is missing"))?,
    )?;
    let reply = service
        .writer
        .submit(DbRequest::HostApply(
            airship_engine::config::host_apply::Request {
                authorization: Authorization::for_caller(caller, false, None)
                    .map_err(storage_error)?
                    .at_policy(framework::policy(service).await?),
                generation: service.generation.clone(),
                source: binding.origin.identity.host.clone(),
                source_generation: binding.origin.generation.clone(),
                key: RequestKey {
                    random: key.random,
                    issued_at: key.issued_at,
                },
                body: body
                    .ok_or_else(|| error("bad_args", "delegated host document is missing"))?
                    .into(),
                dry_run: invocation.options.get("dry_run") == Some(&json!(true)),
            },
        ))
        .await
        .map_err(storage_error)?;
    match reply {
        DbReply::HostApplied(result) => {
            let data = result?;
            if invocation.options.get("dry_run") != Some(&json!(true)) {
                refresh_path(service).await?;
            }
            if let Some(peers) = body
                .and_then(|body| serde_json::from_str::<Value>(body).ok())
                .and_then(|body| body.get("deployment_peers").cloned())
            {
                let peers = serde_json::from_value(peers).map_err(|_| {
                    error(
                        "delegation_invalid",
                        "invalid deployment enrollment inventory",
                    )
                })?;
                airship_engine::transport::inventory::request(
                    &service.writer,
                    airship_engine::transport::inventory::Request::EnrollPeers {
                        controller: binding.origin.identity.clone(),
                        peers,
                    },
                )
                .await
                .map_err(storage_error)?;
            }
            Ok((data, None))
        }
        _ => Err(error("internal", "unexpected host apply reply")),
    }
}
pub(super) async fn retry(service: &Service) -> Result<(), ErrorRecord> {
    if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1") {
        return Ok(());
    }
    if control(service, airship_engine::config::control::Request::RetryPush)
        .await?
        .as_array()
        .is_some_and(Vec::is_empty)
    {
        return Ok(());
    }
    let own = NativeProcessInspector
        .inspect(std::process::id())
        .map_err(|e| error("caller_unverified", e.to_string()))?;
    let roots = service.current_roots().await?;
    let mut caller = identity::verify_local(
        identity::PeerCredentials {
            uid: own.identity.uid,
            gid: own.gid,
            pid: Some(own.identity.pid),
        },
        &NativeProcessInspector,
        &scope(&service.host, service.uid, &roots),
    )
    .map_err(|e| error(e.code(), e.to_string()))?;
    external(&caller)?;
    push_pending(service, &mut caller, true).await?;
    Ok(())
}

pub(super) async fn rotate_controller(
    service: &Service,
    caller: &mut VerifiedCaller,
    target: &str,
) -> Result<(), ErrorRecord> {
    use airship_engine::transport::inventory::{
        self, Reply as TrustReply, Request as TrustRequest,
    };
    external(caller)?;
    service
        .identity_maintenance
        .store(true, std::sync::atomic::Ordering::Release);
    service
        .maintenance
        .store(true, std::sync::atomic::Ordering::Release);
    let result=async {
        let TrustReply::Rename(plan)=inventory::request(&service.writer,TrustRequest::PrepareRename(target.into())).await.map_err(storage_error)? else {return Err(error("internal","unexpected controller rotation reply"))};
        for peer in &plan.peers {
            let host=&peer.endpoint.identity.host;
            let apply=Invocation {command:CommandId::InternalHostApply,arguments:Default::default(),options:Default::default()};
            let mut acknowledged=false;
            for _ in 0..3 {
                let migrate=json!({"schema":"airship/controller-rename/v1","self":host,"previous":plan.previous,"replacement":plan.replacement,"phase":"migrate"});
                if let Ok(data)=remote_context(service,caller,apply.clone(),host,Some(migrate.to_string()),Some(plan.context.clone())).await {
                    if data["phase"]!="migrate" || data["replacement"]!=migrate["replacement"] {return Err(error("delegation_invalid","controller rotation acknowledgement differs"));}
                    acknowledged=true;break;
                }
                let rotate=json!({"schema":"airship/controller-rename/v1","self":host,"previous":plan.previous,"replacement":plan.replacement,"phase":"rotate"});
                let _=remote_context(service,caller,apply.clone(),host,Some(rotate.to_string()),None).await;
            }
            if !acknowledged {return Err(error("unreachable","controller trust rotation is pending; retry the same command"));}
            inventory::request(&service.writer,TrustRequest::RenameAcknowledged(host.into())).await.map_err(storage_error)?;
        }
        inventory::request(&service.writer,TrustRequest::ActivateRename(target.into())).await.map_err(storage_error)?;
        Ok(())
    }.await;
    if airship_engine::transport::rename::pending_target(&service.home)
        .map_err(storage_error)?
        .is_none()
    {
        service
            .maintenance
            .store(false, std::sync::atomic::Ordering::Release);
        service
            .identity_maintenance
            .store(false, std::sync::atomic::Ordering::Release);
    }
    result
}

async fn refresh_path(service: &Service) -> Result<(), ErrorRecord> {
    if let Some(context) = &service.units {
        let temporary = std::env::var_os("TMUX_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let socket = context
            .launcher
            .server
            .socket()
            .path(service.uid, &temporary);
        match std::fs::symlink_metadata(socket) {
            Err(failure) if failure.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(failure) => return Err(error("unreachable", failure.to_string())),
            Ok(_) => {}
        }
        context
            .launcher
            .server
            .on_blocking_pool(|server| {
                if server.read().running()? {
                    server.refresh_path()?;
                }
                Ok(())
            })
            .await
            .map_err(|failure| error("unreachable", failure.to_string()))?;
    }
    Ok(())
}
