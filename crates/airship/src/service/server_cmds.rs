use super::*;
use airship_engine::server::{self, Request};

fn dry_run(invocation: &Invocation) -> bool {
    invocation.options.get("dry_run") == Some(&Value::Bool(true))
}
fn user_home() -> Result<PathBuf, ErrorRecord> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| error("invalid_value", "HOME must be absolute"))
}

pub(super) fn guide(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
) -> Result<Value, ErrorRecord> {
    let format = text(invocation, "format");
    let commands = catalog::COMMANDS
        .iter()
        .filter(|spec| {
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
        })
        .map(|spec| format!("- airship {}: {}", spec.path.join(" "), spec.summary))
        .collect::<Vec<_>>()
        .join("\n");
    let content = guide_text(format, &commands);
    Ok(
        json!({"for":text(invocation,"for_"),"format":format,"text":content,"generated_from":{"version":env!("CARGO_PKG_VERSION"),"framework":service.units.as_ref().map(|context|&context.framework)}}),
    )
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
            let current = status(service).await?;
            if !dry_run(invocation)
                && current["server"]["running"] != true
                && current["server"]["rehost_pending"] == true
            {
                return Err(ErrorRecord::not_implemented(
                    "owned service-manager rehost activation and retirement reconciliation",
                ));
            }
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
            request(
                service,
                Request::Rehost {
                    authorization: Authorization::for_caller(caller, false, None)
                        .map_err(storage_error)?
                        .at_policy(framework::policy(service).await?),
                    plan,
                    dry_run: dry_run(invocation),
                },
            )
            .await?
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
            let commands = catalog::COMMANDS
                .iter()
                .filter(|spec| spec.agent_safe)
                .map(|spec| format!("- airship {}: {}", spec.path.join(" "), spec.summary))
                .collect::<Vec<_>>()
                .join("\n");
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
            let port = invocation
                .arguments
                .get("port")
                .and_then(Value::as_u64)
                .unwrap_or(8765);
            let plan = server::mobile::plan(&service.home, text(invocation, "https_origin"), port)?;
            if !dry_run(invocation) {
                return Err(ErrorRecord::not_implemented(
                    "authenticated mobile app transport and foreground listener ownership",
                ));
            }
            plan
        }
        CommandId::Tour => {
            external(caller)?;
            let runtime = text(invocation, "runtime");
            if !["", "stub", "claude", "codex"].contains(&runtime) {
                return Err(error("invalid_value", "unsupported tour runtime"));
            }
            if !dry_run(invocation) {
                return Err(ErrorRecord::not_implemented(
                    "tour runtime decision producer and byte-exact receipt verification",
                ));
            }
            json!({"steps":[{"name":"plan","ok":true,"ms":0,"detail":"Start two isolated tour units, ask and answer one decision, verify byte-exact delivery, clean up unless --keep"}],"kept":[],"keep":flag(invocation,"keep"),"runtime":if runtime.is_empty(){"stub"}else{runtime},"dry_run":true})
        }
        _ => return Err(ErrorRecord::not_implemented(invocation.command.wire())),
    };
    Ok((data, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generated_skill_and_agents_guidance_have_distinct_formats() {
        let skill = guide_text("skill", "- airship status");
        assert!(skill.starts_with("---\nname: airship\n"));
        assert!(skill.contains("- airship status"));
        assert!(!guide_text("agents-md", "- airship status").contains("---"));
        assert!(!guide_text("md", "- airship status").starts_with("---"));
    }
}
