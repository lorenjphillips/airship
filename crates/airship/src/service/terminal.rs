use super::*;
use airship_engine::{
    host::tmux::{ForeignServer, Pane, Socket},
    runtimes::Observation,
    units::{Unit, lineage},
};

pub(super) fn target_host(target: &str) -> Option<&str> {
    target
        .split_once(':')
        .and_then(|(host, rest)| (!rest.starts_with('%')).then_some(host))
}

async fn unit(service: &Service, target: &str) -> Result<Unit, ErrorRecord> {
    select_unit(
        &service.host,
        target,
        units::snapshot(service).await?.units.clone(),
    )
}

async fn closed_lane(service: &Service, target: &str) -> Result<Option<Unit>, ErrorRecord> {
    let local = target.strip_prefix(&format!("{}:", service.host));
    let name = local.unwrap_or(target);
    let snapshot = units::snapshot(service).await?;
    let lanes = snapshot.units.iter().filter(|unit| {
        let record = || lineage::closed_record(&snapshot.units, &unit.id);
        unit.spec.role == "lane"
            && unit.closed.is_some()
            && (unit.id == name || unit.name == name)
            && record()["moved_to"].is_null()
    });
    Ok(lanes.max_by_key(|unit| unit.closed).cloned())
}

fn select_unit(host: &str, target: &str, units: Vec<Unit>) -> Result<Unit, ErrorRecord> {
    let name = match target.split_once(':') {
        Some((requested, name)) if requested == host => name,
        Some(_) => {
            return Err(error(
                "host_not_found",
                "requested host is not this service",
            ));
        }
        None => target,
    };
    airship_engine::units::resolve_target(&units, name)
        .filter(|unit| unit.closed.is_none())
        .cloned()
        .ok_or_else(|| error("unit_not_found", "unit was not found"))
}

fn line_count(invocation: &Invocation) -> Result<usize, ErrorRecord> {
    text(invocation, "lines")
        .parse::<usize>()
        .ok()
        .filter(|lines| (1..=2000).contains(lines))
        .ok_or_else(|| error("invalid_value", "lines must be between 1 and 2000"))
}

fn socket_value(service: &Service, socket: &Socket) -> Value {
    let temporary = std::env::var_os("TMUX_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let resolved = socket.path(service.uid, &temporary);
    let resolved = resolved.canonicalize().unwrap_or(resolved);
    match socket {
        Socket::Name(name) => json!({"name":name,"resolved":resolved}),
        Socket::Path(path) => json!({"path":path,"resolved":resolved}),
    }
}

fn unit_server(service: &Service, unit: &Unit) -> Result<ForeignServer, ErrorRecord> {
    let server = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context is unavailable"))?
        .launcher
        .server
        .read();
    if unit.spec.socket.is_empty()
        || unit
            .pane
            .as_deref()
            .and_then(airship_engine::host::supervisor::pane_unit)
            .is_some()
    {
        Ok(server)
    } else {
        let socket = if unit.spec.socket.starts_with('/') {
            Socket::Path(unit.spec.socket.clone().into())
        } else {
            Socket::Name(unit.spec.socket.clone())
        };
        server
            .at_socket(socket)
            .map_err(|failure| error("config_invalid", failure.to_string()))
    }
}

async fn unit_pane(service: &Service, unit: &Unit) -> Result<Option<Pane>, ErrorRecord> {
    let Some(pane) = unit.pane.clone() else {
        return Ok(None);
    };
    let root = units::snapshot(service)
        .await?
        .launches
        .iter()
        .find(|launch| launch.id == unit.launch_id)
        .cloned()
        .and_then(|launch| launch.root)
        .map(|root| root.managed().map(|root| root.process))
        .transpose()
        .map_err(storage_error)?;
    let adoption = super::session_cmds::state(service, &unit.id)
        .await?
        .adoption;
    let saved = unit.clone();
    unit_server(service, unit)?
        .on_blocking_pool(move |server| {
            Ok(server.panes()?.into_iter().find(|row| {
                row.id == pane
                    && adoption
                        .as_ref()
                        .is_none_or(|adoption| adoption.verify(row).is_ok())
                    && ((row.unit == saved.name && row.launch == saved.launch_id)
                        || (!saved.spec.socket.is_empty()
                            && root.as_ref().is_some_and(|root| {
                                row.pid == root.pid
                                    && (row.dead
                                        || NativeProcessInspector
                                            .inspect(row.pid)
                                            .is_ok_and(|current| current.identity == *root))
                            })))
            }))
        })
        .await
        .map_err(|failure| error("internal", failure.to_string()))
}

async fn pane_target(
    service: &Service,
    target: &str,
) -> Result<(ForeignServer, Pane), ErrorRecord> {
    let target = target
        .strip_prefix(&format!("{}:", service.host))
        .unwrap_or(target);
    let (requested, pane) = target
        .rsplit_once(':')
        .map_or((None, target), |(server, pane)| (Some(server), pane));
    if !pane.strip_prefix('%').is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    }) {
        return Err(error("invalid_value", "invalid pane reference"));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context is unavailable"))?;
    let managed = context.launcher.server.read();
    let mut servers = vec![("airship".to_owned(), managed.clone())];
    let config = units::raw_config(&service.home)?;
    let watched = config["tmux"]["watch"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| vec![json!("default")]);
    let temporary = std::env::var_os("TMUX_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    for watched in watched {
        let Some(name) = watched.as_str() else {
            return Err(error(
                "config_invalid",
                "tmux.watch entries must be strings",
            ));
        };
        let sockets = if name == "*" {
            let directory = Socket::Name("default".into())
                .path(service.uid, &temporary)
                .parent()
                .map(Path::to_owned)
                .ok_or_else(|| error("internal", "tmux socket directory is unavailable"))?;
            match std::fs::read_dir(directory) {
                Ok(entries) => entries
                    .take(256)
                    .filter_map(Result::ok)
                    .map(|entry| Socket::Path(entry.path()))
                    .collect::<Vec<_>>(),
                Err(failure) if failure.kind() == io::ErrorKind::NotFound => Vec::new(),
                Err(failure) => return Err(error("internal", failure.to_string())),
            }
        } else if name.starts_with('/') {
            vec![Socket::Path(name.into())]
        } else {
            vec![Socket::Name(name.into())]
        };
        for socket in sockets {
            if socket.path(service.uid, &temporary)
                == managed.socket().path(service.uid, &temporary)
            {
                continue;
            }
            let name = match &socket {
                Socket::Name(name) => name.clone(),
                Socket::Path(path) => path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("")
                    .to_owned(),
            };
            let server = managed
                .at_socket(socket)
                .map_err(|failure| error("config_invalid", failure.to_string()))?;
            servers.push((name, server));
        }
    }
    for (name, server) in servers {
        if requested.is_some_and(|requested| requested != name) {
            continue;
        }
        let id = pane.to_owned();
        let found = server
            .on_blocking_pool(move |server| {
                Ok(server.panes()?.into_iter().find(|pane| pane.id == id))
            })
            .await;
        if let Ok(Some(pane)) = found {
            return Ok((server, pane));
        }
    }
    Err(error(
        "pane_not_found",
        "pane was not found on a configured server",
    ))
}

async fn other(service: &Service, invocation: &Invocation) -> DispatchResult {
    if flag(invocation, "shell") {
        return Err(error("invalid_value", "--shell requires a managed unit"));
    }
    let target = text(invocation, "target");
    let (server, pane) = pane_target(service, target).await?;
    if invocation.command == CommandId::Attach {
        return Ok((
            json!({"socket":socket_value(service,server.socket()),"target":pane.id}),
            None,
        ));
    }
    let lines = line_count(invocation)?;
    let escapes = flag(invocation, "escapes");
    let id = pane.id.clone();
    let output = server
        .on_blocking_pool(move |server| server.capture_with_escapes(&id, lines, false, escapes))
        .await
        .map_err(|failure| error("internal", failure.to_string()))?;
    let mut activity = if pane.dead { "stopped" } else { "running" };
    if !pane.dead
        && let Some(adapter) = service
            .units
            .as_ref()
            .and_then(|context| context.read_adapters.get(&pane.command))
    {
        let mut observation = Observation {
            activity: "unknown".into(),
            reason: String::new(),
            since: None,
            blocked: None,
            draft: String::new(),
            turn_active: None,
            session_id: None,
            transcript: None,
            ctx_tokens: None,
            last_message: String::new(),
            model_seen: None,
        };
        adapter.delivery_screen(&output, &mut observation, now() as i64);
        activity = if observation.blocked.is_some() {
            "needs_you"
        } else if adapter.interrupt_complete(&output) {
            "idle"
        } else {
            "working"
        };
    }
    Ok((
        json!({"unit":target,"host":service.host,"target":pane.id,"activity":activity,"lines":output.lines().collect::<Vec<_>>(),"captured_at":now()}),
        None,
    ))
}

pub(super) async fn dispatch(service: &Service, invocation: &Invocation) -> DispatchResult {
    let target = text(invocation, "target");
    if matches!(invocation.command, CommandId::Peek | CommandId::Attach)
        && (target.starts_with('%') || target.contains(":%"))
    {
        return other(service, invocation).await;
    }
    let unit = match unit(service, target).await {
        Err(missing)
            if invocation.command == CommandId::Wait && text(invocation, "until") == "exited" =>
        {
            closed_lane(service, target).await?.ok_or(missing)?
        }
        found => found?,
    };
    let public = observations::public_unit(service, &unit).await?;
    let activity = public["activity"].as_str().unwrap_or("unknown");
    let data = match invocation.command {
        CommandId::Peek => {
            let lines = line_count(invocation)?;
            let escapes = flag(invocation, "escapes");
            let output = if let Some(pane) = unit_pane(service, &unit).await? {
                let pane = pane.id;
                unit_server(service, &unit)?
                    .on_blocking_pool(move |server| {
                        if server.panes()?.iter().any(|row| row.id == pane) {
                            server.capture_with_escapes(&pane, lines, false, escapes)
                        } else {
                            Ok(String::new())
                        }
                    })
                    .await
                    .map_err(|failure| error("internal", failure.to_string()))?
            } else {
                String::new()
            };
            json!({"unit":unit.id,"host":service.host,"target":unit.pane,"activity":activity,"lines":output.lines().collect::<Vec<_>>(),"captured_at":now()})
        }
        CommandId::Wait => {
            let until = text(invocation, "until");
            let ready = until == "ready"
                && activity == "idle"
                && super::delivery::gate(service, &unit)
                    .await
                    .is_ok_and(|(reason, _)| reason.is_empty());
            let answered = !service.status().await?.decisions.iter().any(|decision| {
                matches!(&decision.input.asker, Asker::Unit {unit:asker} if (asker == &unit.id || asker == &unit.name) && !matches!(decision.status.as_str(), "answered" | "resolved"))
            });
            let dead = if until == "exited" && !matches!(activity, "stopped" | "done" | "failed") {
                unit_pane(service, &unit)
                    .await?
                    .is_some_and(|pane| pane.dead)
            } else {
                false
            };
            let met = dead || condition(until, activity, ready, answered)?;
            json!({"unit":unit.id,"host":service.host,"until":until,"met":met,"activity":if dead {"stopped"}else{activity},"waited_s":0})
        }
        CommandId::Attach => {
            if flag(invocation, "shell") {
                if flag(invocation, "nest") {
                    return Err(error("invalid_value", "--shell cannot use --nest"));
                }
                let cwd = &unit.spec.launch.cwd;
                if !Path::new(cwd).is_dir() {
                    let mut failure =
                        error("invalid_value", "unit working directory is unavailable");
                    failure.hint = Some(
                        "Restore the unit working directory, then open the shell again.".into(),
                    );
                    return Err(failure);
                }
                json!({"shell":true,"cwd":cwd})
            } else {
                let pane = unit_pane(service, &unit)
                    .await?
                    .ok_or_else(|| error("pane_not_found", "unit has no pane"))?;
                if airship_engine::host::supervisor::pane_unit(&pane.id).is_some() {
                    json!({"supervisor":unit.launch_id,"target":pane.id})
                } else {
                    let server = unit_server(service, &unit)?;
                    json!({"socket":socket_value(service,server.socket()),"target":pane.id})
                }
            }
        }
        _ => return Err(error("bad_args", "unknown terminal command")),
    };
    Ok((data, None))
}

fn condition(
    until: &str,
    activity: &str,
    ready: bool,
    answered: bool,
) -> Result<bool, ErrorRecord> {
    Ok(match until {
        "idle" => activity == "idle",
        "ready" => ready,
        "exited" => matches!(activity, "stopped" | "done" | "failed"),
        "needs_you" => activity == "needs_you",
        "answered" => answered,
        _ => return Err(error("invalid_value", "invalid wait condition")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_targets_keep_qualified_immutable_identity() -> Result<(), Box<dyn std::error::Error>>
    {
        let unit: Unit = serde_json::from_value(json!({
            "id":"original-unit","name":"display","host":"fixture","launch_id":"launch",
            "session_id":"native-session","pane":"%1","phase":"live","revision":1,"started":1000,"operation_id":"start",
            "spec":{"role":"agent","runtime":"fixture","cwd":"/fixture","permissions":"ask","framework":"none","tags":{},"capabilities":[],"oneshot":false,
            "launch":{"unit":"display","cwd":"/fixture","unit_dir":"/fixture/unit","mode":"tui","permission":"ask","allow":[],"extra_dirs":[],"env":{}}}
        }))?;
        for target in [
            "original-unit",
            "display",
            "fixture:original-unit",
            "fixture:display",
        ] {
            assert!(
                select_unit("fixture", target, vec![unit.clone()])
                    .is_ok_and(|found| found.id == unit.id),
                "{target}"
            );
        }
        for target in ["foreign:original-unit", "foreign:display"] {
            assert!(
                select_unit("fixture", target, vec![unit.clone()])
                    .is_err_and(|failure| failure.code == "host_not_found")
            );
        }
        let mut closed = unit.clone();
        closed.closed = Some(1001);
        let mut replacement = unit.clone();
        replacement.id = "replacement-unit".into();
        assert!(
            select_unit(
                "fixture",
                "fixture:original-unit",
                vec![closed, replacement]
            )
            .is_err_and(|failure| failure.code == "unit_not_found")
        );
        for target in ["%1", "fixture:%1"] {
            assert!(select_unit("fixture", target, vec![unit.clone()]).is_err());
        }
        let mut original = unit.clone();
        original.id = "u-1234567890abcdef1234567890abcdef".into();
        original.name = "z-original".into();
        let mut collision = unit;
        collision.id = "u-abcdef1234567890abcdef1234567890".into();
        collision.name = original.id.clone();
        assert!(airship_engine::units::valid_name(&collision.name));
        assert!(collision.name < original.name);
        for target in [original.id.clone(), format!("fixture:{}", original.id)] {
            assert!(
                select_unit(
                    "fixture",
                    &target,
                    vec![collision.clone(), original.clone()]
                )
                .is_ok_and(|found| found.id == original.id)
            );
            let mut closed = original.clone();
            closed.closed = Some(1001);
            let retained = vec![collision.clone(), closed];
            assert!(
                airship_engine::units::resolve_target(&retained, &original.id)
                    .is_some_and(|unit| unit.closed == Some(1001))
            );
            assert!(
                select_unit("fixture", &target, retained)
                    .is_err_and(|failure| failure.code == "unit_not_found")
            );
        }
        Ok(())
    }

    #[test]
    fn terminal_routes_distinguish_server_and_host_prefixes() {
        assert_eq!(target_host("default:%1"), None);
        assert_eq!(target_host("%1"), None);
        assert_eq!(target_host("fixture:default:%1"), Some("fixture"));
        assert_eq!(target_host("fixture:unit"), Some("fixture"));
    }

    #[test]
    fn wait_conditions_keep_readiness_and_decisions_distinct() -> Result<(), ErrorRecord> {
        assert!(condition("idle", "idle", false, false)?);
        assert!(!condition("ready", "idle", false, false)?);
        assert!(condition("ready", "idle", true, false)?);
        assert!(condition("answered", "working", false, true)?);
        assert!(!condition("answered", "idle", true, false)?);
        for activity in ["stopped", "done", "failed"] {
            assert!(condition("exited", activity, false, false)?);
        }
        assert!(condition("needs_you", "needs_you", false, false)?);
        assert!(condition("invalid", "idle", true, true).is_err());
        Ok(())
    }
}
