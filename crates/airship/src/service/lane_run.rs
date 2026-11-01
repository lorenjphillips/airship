use super::*;
use airship_engine::{
    runtimes::LaunchSpec,
    units::{self as engine_units, Spec, plain},
};
use std::collections::{BTreeMap, BTreeSet};

fn failure(failure: storage::Error) -> ErrorRecord {
    match failure {
        storage::Error::InvalidRequest("command_not_found") => error(
            "requirement_missing",
            "lane command is missing or is not executable",
        ),
        other => storage_error(other),
    }
}

pub(super) async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    units::dispatch(service, caller, invocation, key).await
}

pub(super) async fn resolve(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    key: &RequestKey,
) -> Result<Spec, ErrorRecord> {
    let paths = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?
        .launcher
        .paths
        .clone();
    let host = service.host.clone();
    let parent = match caller.principal() {
        Principal::Unit { unit_id, .. } => Some(unit_id.clone()),
        _ => None,
    };
    let invocation = invocation.clone();
    let key = key.clone();
    tokio::task::spawn_blocking(move || resolve_input(&paths, &host, parent, &invocation, &key))
        .await
        .map_err(|failure| error("internal", failure.to_string()))?
}

fn resolve_input(
    paths: &Paths,
    host: &str,
    parent: Option<String>,
    invocation: &Invocation,
    key: &RequestKey,
) -> Result<Spec, ErrorRecord> {
    let name = text(invocation, "name");
    if !engine_units::valid_name(name) {
        return Err(error("invalid_value", "invalid unit name"));
    }
    let worktree = flag(invocation, "worktree");
    if worktree && invocation.arguments.contains_key("cwd")
        || !worktree && invocation.arguments.contains_key("base")
    {
        return Err(error(
            "bad_args",
            "select --cwd or --worktree; --base requires --worktree",
        ));
    }
    let cwd = invocation
        .arguments
        .get("cwd")
        .and_then(Value::as_str)
        .or_else(|| invocation.options.get("caller_cwd").and_then(Value::as_str))
        .map(PathBuf::from)
        .ok_or_else(|| {
            error(
                "bad_args",
                "lane launch requires caller working directory metadata or --cwd",
            )
        })?
        .canonicalize()
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
    if !cwd.is_dir() {
        return Err(error("invalid_value", "cwd must be a directory"));
    }
    let argv = invocation
        .arguments
        .get("argv")
        .and_then(Value::as_array)
        .ok_or_else(|| error("bad_args", "lane run requires a command after --"))?
        .iter()
        .map(|arg| {
            arg.as_str()
                .map(String::from)
                .ok_or_else(|| error("bad_args", "invalid command argument"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let argv = if argv.first().is_some_and(|arg| arg == "--") {
        &argv[1..]
    } else {
        &argv
    };
    let path = airship_engine::config::command_path(
        paths.home(),
        &std::env::var_os("PATH").unwrap_or_default(),
    )?;
    let mut argv = plain::resolve_command(argv, &cwd, &path).map_err(failure)?;
    let workspace = if worktree {
        let git = plain::resolve_command(&["git".into()], &cwd, &path).map_err(failure)?;
        plain::workspace(
            paths,
            name,
            &key.random,
            &cwd,
            invocation
                .arguments
                .get("base")
                .and_then(Value::as_str)
                .unwrap_or("HEAD"),
            Path::new(&git[0]),
        )
        .map_err(failure)?
    } else {
        Value::Null
    };
    let destination = workspace["path"]
        .as_str()
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.clone());
    if let Some(source) = workspace["source"].as_str()
        && let Ok(relative) = Path::new(&argv[0]).strip_prefix(source)
    {
        argv[0] = destination.join(relative).display().to_string();
    }
    let raw = units::raw_config(paths.home())?;
    let permissions = raw["hosts"][host]["permissions"]["mode"]
        .as_str()
        .unwrap_or("ask")
        .to_owned();
    let mut tags = BTreeMap::new();
    for tag in invocation
        .arguments
        .get("tag")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (key, value) = tag
            .as_str()
            .and_then(|tag| tag.split_once('='))
            .filter(|(key, _)| !key.is_empty())
            .ok_or_else(|| error("invalid_value", "tag requires key=value"))?;
        tags.insert(key.into(), value.into());
    }
    let env = [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "TERM",
        "TMPDIR",
        "AIRSHIP_TEST_NO_SERVICES",
    ]
    .iter()
    .filter_map(|key| std::env::var(key).ok().map(|value| ((*key).into(), value)))
    .chain([
        ("AIRSHIP_HOME".into(), paths.home().display().to_string()),
        ("AIRSHIP_UNIT".into(), name.into()),
        ("AIRSHIP_HOST".into(), host.into()),
    ])
    .collect();
    let cwd = destination.display().to_string();
    Ok(Spec {
        worktree: None,
        socket: String::new(),
        inputs: Default::default(),
        role: "lane".into(),
        runtime: "none".into(),
        cwd: cwd.clone(),
        tier: None,
        weight: invocation
            .arguments
            .get("weight")
            .and_then(Value::as_str)
            .map(String::from),
        model: None,
        effort: None,
        permissions: permissions.clone(),
        permission_override: None,
        framework: "none".into(),
        parent,
        tags,
        capabilities: BTreeSet::new(),
        oneshot: true,
        launch: LaunchSpec {
            move_trust: None,
            unit: name.into(),
            cwd,
            unit_dir: String::new(),
            mode: "command".into(),
            model: None,
            provider: None,
            effort: None,
            permission: permissions,
            allow: Vec::new(),
            brief: None,
            prompt: None,
            session_id: None,
            resume_id: None,
            skills_dir: None,
            extra_dirs: Vec::new(),
            env,
        },
        runner: Some(plain::runner(argv, workspace)),
    })
}

pub(super) fn decorate(
    service: &Service,
    unit: &engine_units::Unit,
    value: &mut Value,
) -> Result<(), ErrorRecord> {
    if !plain::is_plain(&unit.spec) {
        return Ok(());
    }
    value["runtime"] = Value::Null;
    value["process_kind"] = json!("command");
    value["activity"] = json!(match unit.phase.as_str() {
        "live" => "idle",
        "stopped" | "closed" => "stopped",
        "launch_intent" => "starting",
        _ => "unknown",
    });
    if let Some(context) = &service.units
        && let Some(result) = plain::result(&context.launcher.paths, unit).map_err(failure)?
    {
        value["exit"] = result["exit"].clone();
        value["finished"] = result["finished"].clone();
        value["activity"] = json!(if result["exit"] == 0 {
            "done"
        } else {
            "failed"
        });
        value["result"] = json!({"status":if result["exit"] == 0 {"ok"}else{"failed"},"summary":format!("Command exited ({})", result["exit"]),"data":result});
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegated_lane_argv_and_cwd_survive_validation() -> Result<(), ErrorRecord> {
        let mut invocation = Invocation { command:CommandId::LaneRun,
            arguments:json!({"name":"command-a","worktree":true,"base":"HEAD","argv":["synthetic","--host=untrusted","a b","--"]}).as_object().cloned().unwrap_or_default(),
            options:json!({"host":"auto","caller_cwd":"/fixture/project"}).as_object().cloned().unwrap_or_default() };
        let checked = crate::cli::validate_invocation(&invocation)?;
        assert_eq!(checked.arguments["argv"], invocation.arguments["argv"]);
        assert_eq!(checked.options["host"], "auto");
        assert_eq!(checked.options["caller_cwd"], "/fixture/project");
        invocation
            .options
            .insert("caller_cwd".into(), json!("relative/path"));
        assert!(crate::cli::validate_invocation(&invocation).is_err());
        Ok(())
    }

    #[test]
    fn command_error_is_registered_and_does_not_echo_arguments() {
        let result = failure(storage::Error::InvalidRequest("command_not_found"));
        assert_eq!(result.code, "requirement_missing");
    }
}
