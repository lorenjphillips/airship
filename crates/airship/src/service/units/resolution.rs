use super::*;
use airship_engine::framework::commands as tiers;

pub(super) fn resolve(
    home: &Path,
    active_framework: &str,
    runtimes: &BTreeMap<String, Arc<dyn Runtime + Send + Sync>>,
    host: &str,
    parent: Option<String>,
    invocation: &Invocation,
    authority: ResolverAuthority,
) -> Result<ResolvedStart, ErrorRecord> {
    if !flag(invocation, "worktree")
        && ["base", "branch"]
            .iter()
            .any(|key| option(invocation, key).is_some())
    {
        return Err(error("bad_args", "--base and --branch require --worktree"));
    }
    let document = airship_engine::config::document::Document::load(home)?;
    let config = document.resolved(Some(host), "operator", home)?;
    let raw = document.raw;
    let host_config = &raw["hosts"][host];
    let loader = crate::framework_builtin::loader(home, &raw, false);
    let mut framework = loader.active(
        raw["framework"].as_str().unwrap_or(active_framework),
        &raw["framework_overrides"],
    );
    if let Some(failure) = &framework.failure {
        return Err(error(&failure.code, &failure.message));
    }
    if invocation.command == CommandId::Lane {
        apply_settings(&mut framework, invocation)?;
    }
    let requested = text(invocation, "role");
    let role = framework.roles.get(requested);
    if role.is_none() && !["agent", "lane", "orchestrator"].contains(&requested) {
        return Err(error("role_not_found", "unknown framework role"));
    }
    let kind = role.map(|role| role.kind.as_str()).unwrap_or(requested);
    if invocation.command == CommandId::Lane && kind != "lane" {
        return Err(error("role_refused", "lane requires a lane role"));
    }
    if invocation.command != CommandId::Lane
        && role.is_some_and(|role| role.run.is_some() || role.kind == "lane")
    {
        return Err(error(
            "role_refused",
            "runner roles must use the lane command",
        ));
    }
    if host_config["accepts"]
        .as_array()
        .is_some_and(|accepts| !accepts.iter().any(|value| value == kind))
    {
        return Err(error("no_capacity", "host does not accept this role"));
    }
    if let Some(needs) = role
        .and_then(|role| role.fields.get("needs"))
        .and_then(|needs| needs["host_tags"].as_array())
    {
        let available = host_config["tags"].as_array();
        if needs
            .iter()
            .any(|required| available.is_none_or(|tags| !tags.contains(required)))
        {
            return Err(error(
                "no_capacity",
                "host does not satisfy the role's required tags",
            ));
        }
    }
    let runtime = option(invocation, "runtime")
        .or_else(|| role.and_then(|role| role.runtime.clone()))
        .or_else(|| {
            raw["defaults"][format!("{kind}_runtime")]
                .as_str()
                .map(String::from)
        })
        .or_else(|| Some("claude".into()))
        .ok_or_else(|| error("runtime_not_installed", "runtime is unavailable"))?;
    let host_mode = host_config["permissions"]["mode"].as_str().unwrap_or("ask");
    let permissions = option(invocation, "permissions").unwrap_or_else(|| host_mode.into());
    if rank(&permissions)
        .zip(rank(host_mode))
        .is_none_or(|(unit, host)| unit > host)
    {
        return Err(error(
            "permissions_exceed_host",
            "unit permissions exceed host policy",
        ));
    }
    let cwd = airship_engine::paths::account_home()
        .and_then(|home| {
            airship_engine::paths::working_directory(
                &home,
                start_cwd(invocation).as_deref(),
                &std::env::current_dir()?,
            )
        })
        .map_err(|failure| {
            let mut failure = error(
                "invalid_value",
                format!("Working folder unavailable: {failure}"),
            );
            failure.hint = Some(
                "Choose an existing folder on the selected host, or use ~ for its home.".into(),
            );
            failure
        })?;
    let prompt = if let Some(path) = option(invocation, "prompt_file") {
        let mut body = String::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(16 * 1024 * 1024 + 1).read_to_string(&mut body))
            .map_err(|failure| error("invalid_value", failure.to_string()))?;
        if body.len() > 16 * 1024 * 1024 {
            return Err(error("content_too_large", "prompt exceeds 16 MiB"));
        }
        Some(body)
    } else {
        option(invocation, "prompt")
    };
    if let Some(prompt) = &prompt
        && units::answer_forgery(prompt)
    {
        return Err(error("answer_forgery", "reserved answer marker"));
    }
    let mut capabilities = BTreeSet::new();
    if kind == "orchestrator" {
        capabilities.extend(["refresh", "inbox", "restart", "ask"].map(String::from));
    }
    if let Some(values) = option(invocation, "cap") {
        for value in values.split(',') {
            if let Some(cap) = value.strip_prefix('+') {
                if !["refresh", "inbox", "restart"].contains(&cap) {
                    return Err(error("invalid_value", "unknown capability"));
                }
                if kind != "agent" {
                    return Err(error(
                        "invalid_value",
                        "capability additions require an agent role",
                    ));
                }
                capabilities.insert(cap.into());
            } else if let Some(cap) = value.strip_prefix('-') {
                capabilities.remove(cap);
            } else {
                return Err(error("invalid_value", "capability requires + or -"));
            }
        }
    }
    let mut tags = BTreeMap::new();
    if role.is_some() {
        tags.insert("role".into(), requested.into());
    }
    if let Some(values) = invocation.arguments.get("tag").and_then(Value::as_array) {
        for value in values.iter().filter_map(Value::as_str) {
            let (key, value) = value
                .split_once('=')
                .ok_or_else(|| error("invalid_value", "tag requires key=value"))?;
            tags.insert(key.into(), value.into());
        }
    }
    if option(invocation, "name").is_some_and(|name| !units::valid_name(&name)) {
        return Err(error("invalid_value", "invalid unit name"));
    }
    if let Some(tier) = option(invocation, "tier") {
        tiers::tier(&framework, &config, &tier)?;
    }
    let mut resolved = json!({});
    if let Some(entry) = framework
        .entry_point(&format!(
            "/roles/{}/resolve",
            requested.replace('~', "~0").replace('/', "~1")
        ))
        .map_err(|failure| error(&failure.code, failure.message))?
    {
        if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
            return Err(error(
                "framework_hook_failed",
                "This role requires executable resolution, which is unavailable in dry runs.",
            ));
        }
        let python = host_config["frameworks"]["python"]
            .as_str()
            .or_else(|| raw["frameworks"]["python"].as_str())
            .map(PathBuf::from);
        let context = super::super::framework::context(home, host, python)?;
        let label = framework.document["name"]
            .as_str()
            .unwrap_or("framework")
            .to_owned();
        let mut scope = authority.scope;
        scope.framework_label = label;
        let caller_cwd = if invocation.command == CommandId::Lane {
            cwd.display().to_string()
        } else {
            start_cwd(invocation).unwrap_or_else(|| ".".into())
        };
        let request = json!({"api":1,"hook":"role.resolve","id":requested,"dry_run":invocation.options.get("dry_run")==Some(&Value::Bool(true)),"now":SystemClock.now(),"core":{"version":env!("CARGO_PKG_VERSION")},"framework":{"name":framework.document["name"],"version":framework.document["version"],"dir":entry.directory},"host":{"id":host},"settings":framework.values,"state":{},"input":{"role":requested,"ref":text(invocation,"ref"),"flags":invocation.arguments,"caller":{"unit":parent,"kind":if parent.is_some(){"unit"}else{"external"},"cwd":caller_cwd,"delegated":authority.delegated,"repo":{}}}});
        resolved = super::super::framework::dispatch(
            &authority.launcher.writer,
            &context,
            super::super::framework::Hook {
                entry: &entry,
                hook: "role.resolve",
                id: requested,
                job_id: authority.job_id,
                request,
                scope,
                restrictions: authority.restrictions,
                timeout: Duration::from_secs(60),
                cancelled: authority.cancelled,
            },
        )?
        .value();
        if !resolved.is_object() {
            return Err(error(
                "framework_hook_failed",
                "role resolver result must be an object",
            ));
        }
    }
    let mut invocation = invocation.clone();
    if !invocation.arguments.contains_key("tier")
        && let Some(value) = resolved.get("tier")
    {
        if !value.is_string() {
            return Err(error(
                "framework_hook_failed",
                "invalid role resolver field",
            ));
        }
        invocation.arguments.insert("tier".into(), value.clone());
    }
    let workspace = super::super::worktrees::resolver_request(
        &resolved["cwd"],
        role.and_then(|role| role.fields.get("cwd")),
        (kind == "lane")
            .then(|| {
                super::super::worktrees::role_context(
                    requested,
                    text(&invocation, "ref"),
                    &resolved["vars"],
                )
            })
            .as_ref(),
    )?;
    let invocation = &invocation;
    let resolved_name = resolved
        .get("name")
        .and_then(Value::as_str)
        .map(String::from);
    if let Some(needs) = resolved["needs"]["host_tags"].as_array()
        && needs.iter().any(|required| {
            host_config["tags"]
                .as_array()
                .is_none_or(|tags| !tags.contains(required))
        })
    {
        return Err(error(
            "no_capacity",
            "host does not satisfy the resolver's required tags",
        ));
    }

    let tier = option(invocation, "tier")
        .or_else(|| tiers::role_tiers(&framework, &config).remove(requested));
    let resolved_tier = tier
        .as_deref()
        .map(|name| tiers::tier(&framework, &config, name))
        .transpose()?;
    let selected = if option(invocation, "resume").is_some() {
        None
    } else {
        super::super::tiers::select(
            invocation,
            &config,
            tier.as_deref(),
            role.and_then(|role| role.runtime.as_deref()),
            runtimes,
            &authority.launcher,
        )?
    };
    let runtime = selected
        .as_ref()
        .map_or(runtime, |item| item.runtime.clone());
    if !runtimes.contains_key(&runtime)
        && !(runtime == "none" && role.is_some_and(|role| role.run.is_some()))
    {
        return Err(error(
            "runtime_not_installed",
            "runtime adapter is unavailable",
        ));
    }
    let mut framework_tier = resolved_tier.as_ref().map(|tier| {
        json!({runtime.clone():{
            "model":tier.model.get(&runtime).or_else(||tier.model.get("*")),
            "effort":tier.effort.get(&runtime).or_else(||tier.effort.get("*"))
        }})
    });
    let provider_id = airship_engine::runtimes::providers::resolve_id(
        &raw,
        host,
        &runtime,
        kind,
        tier.as_deref(),
        selected
            .as_ref()
            .map(|item| item.provider.as_deref().unwrap_or(""))
            .or_else(|| invocation.arguments.get("provider").and_then(Value::as_str)),
        role.and_then(|role| role.fields.get("provider"))
            .and_then(Value::as_str),
    );
    let provider = if let Some(id) = provider_id {
        let adapter = runtimes.get(&runtime).map(|runtime| runtime.read_adapter());
        Some(airship_engine::runtimes::providers::launch_metadata(
            &config, adapter, &id,
        )?)
    } else {
        None
    };
    let mut model_config = raw.clone();
    if provider.is_some() {
        if let Some(tier) = framework_tier.as_mut() {
            tier[&runtime]["model"] = Value::Null;
        }
        if let Some(models) = model_config["models"][&runtime].as_object_mut() {
            models.remove("windows");
        }
        if let Some(models) = model_config["hosts"][host]["models"][&runtime].as_object_mut() {
            models.remove("windows");
        }
    }
    let overrides = airship_engine::config::models::Overrides {
        model: option(invocation, "model")
            .or_else(|| selected.as_ref().map(|item| item.model.clone())),
        effort: option(invocation, "effort")
            .or_else(|| selected.as_ref().and_then(|item| item.effort.clone())),
        context: option(invocation, "ctx_limit")
            .as_deref()
            .map(airship_engine::config::models::Limit::parse)
            .transpose()?,
        environment_context: std::env::var("AIRSHIP_CTX_LIMIT")
            .ok()
            .as_deref()
            .map(airship_engine::config::models::Limit::parse)
            .transpose()?,
    };
    let resolution = airship_engine::runtimes::roster::resolve_launch(
        airship_engine::config::models::Request {
            config: &model_config,
            host,
            runtime: &runtime,
            role: kind,
            tier: tier.as_deref(),
            framework_tier: framework_tier.as_ref(),
            overrides: &overrides,
            saved: None,
            moving: false,
            policy: airship_engine::config::models::RuntimePolicy {
                efforts: &[
                    overrides.effort.as_deref(),
                    resolved_tier
                        .as_ref()
                        .and_then(|tier| tier.effort.get(&runtime).or_else(|| tier.effort.get("*")))
                        .map(String::as_str),
                    raw["models"][&runtime][kind]["effort"].as_str(),
                    host_config["models"][&runtime][kind]["effort"].as_str(),
                    raw["models"][&runtime]["default"]["effort"].as_str(),
                    host_config["models"][&runtime]["default"]["effort"].as_str(),
                    tier.as_ref()
                        .and_then(|tier| raw["tiers"][tier][&runtime]["effort"].as_str()),
                    tier.as_ref()
                        .and_then(|tier| host_config["tiers"][tier][&runtime]["effort"].as_str()),
                ]
                .into_iter()
                .flatten()
                .map(String::from)
                .collect::<Vec<_>>(),
                default_percent: None,
                window: None,
                window_source: "unknown",
                ceiling: None,
                roster: &[],
            },
        },
        runtimes.get(&runtime).map(|runtime| runtime.read_adapter()),
        provider.is_some(),
    )?;
    let model = resolution.saved.model;
    let effort = resolution.saved.effort;
    let source = |field: &str, fallback: String| {
        if let Some(name) = &tier
            && selected.is_some()
            && !invocation.arguments.contains_key(field)
        {
            format!("tier-option:{name}")
        } else {
            fallback
        }
    };
    let inputs = units::Inputs {
        ctx_limit: resolution.context_limit,
        ctx_window: resolution.window,
        ctx_limit_source: resolution.saved.context_source,
        window_source: Some(resolution.window_source),
        model_source: Some(source("model", resolution.saved.model_source)),
        effort_source: Some(source("effort", resolution.saved.effort_source)),
        tier_option: selected.is_some(),
        runtime_capabilities: runtimes
            .get(&runtime)
            .map(|runtime| runtime.capabilities())
            .unwrap_or_default(),
    };
    let entropy = launch_id()?;
    let mut bytes = [0; 16];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&entropy[index * 2..index * 2 + 2], 16)
            .map_err(|failure| error("internal", failure.to_string()))?;
    }
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let hex = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let session_id = option(invocation, "resume").unwrap_or_else(|| {
        format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        )
    });
    let mut environment: BTreeMap<String, String> = [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "TERM",
        "TMPDIR",
        "AIRSHIP_TEST_NO_SERVICES",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "GEMINI_HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_DIRS",
        "XDG_DATA_DIRS",
    ]
    .iter()
    .filter_map(|key| std::env::var(key).ok().map(|value| ((*key).into(), value)))
    .chain([
        ("AIRSHIP_HOME".into(), home.display().to_string()),
        ("AIRSHIP_HOST".into(), host.into()),
        (
            "AIRSHIP_BIN".into(),
            std::env::current_exe()
                .map_err(|failure| error("internal", failure.to_string()))?
                .display()
                .to_string(),
        ),
    ])
    .collect();
    if !airship_engine::runtimes::roster::no_runtime(&runtime) {
        super::super::runtime_cmds::apply_selection(
            home,
            &runtime,
            runtimes.get(&runtime).map(|runtime| runtime.read_adapter()),
            option(invocation, "account").as_deref(),
            &mut environment,
        )?;
    }
    let runner = if let Some(entry) = framework
        .entry_point(&format!(
            "/roles/{}/run",
            requested.replace('~', "~0").replace('/', "~1")
        ))
        .map_err(|failure| error(&failure.code, failure.message))?
    {
        let python = host_config["frameworks"]["python"]
            .as_str()
            .or_else(|| raw["frameworks"]["python"].as_str())
            .map(PathBuf::from);
        let executable =
            std::env::current_exe().map_err(|failure| error("internal", failure.to_string()))?;
        let runner_path = std::env::join_paths(
            std::env::split_paths(&airship_engine::config::command_path(
                home,
                &std::env::var_os("PATH").unwrap_or_default(),
            )?)
            .map(|path| {
                if path.is_absolute() {
                    path
                } else {
                    cwd.join(path)
                }
            }),
        )
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
        let runner_invocation = crate::framework_builtin::invocation(
            &entry,
            &executable,
            python.as_deref(),
            &runner_path,
        );
        let (argv, failure) = match runner_invocation {
            Ok(invocation) => (
                std::iter::once(invocation.program.display().to_string())
                    .chain(
                        invocation
                            .arguments
                            .iter()
                            .map(|arg| arg.to_string_lossy().into_owned()),
                    )
                    .collect(),
                None,
            ),
            Err(failure) if failure.code == "hook_interpreter_missing" => (
                vec!["/usr/bin/false".into()],
                Some(
                    json!({"status":"failed","summary":failure.message,"error":{"code":failure.code,"hint":failure.hint},"chips":[],"links":[],"blocked":[],"assumed":[],"denied":[],"data":{}}),
                ),
            ),
            Err(failure) => return Err(error(&failure.code, failure.message)),
        };
        let login_shell = if role
            .is_some_and(|role| role.fields.get("login_shell") == Some(&Value::Bool(true)))
        {
            let shell = std::env::var("SHELL")
                .map_err(|_| error("invalid_value", "login shell is unavailable"))?;
            if !Path::new(&shell).is_absolute() {
                return Err(error("invalid_value", "login shell must be absolute"));
            }
            Some(shell)
        } else {
            None
        };
        Some(units::Runner {
            argv,
            directory: entry.directory.display().to_string(),
            login_shell,
            failure,
            specification: json!({"role":requested,"kind":kind,"ref":text(invocation,"ref"),"flags":invocation.arguments,"vars":resolved["vars"],"runtime":runtime,"model":model,"effort":effort,"tier":tier,"ctx_limit":null,"settings":framework.values,"framework":framework.identity,"repo":resolved["repo"],"branch":resolved["branch"],"base":resolved["base"]}),
        })
    } else {
        None
    };
    let lean = kind == "lane"
        && runner.is_some()
        && framework.values.get("launch.lean") == Some(&Value::Bool(true));
    let session_id = runner.is_none().then_some(session_id);
    let mut brief_context = units::brief::context(&framework, &config, host, home);
    brief_context["unit"]["runtime"] = json!(runtime);
    brief_context["unit"]["role"] = json!(requested);
    brief_context["unit"]["kind"] = json!(kind);
    brief_context["unit"]["dir"] = json!(cwd);
    brief_context["unit"]["parent"] = json!(parent);
    brief_context["unit"]["caps"] = json!({"refresh":capabilities.contains("refresh"),"inbox":capabilities.contains("inbox"),"restart":capabilities.contains("restart")});
    brief_context["runtime"][&runtime] = json!(true);
    brief_context["permission"] = json!({"mode":permissions,"ask":permissions=="ask","auto":permissions=="auto","unattended":permissions=="unattended"});
    brief_context["ref"] = json!(text(invocation, "ref"));
    brief_context["goal"] = json!(prompt.as_deref().unwrap_or(""));
    brief_context["vars"] = resolved
        .get("vars")
        .cloned()
        .unwrap_or_else(|| json!({"title":text(invocation,"ref"),"branch":"","base":""}));
    if let Some(repo) = resolved.get("repo") {
        brief_context["repo"] = repo.clone();
    }
    Ok(ResolvedStart {
        workspace,
        spec: Spec {
            worktree: None,
            runner,
            socket: String::new(),
            inputs,
            role: kind.into(),
            runtime,
            cwd: cwd.display().to_string(),
            tier,
            model: model.clone(),
            effort: effort.clone(),
            permissions: permissions.clone(),
            permission_override: option(invocation, "permissions"),
            framework: framework.identity.clone(),
            parent,
            tags,
            capabilities,
            oneshot: kind == "lane",
            launch: LaunchSpec {
                move_trust: None,
                lean,
                unit: String::new(),
                cwd: cwd.display().to_string(),
                unit_dir: String::new(),
                mode: "tui".into(),
                model,
                provider,
                effort,
                permission: permissions,
                allow: Vec::new(),
                brief: None,
                prompt,
                session_id,
                resume_id: option(invocation, "resume"),
                skills_dir: None,
                extra_dirs: Vec::new(),
                env: environment,
            },
        },
        name: resolved_name,
        framework,
        brief_context,
        role: requested.to_owned(),
    })
}
pub(in crate::service) async fn adoption_spec(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
) -> Result<Spec, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let home = service.home.clone();
    let host = service.host.clone();
    let framework = context.framework.clone();
    let runtimes = context.runtimes.clone();
    let invocation = invocation.clone();
    let authority = ResolverAuthority {
        delegated: false,
        launcher: context.launcher.clone(),
        scope: identity::CallbackScope {
            framework_label: "framework".into(),
            served: None,
        },
        restrictions: caller.restrictions().clone(),
        job_id: format!("helper-{}", units::new_launch_id().map_err(storage_error)?),
        cancelled: service.stop.subscribe(),
    };
    tokio::task::spawn_blocking(move || {
        let resolved = resolve(
            &home,
            &framework,
            &runtimes,
            &host,
            None,
            &invocation,
            authority,
        )?;
        let mut spec = resolved.spec;
        spec.launch.brief = Some(
            units::brief::compose(
                &resolved.framework,
                &resolved.role,
                &spec.role,
                &resolved.brief_context,
            )
            .map_err(|failure| error(&failure.code, failure.message))?,
        );
        Ok(spec)
    })
    .await
    .map_err(|_| error("internal", "adoption resolution failed"))?
}

fn apply_settings(
    framework: &mut airship_engine::framework::Framework,
    invocation: &Invocation,
) -> Result<(), ErrorRecord> {
    let mut values = json!(framework.values);
    for pair in invocation
        .arguments
        .get("set")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let (key, source) = pair
            .split_once('=')
            .ok_or_else(|| error("invalid_value", "--set requires key=value"))?;
        let setting = framework
            .settings
            .get(key)
            .ok_or_else(|| error("unknown_key", format!("unknown setting: {key}")))?;
        if key == "gate.command" && source.trim().is_empty() {
            return Err(error("invalid_value", "gate.command must not be empty"));
        }
        let textual = matches!(setting.kind.as_str(), "string" | "enum");
        values[key] = if textual && source != "null" {
            json!(source)
        } else {
            serde_json::from_str(source).unwrap_or_else(|_| json!(source))
        };
        framework
            .setting_values(&values)
            .map_err(|failure| error("invalid_value", format!("{key}: {}", failure.message)))?;
    }
    framework.values = framework
        .setting_values(&values)
        .map_err(|failure| error(&failure.code, failure.message))?;
    Ok(())
}

fn start_cwd(invocation: &Invocation) -> Option<String> {
    if invocation.command == CommandId::Lane {
        super::super::lane_run::requested_cwd(invocation)
    } else {
        option(invocation, "cwd")
    }
}

#[cfg(test)]
mod caller_cwd_tests {
    use super::*;

    #[test]
    fn role_lane_uses_caller_cwd_unless_cwd_is_given() -> Result<(), ErrorRecord> {
        let mut invocation = Invocation {
            command: CommandId::Lane,
            arguments: json!({"role":"build","ref":"task"})
                .as_object()
                .cloned()
                .unwrap_or_default(),
            options: json!({"caller_cwd":"/fixture/project"})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        };
        let checked = crate::cli::validate_invocation(&invocation)?;
        assert_eq!(start_cwd(&checked).as_deref(), Some("/fixture/project"));
        invocation
            .arguments
            .insert("cwd".into(), json!("~/override"));
        let checked = crate::cli::validate_invocation(&invocation)?;
        assert_eq!(start_cwd(&checked).as_deref(), Some("~/override"));
        invocation.arguments.remove("cwd");
        invocation.command = CommandId::Start;
        assert_eq!(start_cwd(&invocation), None);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lean_lane_override_is_typed_and_does_not_change_the_framework_default()
    -> super::super::start_tests::TestResult {
        let fixture = super::super::start_tests::Fixture::new()?;
        let loader = crate::framework_builtin::loader(&fixture.0, &Value::Null, false);
        let defaults = loader.load("default", &Value::Null)?;
        let mut framework = defaults.clone();
        let mut invocation = super::super::start_tests::invocation(&fixture.0);
        apply_settings(&mut framework, &invocation).map_err(|e| e.message)?;
        assert_eq!(framework.values["launch.lean"], false);
        invocation
            .arguments
            .insert("set".into(), json!(["launch.lean=true"]));
        apply_settings(&mut framework, &invocation).map_err(|e| e.message)?;
        assert_eq!(framework.values["launch.lean"], true);
        assert_eq!(defaults.values["launch.lean"], false);
        invocation
            .arguments
            .insert("set".into(), json!(["launch.lean=false"]));
        apply_settings(&mut framework, &invocation).map_err(|e| e.message)?;
        assert_eq!(framework.values["launch.lean"], false);
        invocation
            .arguments
            .insert("set".into(), json!(["launch.lean=yes"]));
        assert!(apply_settings(&mut framework, &invocation).is_err());
        Ok(())
    }
}
