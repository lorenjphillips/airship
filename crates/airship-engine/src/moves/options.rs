use crate::{
    config::models::{self, Limit, Overrides, RuntimePolicy, Saved},
    units::Spec,
};
use airship_protocol::public::{ErrorRecord, Warning};
use serde_json::Value;

pub fn apply(
    config: &Value,
    host: &str,
    spec: &mut Spec,
    arguments: &Value,
) -> Result<Vec<Warning>, ErrorRecord> {
    apply_with_roster(config, host, spec, arguments, &[])
}

pub fn apply_with_roster(
    config: &Value,
    host: &str,
    spec: &mut Spec,
    arguments: &Value,
    roster: &[models::RosterModel],
) -> Result<Vec<Warning>, ErrorRecord> {
    let string = |key: &str| {
        arguments[key]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(String::from)
    };
    let context = spec
        .inputs
        .ctx_limit_source
        .as_deref()
        .and_then(|source| source.strip_prefix("derived:"))
        .map(Limit::parse)
        .transpose()?
        .or(spec.inputs.ctx_limit.map(Limit::Tokens));
    let saved = Saved {
        model: spec.model.clone(),
        effort: spec.effort.clone(),
        model_source: spec
            .inputs
            .model_source
            .clone()
            .unwrap_or_else(|| "explicit".into()),
        effort_source: spec
            .inputs
            .effort_source
            .clone()
            .unwrap_or_else(|| "explicit".into()),
        context,
        context_source: spec.inputs.ctx_limit_source.clone(),
    };
    let overrides = Overrides {
        model: string("model"),
        effort: string("effort"),
        context: arguments
            .get("ctx_limit")
            .filter(|value| !value.is_null() && *value != "")
            .map(Limit::parse_value)
            .transpose()?,
        environment_context: None,
    };
    let old_provider = spec
        .launch
        .provider
        .as_ref()
        .and_then(|provider| provider["id"].as_str());
    let provider_id = crate::runtimes::providers::resolve_id(
        config,
        host,
        &spec.runtime,
        &spec.role,
        spec.tier.as_deref(),
        arguments.get("provider").and_then(Value::as_str),
        old_provider,
    );
    let provider_changed = provider_id.as_deref() != old_provider;
    let provider_alias_collision = old_provider
        .zip(provider_id.as_deref())
        .is_some_and(|(old, new)| old != new && old.replace('-', "_") == new.replace('-', "_"));
    let provider = if let Some(id) = &provider_id {
        crate::runtimes::providers::configured(config)?
            .remove(id)
            .map(serde_json::to_value)
            .transpose()
            .map_err(|_| {
                crate::config::document::error("internal", "provider serialization failed")
            })?
            .or_else(|| {
                (!provider_changed)
                    .then(|| spec.launch.provider.clone())
                    .flatten()
            })
            .ok_or_else(|| {
                crate::config::document::error(
                    "provider_not_found",
                    "destination provider metadata is not configured",
                )
            })?
            .into()
    } else {
        None
    };
    let mut provider_config;
    let config = if provider_id.is_some() {
        provider_config = config.clone();
        if let Some(models) = provider_config["models"][&spec.runtime].as_object_mut() {
            models.remove("windows");
        }
        if let Some(models) =
            provider_config["hosts"][host]["models"][&spec.runtime].as_object_mut()
        {
            models.remove("windows");
        }
        &provider_config
    } else {
        config
    };
    let efforts: Vec<String> = config["models"][&spec.runtime]["efforts"]
        .as_array()
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_else(|| {
            vec![
                "minimal".into(),
                "low".into(),
                "medium".into(),
                "high".into(),
                "xhigh".into(),
                "max".into(),
            ]
        });
    let mut request = models::Request {
        config,
        host,
        runtime: &spec.runtime,
        role: &spec.role,
        tier: spec.tier.as_deref(),
        framework_tier: None,
        overrides: &overrides,
        saved: Some(&saved),
        moving: true,
        policy: RuntimePolicy {
            efforts: &efforts,
            default_percent: None,
            window: spec
                .launch
                .env
                .get("AIRSHIP_OBSERVED_CONTEXT_WINDOW")
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|window| *window > 0)
                .or(spec.inputs.ctx_window),
            window_source: if spec
                .launch
                .env
                .contains_key("AIRSHIP_OBSERVED_CONTEXT_WINDOW")
            {
                "observed"
            } else {
                spec.inputs.window_source.as_deref().unwrap_or("unknown")
            },
            ceiling: None,
            roster: if provider_id.is_none() { roster } else { &[] },
        },
    };
    if request.model() != saved.model || provider_changed {
        request.policy.window = None;
        request.policy.window_source = "unknown";
    }
    let mut resolution = request.resolve()?;
    if resolution.context_limit.is_none()
        && resolution.window.is_none()
        && request.model() == saved.model
        && !provider_changed
        && overrides.context.is_none()
    {
        resolution.context_limit = spec.inputs.ctx_limit;
    }
    if overrides.context.is_none()
        && saved
            .context_source
            .as_deref()
            .is_some_and(|source| source == "explicit" || source == "environment")
        && let (Some(Limit::Tokens(original)), Some(window)) = (saved.context, resolution.window)
        && original > window
    {
        let mut failure =
            ErrorRecord::usage("carried explicit context exceeds the destination window");
        failure.code = "invalid_ctx_limit".into();
        failure.details = serde_json::json!({"min":50000,"max":window});
        return Err(failure);
    }
    let changed = resolution.saved.model != spec.model || provider_changed;
    spec.launch.provider = provider;
    spec.model = resolution.saved.model.clone();
    spec.effort = resolution.saved.effort.clone();
    spec.launch.model = spec.model.clone();
    spec.launch.effort = spec.effort.clone();
    spec.inputs.model_source = Some(resolution.saved.model_source);
    spec.inputs.effort_source = Some(resolution.saved.effort_source);
    spec.inputs.ctx_limit = resolution.context_limit;
    spec.inputs.ctx_window = resolution.window;
    spec.inputs.ctx_limit_source = resolution.saved.context_source;
    spec.inputs.window_source = Some(resolution.window_source);
    if changed {
        spec.launch.env.remove("AIRSHIP_OBSERVED_CONTEXT_WINDOW");
        spec.launch.env.insert(
            "AIRSHIP_CONTEXT_OBSERVATION_RESET".into(),
            serde_json::json!({"model":spec.model,"provider":provider_id,"provider_alias_collision":provider_alias_collision}).to_string(),
        );
    }
    Ok(resolution.warnings)
}

pub fn continuation(source: &super::Record, cwd: &str, model: Option<&str>) -> String {
    let old = &source.spec["unit"]["spec"];
    let args = &source.spec["request"]["arguments"];
    let mut lines = vec![format!(
        "Your session moved from {} to {}. Your work is intact; the source workspace was retained.",
        source.binding.source, source.binding.destination
    )];
    if old["cwd"].as_str() != Some(cwd) {
        lines.push(format!(
            "Paths changed: {} is now {cwd}.",
            old["cwd"].as_str().unwrap_or_default()
        ));
    }
    if args["when"] == "now" {
        lines.push("Your last turn was interrupted; re-run that step.".into());
    }
    if let Some(proof) = source.freeze.as_ref()
        && !proof.stopped_processes.is_empty()
    {
        lines.push(format!(
            "These processes were stopped: {}.",
            proof.stopped_processes.join(", ")
        ));
    }
    if old["model"].as_str() != model {
        lines.push(format!(
            "The model is now {}.",
            model.unwrap_or("the destination default")
        ));
    }
    if let Some(leave) = args["leave"].as_array().filter(|leave| !leave.is_empty()) {
        lines.push(format!(
            "Items left on the source: {}.",
            leave
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if let Some(note) = source.spec["resume_note"]
        .as_str()
        .filter(|note| !note.is_empty())
    {
        lines.push(note.into());
    }
    if let Some(note) = args["note"].as_str().filter(|note| !note.is_empty()) {
        lines.push(note.into());
    }
    if source.spec["orchestrator"] == true {
        lines.push("Your lanes did not move; your open decisions moved with you.".into());
    }
    lines.push("Continue the previous task.".into());
    lines.join("\n")
}

pub fn remap(value: &mut Value, from: &str, to: &str) {
    if from.is_empty() || from == to {
        return;
    }
    match value {
        Value::String(value) => {
            if value == from
                || value
                    .strip_prefix(from)
                    .is_some_and(|suffix| suffix.starts_with('/'))
            {
                *value = format!("{to}{}", &value[from.len()..]);
            }
        }
        Value::Array(values) => {
            for value in values {
                remap(value, from, to);
            }
        }
        Value::Object(values) => {
            for value in values.values_mut() {
                remap(value, from, to);
            }
        }
        _ => {}
    }
}

pub fn leaves(value: &Value) -> std::collections::BTreeSet<String> {
    match value {
        Value::String(value) => value
            .split(',')
            .filter(|value| !value.is_empty())
            .map(String::from)
            .collect(),
        Value::Array(values) => values.iter().flat_map(leaves).collect(),
        _ => Default::default(),
    }
}

pub fn check(id: &str, level: &str, title: impl Into<String>, remedy: impl Into<String>) -> Value {
    serde_json::json!({"id":id,"area":id.split('.').next().unwrap_or(id),"level":level,
        "title":title.into(),"remedy":remedy.into(),"leavable":matches!(id,"ws.nested_repo"|"git.submodule_dirty") || id.starts_with("framework.")})
}

pub fn finish_checks(checks: &mut [Value], arguments: &Value) -> &'static str {
    let leaves = leaves(&arguments["leave"]);
    for check in checks.iter_mut() {
        if check["level"] == "fail"
            && check["leavable"] == true
            && check["id"].as_str().is_some_and(|id| leaves.contains(id))
        {
            check["level"] = Value::from("warn");
        }
        if arguments["strict"] == true && check["level"] == "warn" {
            check["level"] = Value::from("fail");
        }
    }
    if checks.iter().any(|check| check["level"] == "fail") {
        "fail"
    } else if checks.iter().any(|check| check["level"] == "wait") {
        "wait"
    } else if checks.iter().any(|check| check["level"] == "warn") {
        "warn"
    } else {
        "ok"
    }
}

pub fn context_check(source: &Spec, destination: &Spec, tokens: Option<u64>) -> Value {
    let Some(limit) = destination.inputs.ctx_limit else {
        return check(
            "session.ctx_limit",
            "info",
            "Destination uses its runtime context policy",
            "Use --ctx-limit N to set an explicit landing limit",
        );
    };
    if let Some(tokens) = tokens.filter(|tokens| *tokens >= limit) {
        let requested = tokens.saturating_add(50_000).max(50_000);
        let remedy = if destination
            .inputs
            .ctx_window
            .is_some_and(|window| requested > window)
        {
            format!(
                "Choose a larger-window model with --model MODEL --ctx-limit {requested}, or lower the session context before moving"
            )
        } else {
            format!(
                "Retry with --ctx-limit {requested} to keep the {tokens}-token session below its landing limit"
            )
        };
        let mut check = check(
            "session.ctx_limit",
            "warn",
            format!(
                "Session context ({tokens} tokens) already reaches the landing limit ({limit} tokens)"
            ),
            remedy,
        );
        check["command"] = serde_json::json!([
            "airship",
            "move",
            "UNIT",
            "--to",
            "HOST",
            "--ctx-limit",
            requested.to_string()
        ]);
        return check;
    }
    check(
        "session.ctx_limit",
        if tokens.is_none() { "warn" } else { "pass" },
        if tokens.is_none() {
            format!(
                "Landing context limit is {limit} tokens; current session context is unobserved"
            )
        } else if source.inputs.ctx_limit != destination.inputs.ctx_limit {
            format!("Destination context limit re-derived to {limit} tokens")
        } else {
            format!("Session context fits the {limit}-token landing limit")
        },
        if tokens.is_none() {
            "Wait for an exact-session context observation or choose --ctx-limit N explicitly"
        } else {
            ""
        },
    )
}

pub fn version_check(host: &str, facts: &Value) -> Value {
    let remedy = format!("airship host deploy {host}");
    let mut result = match facts["move_api"].as_u64() {
        Some(api) if api != u64::from(airship_protocol::MOVE_API) => check(
            "dest.version",
            "fail",
            format!(
                "Destination move API {api} is incompatible with {}",
                airship_protocol::MOVE_API
            ),
            &remedy,
        ),
        None => check(
            "dest.version",
            "fail",
            "Destination did not advertise its move API",
            &remedy,
        ),
        _ => {
            let minor = |version: &str| version.split('.').take(2).collect::<Vec<_>>().join(".");
            match facts["version"].as_str() {
                Some(version) if minor(version) != minor(airship_protocol::VERSION) => check(
                    "dest.version",
                    "warn",
                    format!(
                        "Destination version {version} differs from {}",
                        airship_protocol::VERSION
                    ),
                    &remedy,
                ),
                Some(_) => check(
                    "dest.version",
                    "pass",
                    "Destination move API and release are compatible",
                    "",
                ),
                None => check(
                    "dest.version",
                    "warn",
                    "Destination release version is unavailable",
                    &remedy,
                ),
            }
        }
    };
    result["command"] = serde_json::json!(["airship", "host", "deploy", host]);
    result["operator_only"] = Value::Bool(true);
    result
}

pub fn workspace_checks(root: &std::path::Path, managed_home: &std::path::Path) -> Vec<Value> {
    use std::{
        ffi::OsString,
        path::{Path, PathBuf},
        time::Duration,
    };
    let mut checks = vec![check(
        "ws.source_kept",
        "info",
        "Source workspace is retained",
        "",
    )];
    let git = |arguments: &[&str]| -> Option<Vec<u8>> {
        let mut args: Vec<OsString> = [
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ]
        .into_iter()
        .map(Into::into)
        .collect();
        args.extend(arguments.iter().map(OsString::from));
        super::command::run(
            Path::new("/usr/bin/git"),
            &args,
            Some(root),
            Duration::from_secs(5),
            2 * 1024 * 1024,
        )
        .ok()
        .filter(|output| output.status.success())
        .map(|output| output.stdout)
    };
    let git_dir = git(&["rev-parse", "--absolute-git-dir"])
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|directory| PathBuf::from(directory.trim()));
    checks.push(check(
        "ws.mode",
        "info",
        if git_dir.is_some() {
            if root.starts_with(managed_home) {
                "Managed git workspace"
            } else {
                "External git workspace"
            }
        } else {
            "Directory workspace"
        },
        "",
    ));
    if let Some(directory) = &git_dir {
        let operations = [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "rebase-merge",
            "rebase-apply",
            "BISECT_LOG",
        ]
        .into_iter()
        .filter(|name| directory.join(name).exists())
        .collect::<Vec<_>>();
        checks.push(check(
            "git.op_in_progress",
            if operations.is_empty() {
                "pass"
            } else {
                "wait"
            },
            if operations.is_empty() {
                "No active git operation".into()
            } else {
                format!("Active git operations: {}", operations.join(", "))
            },
            "Finish or abort the git operation before moving",
        ));
        checks.push(check(
            "git.index_lock",
            if directory.join("index.lock").exists() {
                "wait"
            } else {
                "pass"
            },
            "Git index lock",
            "Wait for the git writer to release index.lock",
        ));
        let conflicts = git(&["ls-files", "-u", "-z"]);
        checks.push(check(
            "git.conflicts",
            if conflicts.as_ref().is_some_and(Vec::is_empty) {
                "pass"
            } else {
                "fail"
            },
            "Git index conflicts",
            "Resolve and stage all conflicts before moving",
        ));
        let submodules = git(&["submodule", "status", "--recursive"]);
        let dirty = submodules.as_ref().is_some_and(|bytes| {
            bytes.split(|byte| *byte == b'\n').any(|line| {
                line.first()
                    .is_some_and(|byte| matches!(byte, b'+' | b'-' | b'U'))
            })
        });
        checks.push(check(
            "git.submodule_dirty",
            if dirty {
                "fail"
            } else if submodules.is_none() {
                "warn"
            } else {
                "pass"
            },
            "Submodule checkout state",
            "Commit submodule changes or use --leave git.submodule_dirty",
        ));
        let lfs = crate::runtimes::roster::read_native_file(&root.join(".gitattributes"))
            .ok()
            .is_some_and(|bytes| bytes.windows(10).any(|part| part == b"filter=lfs"));
        checks.push(check(
            "git.lfs",
            if lfs { "warn" } else { "pass" },
            if lfs {
                "Workspace uses Git LFS"
            } else {
                "No root Git LFS attributes"
            },
            if lfs {
                "Ensure git-lfs and required objects are available on the destination"
            } else {
                ""
            },
        ));
        let stash = git(&["rev-parse", "--verify", "refs/stash"]);
        checks.push(check(
            "git.stash",
            if stash.is_some() { "info" } else { "pass" },
            if stash.is_some() {
                "Stash references stay on the source"
            } else {
                "No stash reference"
            },
            "",
        ));
        checks.push(check(
            "ws.history",
            "info",
            "HEAD and the current branch travel directly, including unpushed commits",
            "",
        ));
        checks.push(check(
            "ws.repo_config",
            "info",
            "Source repository configuration and hooks are not executed on the destination",
            "Reconfigure any needed repository-local settings on the destination",
        ));
    } else {
        for id in [
            "git.op_in_progress",
            "git.conflicts",
            "git.index_lock",
            "git.submodule_dirty",
            "git.lfs",
            "git.stash",
            "ws.history",
            "ws.repo_config",
        ] {
            checks.push(check(
                id,
                "info",
                "Not applicable to a directory workspace",
                "",
            ));
        }
    }
    let mut paths = std::collections::BTreeMap::new();
    let mut bytes = 0u64;
    let mut count = 0usize;
    let mut nested = Vec::new();
    let mut collisions = Vec::new();
    let mut failure = None;
    let until = std::time::Instant::now() + Duration::from_secs(2);
    if git_dir.is_some() {
        let mut carried_paths = std::collections::BTreeSet::new();
        match super::workspace::changed_paths(root) {
            Err(error) => failure = Some(error.message),
            Ok(changed) => {
                for path in changed {
                    let metadata = match std::fs::symlink_metadata(root.join(&path)) {
                        Ok(metadata) => metadata,
                        Err(error)
                            if matches!(
                                error.kind(),
                                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                            ) =>
                        {
                            continue;
                        }
                        Err(error) => {
                            failure = Some(error.to_string());
                            break;
                        }
                    };
                    carried_paths.insert(path.clone());
                    count += 1;
                    if metadata.is_dir() {
                        if root.join(&path).join(".git").exists() {
                            nested.push(path.to_string_lossy().into_owned());
                        }
                    } else if metadata.is_file() {
                        bytes = bytes.saturating_add(metadata.len());
                        if metadata.len() > 10 * 1024 * 1024 {
                            failure = Some(
                                "A changed workspace file exceeds the 10 MiB carry bound".into(),
                            );
                        }
                    } else if !metadata.file_type().is_symlink() {
                        failure = Some("Workspace contains a special changed file".into());
                    }
                    if count > 10000 {
                        failure = Some("Workspace delta file count exceeds transfer bound".into());
                        break;
                    }
                }
            }
        }
        if let Some(names) = git(&["ls-files", "--cached", "-z"]) {
            use std::os::unix::ffi::OsStrExt;
            carried_paths.extend(
                names
                    .split(|byte| *byte == 0)
                    .filter(|name| !name.is_empty())
                    .map(|name| PathBuf::from(std::ffi::OsStr::from_bytes(name))),
            );
            for path in carried_paths {
                for path in path.ancestors().filter(|path| !path.as_os_str().is_empty()) {
                    if let Some(previous) =
                        paths.insert(path.to_string_lossy().to_lowercase(), path.to_path_buf())
                        && previous != path
                    {
                        collisions.push(format!("{} and {}", previous.display(), path.display()));
                    }
                }
            }
        } else {
            failure = Some("Could not inspect tracked workspace paths".into());
        }
    } else {
        let mut pending = vec![PathBuf::new()];
        while let Some(relative) = pending.pop() {
            if count > 10000 || std::time::Instant::now() >= until {
                failure = Some("Workspace inspection bound reached".to_owned());
                break;
            }
            let entries = match std::fs::read_dir(root.join(&relative)) {
                Ok(entries) => entries,
                Err(error) => {
                    failure = Some(error.to_string());
                    break;
                }
            };
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        failure = Some(error.to_string());
                        break;
                    }
                };
                let path = relative.join(entry.file_name());
                if entry.file_name() == ".git" {
                    continue;
                }
                count += 1;
                if count > 10000 {
                    break;
                }
                if let Some(previous) =
                    paths.insert(path.to_string_lossy().to_lowercase(), path.clone())
                {
                    collisions.push(format!("{} and {}", previous.display(), path.display()));
                }
                let metadata = match std::fs::symlink_metadata(entry.path()) {
                    Ok(metadata) => metadata,
                    Err(error) => {
                        failure = Some(error.to_string());
                        break;
                    }
                };
                if metadata.is_dir() {
                    if entry.path().join(".git").exists() {
                        nested.push(path.to_string_lossy().into_owned());
                    } else if !super::workspace::generated_directory(&entry.path()) {
                        pending.push(path);
                    }
                } else if metadata.is_file() {
                    bytes = bytes.saturating_add(metadata.len());
                    if metadata.len() > 10 * 1024 * 1024 {
                        failure = Some("A workspace file exceeds the 10 MiB carry bound".into());
                    }
                } else if !metadata.file_type().is_symlink() {
                    failure = Some("Workspace contains a special file".into());
                }
            }
            if failure.is_some() {
                break;
            }
        }
    }
    if git_dir.is_none() {
        let repositories = super::workspace::repository_count(root);
        checks.push(match repositories {
            Ok(count) => check(
                "ws.multiple_repos",
                if count > 1 { "fail" } else { "pass" },
                if count > 1 {
                    super::workspace::multiple_repositories(count)
                } else {
                    "Folder holds at most one repository".into()
                },
                "Start the unit in one repository, or move a single project",
            ),
            Err(error) => check(
                "ws.multiple_repos",
                "fail",
                error.message,
                "Start the unit in one repository",
            ),
        });
    }
    checks.push(check(
        "ws.carry_size",
        if failure.is_some() || bytes > 500 * 1024 * 1024 {
            "fail"
        } else {
            "pass"
        },
        failure.unwrap_or_else(|| format!("Inspected {count} entries and {bytes} bytes")),
        "Reduce workspace size or remove unsupported files before moving",
    ));
    checks.push(check(
        "ws.nested_repo",
        if nested.is_empty() { "pass" } else { "fail" },
        if nested.is_empty() {
            "No nested repositories".into()
        } else {
            format!("Nested repositories: {}", nested.join(", "))
        },
        "Move nested repositories separately or use --leave ws.nested_repo",
    ));
    checks.push(check(
        "ws.case_collision",
        if collisions.is_empty() {
            "pass"
        } else {
            "fail"
        },
        format!(
            "Workspace case-folded path collisions: {}",
            collisions.join("; ")
        ),
        "Rename case-colliding paths before moving to a case-insensitive filesystem",
    ));
    let secrets = if git_dir.is_some() {
        super::workspace::ignored_secrets(root)
    } else {
        Ok(Vec::new())
    };
    checks.push(match secrets {
        Ok(paths) => check("ws.ignored", "info", if paths.is_empty() {
            "Ignored files are never carried".into()
        } else {
            format!("Ignored secret files left behind: {}", paths.iter().map(|path| path.display().to_string()).collect::<Vec<_>>().join(", "))
        }, "Bring required secrets separately; the destination agent rebuilds dependencies and build outputs"),
        Err(error) => check("ws.ignored", "fail", error.message, "Resolve ignored-path inspection before moving"),
    });
    checks
}

pub const CHECKS: &[&str] = &[
    "unit.exists",
    "unit.alive",
    "unit.not_moving",
    "unit.on_move",
    "unit.runtime_movable",
    "unit.adopted",
    "unit.self",
    "session.id",
    "session.strategy",
    "session.exclusive",
    "session.dest_cli",
    "session.model",
    "session.ctx_limit",
    "session.trust",
    "session.mcp",
    "shared.idle",
    "shared.hard_wait",
    "shared.blockers",
    "shared.stack",
    "shared.strays",
    "shared.containers",
    "shared.children",
    "git.op_in_progress",
    "git.conflicts",
    "git.index_lock",
    "git.submodule_dirty",
    "git.lfs",
    "git.stash",
    "ws.mode",
    "ws.source_kept",
    "ws.carry_size",
    "ws.ignored",
    "ws.left_behind",
    "ws.nested_repo",
    "ws.multiple_repos",
    "ws.case_collision",
    "ws.history",
    "ws.repo_config",
    "dest.reachable",
    "dest.version",
    "dest.same_host",
    "dest.accepts",
    "dest.capacity",
    "dest.memory",
    "dest.disk",
    "dest.name",
    "dest.path",
    "dest.branch",
    "dest.repo",
    "dest.permissions",
    "dest.tools",
    "dest.toolchain",
    "dest.ports",
    "dest.case_insensitive",
];

pub fn complete_checks(checks: &mut Vec<Value>, arguments: &Value) -> &'static str {
    for id in CHECKS {
        if !checks.iter().any(|check| check["id"] == *id) {
            checks.push(check(
                id,
                "warn",
                "Prerequisite facts are unavailable for this check",
                "Resolve the failing prerequisite checks and run airship move check again",
            ));
        }
    }
    finish_checks(checks, arguments)
}

pub fn runtime_check(
    host: &str,
    runtime: &str,
    source_version: Option<&str>,
    facts: &Value,
    custom_provider: bool,
) -> Value {
    let version = |value: &str| -> Option<[u64; 3]> {
        let mut parts = value.split('-').next()?.split('.');
        Some([
            parts.next()?.parse().ok()?,
            parts.next().unwrap_or("0").parse().ok()?,
            parts.next().unwrap_or("0").parse().ok()?,
        ])
    };
    let actual = facts["version"].as_str().and_then(version);
    let minimum = facts["min_version"].as_str().and_then(version);
    let below_minimum = actual
        .zip(minimum)
        .is_some_and(|(actual, minimum)| actual < minimum);
    let older = actual
        .zip(source_version.and_then(version))
        .is_some_and(|(actual, source)| actual < source);
    let level = if facts["installed"] == false
        || !custom_provider && facts["logged_in"] == false
        || below_minimum
    {
        "fail"
    } else if facts["installed"] != true
        || !custom_provider && facts["logged_in"] != true
        || older
        || actual.is_none()
        || minimum.is_none()
        || custom_provider
    {
        "warn"
    } else {
        "pass"
    };
    check(
        "session.dest_cli",
        level,
        format!(
            "Destination runtime {runtime}: installed {}; logged in {}; version {}; minimum {}{}",
            facts["installed"],
            facts["logged_in"],
            facts["version"],
            facts["min_version"],
            if older {
                "; older than the source"
            } else if custom_provider {
                "; custom provider credential is verified at launch"
            } else {
                ""
            }
        ),
        format!(
            "Install a supported runtime and run airship runtimes sign-in {runtime} --host {host}; custom providers require their host-local credential"
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn spec() -> Result<Spec, serde_json::Error> {
        serde_json::from_value(serde_json::json!({
            "role":"agent","runtime":"synthetic","cwd":"/workspace","tier":null,"weight":null,
            "model":"synthetic-model","effort":null,"permissions":"ask","framework":"none",
            "parent":null,"tags":{},"capabilities":[],"oneshot":false,
            "inputs":{"ctx_limit":140000,"ctx_window":200000,"ctx_limit_source":"derived:70%",
                "window_source":"observed","model_source":"explicit","runtime_capabilities":[]},
            "launch":{"unit":"sample","cwd":"/workspace","unit_dir":"/units/sample","mode":"tui",
                "model":"synthetic-model","effort":null,"permission":"ask","allow":[],
                "brief":null,"prompt":null,"session_id":null,"resume_id":null,"skills_dir":null,
                "extra_dirs":[],"env":{"AIRSHIP_OBSERVED_CONTEXT_WINDOW":"200000"}}
        }))
    }

    #[test]
    fn unobserved_carried_percentage_warns_and_observed_window_beats_destination_roster()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut source = spec()?;
        source.inputs.ctx_window = None;
        source.inputs.window_source = None;
        source.launch.env.remove("AIRSHIP_OBSERVED_CONTEXT_WINDOW");
        let warnings = apply(
            &serde_json::json!({}),
            "destination",
            &mut source,
            &serde_json::json!({}),
        )
        .map_err(|failure| failure.message)?;
        assert_eq!(source.inputs.ctx_limit, Some(140000));
        assert!(
            warnings
                .iter()
                .any(|warning| warning.message == "the context ceiling could not be checked")
        );
        let mut observed = spec()?;
        observed.inputs.window_source = Some("roster".into());
        observed.inputs.ctx_window = Some(1000000);
        apply_with_roster(
            &serde_json::json!({}),
            "destination",
            &mut observed,
            &serde_json::json!({}),
            &[models::RosterModel {
                id: "synthetic-model".into(),
                window: Some(1000000),
                efforts: Vec::new(),
            }],
        )
        .map_err(|failure| failure.message)?;
        assert_eq!(observed.inputs.ctx_limit, Some(140000));
        assert_eq!(observed.inputs.ctx_window, Some(200000));
        Ok(())
    }

    #[test]
    fn exact_window_requires_unchanged_model_and_provider() -> Result<(), Box<dyn std::error::Error>>
    {
        let config = serde_json::json!({"providers":{"endpoint":{"id":"endpoint","name":"Synthetic endpoint","base_url":"https://example.invalid/v1","wire_api":"responses"}},
            "models":{"synthetic":{"windows":{"other-model":400000}}}});
        let mut same = spec()?;
        apply(
            &config,
            "box-b",
            &mut same,
            &serde_json::json!({"model":"synthetic-model"}),
        )
        .map_err(|e| std::io::Error::other(e.message))?;
        assert_eq!(same.inputs.ctx_window, Some(200000));
        assert_eq!(same.inputs.ctx_limit, Some(140000));
        let mut changed = spec()?;
        apply(
            &config,
            "box-b",
            &mut changed,
            &serde_json::json!({"model":"other-model"}),
        )
        .map_err(|e| std::io::Error::other(e.message))?;
        assert_eq!(changed.inputs.ctx_window, Some(400000));
        assert_eq!(changed.inputs.ctx_limit, Some(280000));
        assert!(
            !changed
                .launch
                .env
                .contains_key("AIRSHIP_OBSERVED_CONTEXT_WINDOW")
        );
        let mut provider = spec()?;
        provider.inputs.ctx_limit_source = Some("explicit".into());
        apply(
            &config,
            "box-b",
            &mut provider,
            &serde_json::json!({"provider":"endpoint"}),
        )
        .map_err(|e| std::io::Error::other(e.message))?;
        assert_eq!(provider.inputs.ctx_window, None);
        assert_eq!(
            provider
                .launch
                .provider
                .as_ref()
                .and_then(|value| value["id"].as_str()),
            Some("endpoint")
        );
        assert!(
            !provider
                .launch
                .env
                .contains_key("AIRSHIP_OBSERVED_CONTEXT_WINDOW")
        );
        Ok(())
    }

    #[test]
    fn carried_explicit_limit_fails_instead_of_clamping() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut spec = spec()?;
        spec.inputs.ctx_limit_source = Some("explicit".into());
        let config = serde_json::json!({"models":{"synthetic":{"windows":{"other-model":100000}}}});
        let failure = apply(
            &config,
            "box-b",
            &mut spec,
            &serde_json::json!({"model":"other-model"}),
        )
        .err()
        .ok_or("expected invalid limit")?;
        assert_eq!(failure.code, "invalid_ctx_limit");
        assert_eq!(failure.details["min"], 50000);
        assert_eq!(failure.details["max"], 100000);
        Ok(())
    }

    #[test]
    fn context_fit_warns_at_limit_and_preserves_explicit_remedy()
    -> Result<(), Box<dyn std::error::Error>> {
        let source = spec()?;
        let fits = context_check(&source, &source, Some(139999));
        assert_eq!(fits["level"], "pass");
        let full = context_check(&source, &source, Some(140000));
        assert_eq!(full["id"], "session.ctx_limit");
        assert_eq!(full["level"], "warn");
        assert!(
            full["remedy"]
                .as_str()
                .is_some_and(|remedy| remedy.contains("--ctx-limit 190000"))
        );
        let too_large = context_check(&source, &source, Some(200000));
        assert!(
            too_large["remedy"]
                .as_str()
                .is_some_and(|remedy| remedy.contains("--model MODEL --ctx-limit 250000"))
        );
        Ok(())
    }

    #[test]
    fn version_compatibility_checks_api_and_release_minor() {
        let compatible = serde_json::json!({"move_api":airship_protocol::MOVE_API,"version":airship_protocol::VERSION});
        assert_eq!(version_check("box-b", &compatible)["level"], "pass");
        let mut incompatible = compatible.clone();
        incompatible["move_api"] = Value::from(u64::from(airship_protocol::MOVE_API) + 1);
        let failed = version_check("box-b", &incompatible);
        assert_eq!(failed["level"], "fail");
        assert_eq!(
            failed["command"],
            serde_json::json!(["airship", "host", "deploy", "box-b"])
        );
        let mut skew = compatible;
        skew["version"] = Value::from("999.1.0");
        assert_eq!(version_check("box-b", &skew)["level"], "warn");
        assert_eq!(version_check("box-b", &Value::Null)["level"], "fail");
    }

    #[test]
    fn verdict_orders_fail_wait_warn_and_applies_leave_before_strict() {
        let mut checks = vec![
            check(
                "ws.nested_repo",
                "fail",
                "nested repository",
                "use --leave ws.nested_repo",
            ),
            check("shared.idle", "wait", "working", "wait for idle"),
        ];
        assert_eq!(finish_checks(&mut checks, &serde_json::json!({})), "fail");
        assert_eq!(
            finish_checks(&mut checks, &serde_json::json!({"leave":"ws.nested_repo"})),
            "wait"
        );
        assert_eq!(checks[0]["level"], "warn");
        assert_eq!(
            finish_checks(&mut checks, &serde_json::json!({"strict":true})),
            "fail"
        );
        let mut nonleavable = vec![check("dest.version", "fail", "incompatible", "deploy")];
        assert_eq!(
            finish_checks(
                &mut nonleavable,
                &serde_json::json!({"leave":"dest.version"})
            ),
            "fail"
        );
    }

    #[test]
    fn changed_model_uses_destination_roster_to_rederive_percentage()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut spec = spec()?;
        let roster = [models::RosterModel {
            id: "other-model".into(),
            window: Some(400000),
            efforts: Vec::new(),
        }];
        apply_with_roster(
            &serde_json::json!({}),
            "box-b",
            &mut spec,
            &serde_json::json!({"model":"other-model"}),
            &roster,
        )
        .map_err(|e| std::io::Error::other(e.message))?;
        assert_eq!(spec.inputs.ctx_limit, Some(280000));
        assert_eq!(spec.inputs.window_source.as_deref(), Some("roster"));
        Ok(())
    }

    #[test]
    fn missing_prerequisites_retain_the_full_catalogue_without_passing() {
        let mut checks = vec![check(
            "dest.reachable",
            "fail",
            "offline",
            "restore service",
        )];
        assert_eq!(complete_checks(&mut checks, &serde_json::json!({})), "fail");
        assert_eq!(checks.len(), CHECKS.len());
        for id in CHECKS {
            assert_eq!(checks.iter().filter(|check| check["id"] == *id).count(), 1);
        }
        assert!(
            checks
                .iter()
                .all(|check| matches!(check["level"].as_str(), Some("fail" | "warn")))
        );
    }

    #[test]
    fn destination_runtime_minimum_login_and_source_age_are_checked() {
        let mut facts = serde_json::json!({"installed":true,"logged_in":true,"version":"3.0.0","min_version":"2.0.0"});
        assert_eq!(
            runtime_check("box-b", "synthetic", Some("3.0.0"), &facts, false)["level"],
            "pass"
        );
        facts["version"] = Value::from("1.0.0");
        assert_eq!(
            runtime_check("box-b", "synthetic", None, &facts, false)["level"],
            "fail"
        );
        facts["version"] = Value::from("2.0.0");
        assert_eq!(
            runtime_check("box-b", "synthetic", Some("3.0.0"), &facts, false)["level"],
            "warn"
        );
        facts["logged_in"] = Value::Bool(false);
        assert_eq!(
            runtime_check("box-b", "synthetic", None, &facts, false)["level"],
            "fail"
        );
        assert_eq!(
            runtime_check("box-b", "synthetic", None, &facts, true)["level"],
            "warn"
        );
    }

    #[test]
    fn destination_provider_configuration_controls_observation_retention()
    -> Result<(), Box<dyn std::error::Error>> {
        let endpoint = serde_json::json!({"id":"endpoint","name":"Synthetic endpoint","base_url":"https://example.invalid/v1","wire_api":"responses"});
        let custom = serde_json::json!({"providers":{"endpoint":endpoint},"models":{"synthetic":{"default":{"provider":"endpoint"},"windows":{"synthetic-model":400000}}}});
        let mut unchanged = spec()?;
        unchanged.launch.provider = Some(endpoint.clone());
        apply(&custom, "box-b", &mut unchanged, &serde_json::json!({}))
            .map_err(|e| std::io::Error::other(e.message))?;
        assert_eq!(unchanged.inputs.ctx_window, Some(200000));
        assert_eq!(unchanged.inputs.window_source.as_deref(), Some("observed"));
        let mut changed = spec()?;
        changed.inputs.ctx_limit_source = Some("explicit".into());
        apply(&custom, "box-b", &mut changed, &serde_json::json!({}))
            .map_err(|e| std::io::Error::other(e.message))?;
        assert_eq!(changed.inputs.ctx_window, None);
        let native = serde_json::json!({"models":{"synthetic":{"default":{"provider":""},"windows":{"synthetic-model":400000}}}});
        apply(&native, "box-b", &mut unchanged, &serde_json::json!({}))
            .map_err(|e| std::io::Error::other(e.message))?;
        assert_eq!(unchanged.inputs.ctx_window, Some(400000));
        assert_eq!(unchanged.inputs.ctx_limit, Some(280000));
        assert_eq!(unchanged.launch.provider, None);
        Ok(())
    }

    #[test]
    fn path_mapping_respects_component_boundaries() {
        let mut value = serde_json::json!({"argv":["/source/work/run","/source/workbench","--flag"],"cwd":"/source/work"});
        remap(&mut value, "/source/work", "/destination/work");
        assert_eq!(value["argv"][0], "/destination/work/run");
        assert_eq!(value["argv"][1], "/source/workbench");
        assert_eq!(value["cwd"], "/destination/work");
    }
}
