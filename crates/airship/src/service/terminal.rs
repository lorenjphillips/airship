use super::*;
use airship_engine::{host::tmux::Socket, runtimes::Observation, units::Unit};

async fn unit(service: &Service, target: &str) -> Result<Unit, ErrorRecord> {
    let name = match target.split_once(':') {
        Some((host, name)) if host == service.host => name,
        Some(_) => {
            return Err(error(
                "host_not_found",
                "requested host is not this service",
            ));
        }
        None => target,
    };
    units::snapshot(service)
        .await?
        .units
        .into_iter()
        .find(|unit| unit.closed.is_none() && (unit.name == name || unit.id == target))
        .ok_or_else(|| error("unit_not_found", "unit was not found"))
}

pub(super) async fn dispatch(service: &Service, invocation: &Invocation) -> DispatchResult {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context is unavailable"))?;
    let target = text(invocation, "target");
    let unit = unit(service, target).await?;
    let public = observations::public_unit(service, &unit).await?;
    let activity = public["activity"].as_str().unwrap_or("unknown");
    let data = match invocation.command {
        CommandId::Peek => {
            let lines = text(invocation, "lines")
                .parse::<usize>()
                .ok()
                .filter(|lines| (1..=2000).contains(lines))
                .ok_or_else(|| error("invalid_value", "lines must be between 1 and 2000"))?;
            if flag(invocation, "escapes") {
                return Err(ErrorRecord::not_implemented("peek --escapes"));
            }
            let output = if let Some(pane) = &unit.pane {
                let pane = pane.clone();
                context
                    .launcher
                    .server
                    .read()
                    .on_blocking_pool(move |server| {
                        if server.panes()?.iter().any(|row| row.id == pane) {
                            server.capture(&pane, lines, false)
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
            let projection = observations::projection(service, &unit).await?;
            let observation =
                serde_json::from_value::<Observation>(projection.data["observation"].clone()).ok();
            let ready = activity == "idle"
                && observation.as_ref().is_some_and(|observation| {
                    context
                        .read_adapters
                        .get(&unit.spec.runtime)
                        .is_some_and(|adapter| adapter.ready(observation, &projection.data))
                });
            let answered = !service.status().await?.decisions.iter().any(|decision| {
                matches!(&decision.input.asker, Asker::Unit {unit:asker} if (asker == &unit.id || asker == &unit.name) && !matches!(decision.status.as_str(), "answered" | "resolved"))
            });
            let met = condition(until, activity, ready, answered)?;
            json!({"unit":unit.id,"until":until,"met":met,"activity":activity,"waited_s":0})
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
                let pane = unit
                    .pane
                    .ok_or_else(|| error("pane_not_found", "unit has no pane"))?;
                let socket = match context.launcher.server.socket() {
                    Socket::Name(name) => json!({"name":name}),
                    Socket::Path(path) => json!({"path":path}),
                };
                json!({"socket":socket,"target":pane})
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
