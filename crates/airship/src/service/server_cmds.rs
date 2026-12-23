use super::*;
use airship_engine::server::{self, Request};

fn user_home() -> Result<PathBuf, ErrorRecord> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| error("invalid_value", "HOME must be absolute"))
}

pub(crate) fn mobile_plan(home: &Path, invocation: &Invocation) -> Result<Value, ErrorRecord> {
    let port = text(invocation, "port")
        .parse::<u64>()
        .map_err(|_| error("invalid_value", "port must be between 1 and 65535"))?;
    let mut plan = server::mobile::plan(home, text(invocation, "https_origin"), port)?;
    if let Some(groups) = invocation.arguments.get("enable").and_then(Value::as_array) {
        let requested = groups
            .iter()
            .filter_map(Value::as_str)
            .collect::<std::collections::BTreeSet<_>>();
        plan["requested_groups"] = json!(requested);
    }
    Ok(plan)
}

pub(super) fn guide(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
) -> Result<Value, ErrorRecord> {
    let format = text(invocation, "format");
    let commands = command_list(|spec| {
        if matches!(caller.principal(), Principal::Helper { .. }) {
            airship_engine::operations::authorize_callback(
                caller,
                &Invocation {
                    command: spec.id,
                    arguments: Default::default(),
                    options: Default::default(),
                },
                None,
            )
            .is_ok()
        } else {
            spec.agent_safe
        }
    });
    let content = guide_text(format, &commands);
    Ok(
        json!({"for":text(invocation,"for_"),"format":format,"text":content,"generated_from":{"version":env!("CARGO_PKG_VERSION"),"framework":service.units.as_ref().map(|context|&context.framework)}}),
    )
}
fn command_list(allowed: impl Fn(&catalog::CommandSpec) -> bool) -> String {
    catalog::COMMANDS
        .iter()
        .filter(|spec| spec.public() && allowed(spec))
        .map(|spec| format!("- airship {}: {}", spec.path.join(" "), spec.summary))
        .collect::<Vec<_>>()
        .join("\n")
}
fn guide_text(format: &str, commands: &str) -> String {
    let content = format!(
        "# Airship\n\nAirship manages agent units on configured hosts.\n\nUse `airship whoami --json` to inspect your verified caller and capabilities.\nUse `airship send` for managed input. Only the operator answers decisions.\nNever forge a decision answer or infer authority from environment variables.\n\n{commands}\n\nInspect `airship commands --json` and `airship help` for command contracts.\n"
    );
    match format {
        "skill" => format!("---\nname: airship\ndescription: Coordinate managed agent units with Airship commands, verified caller capabilities, and operator decisions.\n---\n\n{content}"),
        "agents-md" => "Use Airship for managed agent coordination. Run `airship whoami --json` and `airship guide` before acting. Send unit input with `airship send`; only the operator answers decisions.\n".into(),
        _ => content,
    }
}
async fn request(service: &Service, request: Request) -> Result<Value, ErrorRecord> {
    match service
        .writer
        .submit(DbRequest::Server(request))
        .await
        .map_err(storage_error)?
    {
        DbReply::Server(result) => result,
        _ => Err(error("internal", "unexpected server command reply")),
    }
}
async fn status(service: &Service) -> Result<Value, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("requirement_missing", "managed tmux context unavailable"))?;
    let saved = request(service, Request::Hosting).await?;
    let temporary = std::env::var_os("TMUX_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    server::status(&context.launcher.server, service.uid, &temporary, saved)
        .await
        .map_err(|failure| error("unreachable", failure.to_string()))
}

pub(super) async fn dispatch(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
) -> DispatchResult {
    let data = match invocation.command {
        CommandId::ServerStatus => status(service).await?,
        CommandId::ServerEnsure => {
            let context = service
                .units
                .as_ref()
                .ok_or_else(|| error("requirement_missing", "managed tmux context unavailable"))?;
            server::ensure(&context.launcher.server, dry_run(invocation))
                .await
                .map_err(|failure| error("unreachable", failure.to_string()))?;
            let mut data = status(service).await?["server"].clone();
            data["dry_run"] = json!(dry_run(invocation));
            data
        }
        CommandId::ServerRehost => {
            external(caller)?;
            let paths = Paths::resolve(&service.home, service.uid)
                .map_err(|failure| error("internal", failure.to_string()))?;
            let current = status(service).await?;
            let socket = current["server"]["socket"]
                .as_str()
                .ok_or_else(|| error("internal", "managed socket unavailable"))?;
            let app = text(invocation, "app");
            let mut plan = server::plan(
                text(invocation, "owner"),
                if app.is_empty() {
                    None
                } else {
                    Some(Path::new(app))
                },
                &user_home()?,
                &paths,
                &units::executable("tmux"),
                Path::new(socket),
            )?;
            plan.socket = current["server"]["socket"]
                .as_str()
                .unwrap_or_default()
                .into();
            plan.running = current["server"]["running"] == true;
            plan.pid = current["server"]["pid"]
                .as_u64()
                .and_then(|pid| u32::try_from(pid).ok());
            plan.hosted_by = current["server"]["hosted_by"].as_str().map(String::from);
            let mut result = request(
                service,
                Request::Rehost {
                    authorization: Authorization::for_caller(caller, false, None)
                        .map_err(storage_error)?
                        .at_policy(framework::policy(service).await?),
                    plan,
                    dry_run: dry_run(invocation),
                },
            )
            .await?;
            if !dry_run(invocation) && current["server"]["running"] != true {
                let context = service.units.as_ref().ok_or_else(|| {
                    error("requirement_missing", "managed tmux context unavailable")
                })?;
                server::ensure(&context.launcher.server, false)
                    .await
                    .map_err(|failure| error("unreachable", failure.to_string()))?;
                result = status(service).await?["server"].clone();
                result["files_outside_home"] = json!(plan_paths(&service.home)?);
            }
            result
        }
        CommandId::SkillInstall => {
            external(caller)?;
            let targets = ["claude", "codex", "print"]
                .into_iter()
                .filter(|target| flag(invocation, target))
                .collect::<Vec<_>>();
            if targets.len() != 1 {
                return Err(error(
                    "bad_args",
                    "choose exactly one of --claude, --codex or --print",
                ));
            }
            let target = targets[0];
            let commands = command_list(|spec| spec.agent_safe);
            let content = guide_text("skill", &commands);
            if target == "print" {
                json!({"target":target,"files":[],"text":content})
            } else {
                let variable = if target == "claude" {
                    "CLAUDE_CONFIG_DIR"
                } else {
                    "CODEX_HOME"
                };
                let root =
                    std::env::var_os(variable)
                        .map(PathBuf::from)
                        .unwrap_or(user_home()?.join(if target == "claude" {
                            ".claude"
                        } else {
                            ".codex"
                        }));
                if !root.is_absolute() {
                    return Err(error("invalid_value", "runtime home must be absolute"));
                }
                request(
                    service,
                    Request::Skill {
                        authorization: Authorization::for_caller(caller, false, None)
                            .map_err(storage_error)?
                            .at_policy(framework::policy(service).await?),
                        target: target.into(),
                        root,
                        content,
                        dry_run: dry_run(invocation),
                    },
                )
                .await?
            }
        }
        CommandId::MobileServe => {
            external(caller)?;
            if !flag(invocation, "operator")
                || matches!(
                    caller.verification_evidence(),
                    identity::VerificationEvidence::Delegated(_)
                )
            {
                return Err(error(
                    "operator_only",
                    "mobile serve requires a local operator",
                ));
            }
            let document = airship_engine::config::document::Document::load(&service.home)?;
            if !document.controller {
                return Err(error(
                    "not_controller",
                    "mobile serve requires the controller",
                ));
            }
            let plan = mobile_plan(&service.home, invocation)?;
            if !dry_run(invocation) {
                request(
                    service,
                    Request::MobileCredential {
                        authorization: Authorization::for_caller(caller, true, None)
                            .map_err(storage_error)?
                            .at_policy(framework::policy(service).await?),
                    },
                )
                .await?;
            }
            plan
        }
        CommandId::Tour => {
            external(caller)?;
            let runtime = text(invocation, "runtime");
            if !["", "stub", "claude", "codex"].contains(&runtime) {
                return Err(error("invalid_value", "unsupported tour runtime"));
            }
            json!({"steps":[{"name":"plan","ok":true,"ms":0,"detail":"Start a tour unit through public admission, send, wait, peek, list and stop; retain it with --keep"}],"kept":[],"keep":flag(invocation,"keep"),"runtime":if runtime.is_empty(){"stub"}else{runtime},"dry_run":dry_run(invocation)})
        }
        _ => return Err(ErrorRecord::not_implemented(invocation.command.wire())),
    };
    Ok((data, None))
}

pub(crate) async fn live_tour(
    home: &Path,
    host: &str,
    invocation: &Invocation,
) -> Result<Value, ErrorRecord> {
    use std::time::Instant;
    let random = airship_engine::operations::random_hex(12).map_err(storage_error)?;
    let name = format!("tour-{}", &random[..12]);
    let marker = format!("tour={random}");
    let runtime = text(invocation, "runtime");
    let runtime = if runtime.is_empty() { "stub" } else { runtime };
    let json_mode = std::env::var("AIRSHIP_JSON").as_deref() == Ok("1")
        || std::env::args().any(|arg| arg == "--json");
    let mut steps = Vec::new();
    let mut owned = false;
    let mut expected_session = String::new();
    let message = format!("Airship tour {random}\nVerbatim: λ --literal \"quoted\".");
    let mut kept = Vec::new();
    let mut interrupted = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .map_err(|_| error("internal", "cannot register tour shutdown"))?;
    let mut terminated = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|_| error("internal", "cannot register tour shutdown"))?;
    let (cancel, mut cancelled) = tokio::sync::watch::channel(false);
    let signals = tokio::spawn(async move {
        tokio::select! { _ = interrupted.recv() => {}, _ = terminated.recv() => {} }
        cancel.send_replace(true);
    });
    let operations = [
        (
            "start",
            CommandId::Start,
            json!({"name":name,"role":"agent","runtime":runtime,"idle":true,"cwd":home,"tag":[marker]}),
        ),
        (
            "wait",
            CommandId::Wait,
            json!({"target":name,"until":"ready"}),
        ),
        (
            "send",
            CommandId::Send,
            json!({"target":name,"text":message}),
        ),
        (
            "wait",
            CommandId::Wait,
            json!({"target":name,"until":"ready"}),
        ),
        (
            "receipt",
            CommandId::Transcript,
            json!({"target":name,"tail":"100"}),
        ),
        (
            "peek",
            CommandId::Peek,
            json!({"target":name,"lines":"100"}),
        ),
        ("ls", CommandId::Ls, json!({})),
    ];
    let result = async {
        for (label, command, arguments) in operations {
            if *cancelled.borrow_and_update() {
                return Err(error("busy", "tour interrupted"));
            }
            let started = Instant::now();
            let operation = Invocation { command, arguments: arguments.as_object().cloned().unwrap_or_default(), options: Default::default() };
            let response = async {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
                loop {
                    let data = crate::client::request(home, operation.clone()).await?;
                    let ready=match command {
                        CommandId::Wait=>data["met"]==true,
                        CommandId::Transcript=>tour_received(&data,&expected_session,&message),
                        _=>true,
                    };
                    if ready {return Ok::<_, ErrorRecord>(data);}
                    if *cancelled.borrow_and_update() {
                        return Err(error("busy", "tour interrupted"));
                    }
                    if tokio::time::Instant::now() >= deadline {
                        return Err(error("timeout", "tour readiness or exact native receipt was not confirmed"));
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }.await;
            if command == CommandId::Start && let Ok(data)=&response {
                owned=true;
                expected_session=data["unit"]["session_id"].as_str().unwrap_or_default().to_owned();
            }
            let step = json!({"name":label,"ok":response.is_ok(),"ms":started.elapsed().as_millis(),"detail":response.as_ref().err().map(|failure|failure.message.as_str()).unwrap_or("completed through public service admission")});
            steps.push(step.clone());
            tour_progress(json_mode,host,&step)?;
            response?;
        }
        Ok::<_, ErrorRecord>(())
    }.await;
    let mut failure = result.err();
    if failure.is_none() && *cancelled.borrow() {
        failure = Some(error("busy", "tour interrupted"));
    }
    if owned && flag(invocation, "keep") && failure.is_none() {
        kept.push(format!("{host}:{name}"));
    } else {
        let show = Invocation {
            command: CommandId::Show,
            arguments: serde_json::Map::from_iter([("target".into(), json!(name))]),
            options: Default::default(),
        };
        let inspected = crate::client::request(home, show).await;
        let matches = inspected
            .as_ref()
            .is_ok_and(|data| data["spec"]["tags"]["tour"] == random);
        if matches {
            let started = Instant::now();
            for (label, command) in [("stop", CommandId::Stop), ("cleanup", CommandId::Close)] {
                let response = crate::client::request(
                    home,
                    Invocation {
                        command,
                        arguments: serde_json::Map::from_iter([("target".into(), json!(name))]),
                        options: Default::default(),
                    },
                )
                .await;
                let step = json!({"name":label,"ok":response.is_ok(),"ms":started.elapsed().as_millis(),"detail":if response.is_ok(){"tour unit cleaned up"}else{"tour cleanup requires inspection"}});
                steps.push(step.clone());
                if let Err(error) = tour_progress(json_mode, host, &step)
                    && failure.is_none()
                {
                    failure = Some(error);
                }
                if let Err(error) = response {
                    if failure.is_none() {
                        failure = Some(error);
                    }
                    break;
                }
            }
        } else if owned && failure.is_none() {
            failure = Some(error(
                "busy",
                "tour cleanup ownership could not be verified",
            ));
        }
    }
    signals.abort();
    let data = json!({"steps":steps,"kept":kept});
    if let Some(mut failure) = failure {
        if !failure.details.is_object() {
            failure.details = json!({});
        }
        failure.details["data"] = data;
        failure.details["unit"] = json!(format!("{host}:{name}"));
        failure.details["retry"] = json!(false);
        return Err(failure);
    }
    Ok(data)
}

fn plan_paths(home: &Path) -> Result<Vec<PathBuf>, ErrorRecord> {
    Ok(airship_engine::install::state(home)
        .map_err(storage_error)?
        .unwrap_or_default()
        .outside
        .into_iter()
        .filter(|record| {
            [
                "party.airship.tmux",
                "party.airship.app.tmux",
                "airship-tmux.service",
            ]
            .contains(&record.label.as_str())
        })
        .map(|record| record.path)
        .collect())
}

fn tour_received(data: &Value, session: &str, message: &str) -> bool {
    !session.is_empty()
        && data["session_id"] == session
        && data["events"].as_array().is_some_and(|events| {
            events.iter().any(|event| {
                event["kind"] == "user" && event["text"] == message && event["truncated"] != true
            })
        })
}
fn tour_progress(json_mode: bool, host: &str, step: &Value) -> Result<(), ErrorRecord> {
    use std::io::Write;
    if json_mode {
        let progress = json!({"schema":"airship/v1","command":"tour","host":host,"event":{"ts":now(),"type":"step","step":step}});
        writeln!(std::io::stdout().lock(), "{progress}")
            .map_err(|_| error("busy", "tour output closed"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tour_receipts_require_the_exact_user_text_and_original_session() {
        let message = "λ --literal\nquoted \"value\"";
        let valid = json!({"session_id":"session-a","events":[{"kind":"user","text":message,"truncated":false}]});
        assert!(tour_received(&valid, "session-a", message));
        assert!(!tour_received(&valid, "session-b", message));
        assert!(!tour_received(&valid, "session-a", "literal"));
        let mut changed = valid.clone();
        changed["events"][0]["kind"] = json!("assistant");
        assert!(!tour_received(&changed, "session-a", message));
        let mut changed = valid;
        changed["events"][0]["truncated"] = json!(true);
        assert!(!tour_received(&changed, "session-a", message));
    }
    #[test]
    fn generated_guidance_lists_public_commands_in_distinct_formats() {
        let commands = command_list(|_| true);
        assert!(commands.contains("- airship queue ls: "));
        for spec in catalog::COMMANDS.iter().filter(|spec| !spec.public()) {
            let line = format!("- airship {}: ", spec.path.join(" "));
            assert!(!commands.contains(&line), "{line}");
        }
        let skill = guide_text("skill", "- airship status");
        assert!(skill.starts_with("---\nname: airship\n"));
        assert!(skill.contains("- airship status"));
        assert!(!guide_text("agents-md", "- airship status").contains("---"));
        assert!(!guide_text("md", "- airship status").starts_with("---"));
    }
}
