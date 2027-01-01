use super::{Failure, Result, Setting};
use airship_protocol::public::Warning;
use serde_json::Value;
use std::collections::BTreeMap;

pub fn dry_run(
    invocation: super::hooks::Invocation,
    entry: &super::EntryPoint,
    hook: &str,
    input: &Value,
    context: &super::hooks::Context,
    timeout: std::time::Duration,
) -> std::result::Result<super::hooks::Reply, super::hooks::HookFailure> {
    let mut stderr_tail = String::new();
    let result = (|| {
        use std::{ffi::OsString, os::unix::fs::DirBuilderExt, path::PathBuf};
        if !cfg!(target_os = "macos") || !std::path::Path::new("/usr/bin/sandbox-exec").is_file() {
            return Err(Failure::new(
                "framework_hook_failed",
                "Hook dry-run containment unavailable",
            ));
        }
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let path = std::env::temp_dir().join(format!(
            "airship-hook-check-{}",
            crate::operations::random_hex(16).map_err(|e| Failure::invalid(e.to_string()))?
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| Failure::invalid(e.to_string()))?;
        let scratch = Scratch(path);
        let root = scratch
            .0
            .canonicalize()
            .map_err(|e| Failure::invalid(e.to_string()))?;
        let quoted = serde_json::to_string(&root).map_err(|e| Failure::invalid(e.to_string()))?;
        let profile = format!(
            "(version 1)(allow default)(deny network*)(deny mach-lookup)(deny file-write*)(allow file-write* (subpath {quoted}))(allow file-write* (literal \"/dev/null\"))(deny signal)(allow signal (target same-sandbox))(deny process-exec (literal \"/bin/launchctl\") (literal \"/usr/bin/systemctl\"))"
        );
        let mut arguments: Vec<OsString> = vec![
            "-p".into(),
            profile.into(),
            invocation.program.into_os_string(),
        ];
        arguments.extend(invocation.arguments);
        let invocation = super::hooks::Invocation {
            program: "/usr/bin/sandbox-exec".into(),
            arguments,
        };
        let environment = context
            .environment
            .iter()
            .filter(|(key, _)| {
                !matches!(
                    key.to_str(),
                    Some(
                        "HOME"
                            | "TMPDIR"
                            | "CFFIXED_USER_HOME"
                            | "XDG_CONFIG_HOME"
                            | "XDG_CACHE_HOME"
                            | "CODEX_HOME"
                            | "CLAUDE_CONFIG_DIR"
                            | "GEMINI_HOME"
                    )
                )
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .chain(
                [
                    "HOME",
                    "TMPDIR",
                    "CFFIXED_USER_HOME",
                    "XDG_CONFIG_HOME",
                    "XDG_CACHE_HOME",
                    "CODEX_HOME",
                    "CLAUDE_CONFIG_DIR",
                    "GEMINI_HOME",
                ]
                .map(|key| (key.into(), root.as_os_str().into())),
            )
            .collect();
        let context = super::hooks::Context {
            home: root.clone(),
            airship_bin: context.airship_bin.clone(),
            host: "validation".into(),
            path: context.path.clone(),
            python: context.python.clone(),
            environment,
        };
        let mut input = input.clone();
        input["root"] = serde_json::json!(root);
        let request = serde_json::json!({"api":1,"hook":hook,"dry_run":true,"input":input,"state":null,"core":{"version":airship_protocol::VERSION},"framework":{"dir":entry.directory,"name":entry.framework}});
        super::hooks::dispatch_command(
            invocation,
            entry,
            hook,
            &request,
            &context,
            timeout,
            &mut stderr_tail,
        )
    })();
    result
        .map(|response| super::hooks::Reply {
            response,
            stderr_tail: stderr_tail.clone(),
        })
        .map_err(|failure| super::hooks::HookFailure {
            failure,
            stderr_tail,
        })
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::framework::{
        EntryPoint,
        hooks::{Context, Invocation},
    };
    use std::{
        path::Path,
        time::{Duration, Instant},
    };

    #[test]
    fn hooks_execute_with_disposable_home_failure_tail_and_deadline()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let entry = EntryPoint {
            path: "/bin/sh".into(),
            directory: "/".into(),
            framework: "fixture".into(),
            builtin: None,
        };
        let context = Context {
            home: "/unavailable".into(),
            airship_bin: "/unavailable/airship".into(),
            host: "fixture".into(),
            path: "/usr/bin:/bin".into(),
            python: None,
            environment: BTreeMap::new(),
        };
        let invoke = |body: &str, timeout| {
            dry_run(
                Invocation {
                    program: "/bin/sh".into(),
                    arguments: vec!["-c".into(), body.into(), "fixture".into()],
                },
                &entry,
                "tick.check",
                &serde_json::json!({}),
                &context,
                timeout,
            )
        };
        let reply = invoke("input=$(cat); case \"$input\" in *'\"dry_run\":true'*) ;; *) exit 2;; esac; [ \"$PWD\" = \"$AIRSHIP_HOME\" ] || exit 3; printf worked > \"$HOME/marker\"; printf '{\"api\":1,\"ok\":true,\"result\":{\"root\":\"%s\"}}' \"$HOME\"", Duration::from_secs(2)).map_err(|e| e.failure)?;
        let root = reply.response["result"]["root"]
            .as_str()
            .ok_or("scratch root")?;
        assert!(!Path::new(root).exists());
        let failed = invoke(
            "cat >/dev/null; printf 'synthetic failure' >&2; exit 4",
            Duration::from_secs(2),
        )
        .err()
        .ok_or("failed hook accepted")?;
        assert!(failed.stderr_tail.contains("synthetic failure"));
        assert!(
            invoke(
                "cat >/dev/null; printf '{\"api\":1,\"ok\":false}'",
                Duration::from_secs(2)
            )
            .is_err()
        );
        let start = Instant::now();
        assert!(invoke("cat >/dev/null; /bin/sleep 10", Duration::from_millis(100)).is_err());
        assert!(start.elapsed() < Duration::from_secs(2));
        Ok(())
    }
}

pub(super) fn name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}
fn version(value: &str) -> Result<([u64; 3], Option<Vec<String>>)> {
    let (version, build) = value
        .split_once('+')
        .map_or((value, None), |(version, build)| (version, Some(build)));
    let (numbers, pre) = version
        .split_once('-')
        .map_or((version, None), |(version, pre)| (version, Some(pre)));
    let identifiers = |text: &str, prerelease: bool| -> Result<Vec<String>> {
        text.split('.')
            .map(|part| {
                if part.is_empty()
                    || !part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                    || prerelease
                        && part.bytes().all(|byte| byte.is_ascii_digit())
                        && part.len() > 1
                        && part.starts_with('0')
                {
                    return Err(Failure::invalid("invalid semver identifier"));
                }
                Ok(part.to_owned())
            })
            .collect()
    };
    if let Some(build) = build {
        identifiers(build, false)?;
    }
    let mut result = [0; 3];
    let parts: Vec<_> = numbers.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return Err(Failure::invalid("invalid version"));
    }
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty()
            || part.len() > 1 && part.starts_with('0')
            || !part.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(Failure::invalid("invalid version"));
        }
        result[i] = part
            .parse()
            .map_err(|_| Failure::invalid("invalid version"))?;
    }
    Ok((result, pre.map(|pre| identifiers(pre, true)).transpose()?))
}
fn version_order(
    left: &([u64; 3], Option<Vec<String>>),
    right: &([u64; 3], Option<Vec<String>>),
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let numbers = left.0.cmp(&right.0);
    if numbers != Ordering::Equal {
        return numbers;
    }
    let (left, right) = match (&left.1, &right.1) {
        (None, None) => return Ordering::Equal,
        (None, Some(_)) => return Ordering::Greater,
        (Some(_), None) => return Ordering::Less,
        (Some(left), Some(right)) => (left, right),
    };
    for (left, right) in left.iter().zip(right) {
        let numeric = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
        let order = match (numeric(left), numeric(right)) {
            (true, true) => left.len().cmp(&right.len()).then_with(|| left.cmp(right)),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => left.cmp(right),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    left.len().cmp(&right.len())
}
pub(super) fn manifest(
    value: &Value,
    core: &str,
    strict: bool,
    warnings: &mut Vec<Warning>,
) -> Result<()> {
    for key in ["api", "name", "version", "summary", "requires_core"] {
        if value.get(key).is_none() {
            return Err(Failure::invalid(format!("framework.json missing {key}")));
        }
    }
    if !["name", "version", "requires_core"]
        .iter()
        .all(|key| value[*key].is_string())
    {
        return Err(Failure::invalid(
            "framework name, version and requires_core must be strings",
        ));
    }
    if value["api"] != 1 {
        return Err(Failure::new(
            "framework_incompatible",
            "framework requires a different core/API version",
        ));
    }
    if !name(value["name"].as_str().unwrap_or("")) {
        return Err(Failure::invalid("invalid manifest framework name"));
    }
    let release = value["version"].as_str().unwrap_or("");
    if release
        .split(['-', '+'])
        .next()
        .unwrap_or("")
        .split('.')
        .count()
        != 3
    {
        return Err(Failure::invalid("framework version must be semver"));
    }
    version(release)?;
    if !value["summary"]
        .as_str()
        .is_some_and(|s| s.chars().count() <= 120)
    {
        return Err(Failure::invalid("summary must be at most 120 characters"));
    }
    let current = version(core)?;
    for comparator in value["requires_core"].as_str().unwrap_or("").split(',') {
        let comparator = comparator.trim();
        let op = [">=", "<=", ">", "<", "="]
            .into_iter()
            .find(|op| comparator.starts_with(op))
            .ok_or_else(|| Failure::invalid("requires_core must contain comparators"))?;
        let expected = version(comparator[op.len()..].trim())?;
        let order = version_order(&current, &expected);
        let compatible = match op {
            ">=" => !order.is_lt(),
            "<=" => !order.is_gt(),
            ">" => order.is_gt(),
            "<" => order.is_lt(),
            _ => order.is_eq(),
        };
        if !compatible {
            return Err(Failure::new(
                "framework_incompatible",
                "framework requires a different core/API version",
            ));
        }
    }
    for key in value.as_object().into_iter().flatten().map(|(key, _)| key) {
        if !super::BLOCKS.contains(&key.as_str())
            && ![
                "api",
                "name",
                "version",
                "summary",
                "requires_core",
                "extends",
                "ejected_from",
            ]
            .contains(&key.as_str())
        {
            if strict {
                return Err(Failure::invalid(format!("unknown framework field: {key}")));
            }
            warnings.push(Warning {
                code: "framework_invalid".into(),
                message: format!("unknown framework field: {key}"),
                hint: None,
            });
        }
    }
    Ok(())
}
pub(super) fn overrides(value: &Value) -> Result<()> {
    fn walk(value: &Value) -> Result<()> {
        if let Some(object) = value.as_object() {
            for (key, value) in object {
                if matches!(key.as_str(), "exec" | "run" | "resolve")
                    && !value.is_null()
                    && !value
                        .as_str()
                        .is_some_and(|s| std::path::Path::new(s).is_absolute())
                {
                    return Err(Failure::invalid(
                        "framework override executable must be absolute",
                    ));
                }
                walk(value)?;
            }
        }
        if let Some(list) = value.as_array() {
            for value in list {
                walk(value)?;
            }
        }
        Ok(())
    }
    if !value.is_object() {
        return Err(Failure::invalid("framework overrides must be an object"));
    }
    walk(value)
}
pub(super) fn resolved(value: &Value) -> Result<()> {
    let gap = &value["ticks"]["completion_gap_seconds"];
    if !gap.is_null() && gap.as_u64().is_none_or(|seconds| seconds < 60) {
        return Err(Failure::invalid(
            "ticks completion_gap_seconds must be an integer of at least 60",
        ));
    }
    if let Some(checks) = value["ticks"]["checks"].as_array() {
        for check in checks {
            if !check["every_minutes"]
                .as_u64()
                .is_some_and(|minutes| minutes > 0)
            {
                return Err(Failure::invalid(
                    "tick every_minutes must be a positive integer",
                ));
            }
        }
    }
    if let Some(roles) = value["roles"].as_object() {
        for (name, role) in roles {
            if name.starts_with('$') {
                continue;
            }
            if ["run", "ls", "stop", "reap"].contains(&name.as_str()) {
                return Err(Failure::invalid("framework role collides with a lane verb"));
            }
            if !matches!(role["kind"].as_str(), None | Some("lane" | "orchestrator")) {
                return Err(Failure::invalid("role kind must be lane or orchestrator"));
            }
            super::flags::declarations(name, role.get("flags"))?;
            if role["runtime"] == "none" && role["run"].is_null() {
                return Err(Failure::invalid("runtime none requires a runner"));
            }
            if role["kind"] == "orchestrator" && !role["run"].is_null() {
                return Err(Failure::invalid("orchestrator cannot have a runner"));
            }
            if role["kind"].as_str().unwrap_or("lane") == "lane"
                && ["inbox", "may_ask"].iter().any(|cap| {
                    role["caps"][cap] == true
                        || role[cap] == true
                        || role["caps"]
                            .as_array()
                            .is_some_and(|caps| caps.iter().any(|v| v == cap))
                })
            {
                return Err(Failure::invalid("lane cannot gain inbox or may_ask"));
            }
        }
    }
    if let Some(settings) = value["settings"].as_object() {
        for schema in settings.values() {
            let schema: Setting = serde_json::from_value(schema.clone())
                .map_err(|e| Failure::invalid(e.to_string()))?;
            setting(&schema, &schema.default)?;
        }
    }
    Ok(())
}
pub(super) fn setting(schema: &Setting, value: &Value) -> Result<()> {
    if !matches!(
        schema.kind.as_str(),
        "string" | "int" | "number" | "bool" | "list" | "enum"
    ) {
        return Err(Failure::invalid("unknown setting type"));
    }
    if value.is_null() {
        return Ok(());
    }
    let valid = match schema.kind.as_str() {
        "string" => value.is_string(),
        "int" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "bool" => value.is_boolean(),
        "list" => value.is_array(),
        "enum" => schema
            .fields
            .get("enum")
            .and_then(Value::as_array)
            .is_some_and(|values| values.contains(value)),
        _ => false,
    };
    if !valid {
        return Err(Failure::invalid("setting value does not match its schema"));
    }
    if let Some(number) = value.as_f64()
        && (schema
            .fields
            .get("minimum")
            .and_then(Value::as_f64)
            .is_some_and(|min| number < min)
            || schema
                .fields
                .get("maximum")
                .and_then(Value::as_f64)
                .is_some_and(|max| number > max))
    {
        return Err(Failure::invalid("setting value exceeds schema bounds"));
    }
    Ok(())
}

pub(super) fn entrypoints(
    value: &Value,
    pointer: &str,
    provenance: &std::collections::BTreeMap<String, super::Provenance>,
    builtin_root: &std::path::Path,
    modes: &std::collections::BTreeSet<&str>,
) -> Result<()> {
    if let Some(object) = value.as_object() {
        for (key, value) in object {
            let path = format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"));
            if matches!(
                key.as_str(),
                "exec"
                    | "run"
                    | "resolve"
                    | "file"
                    | "prompt"
                    | "kickoff"
                    | "request"
                    | "resume"
                    | "resume_note"
            ) && value.as_str().is_some_and(|path| {
                std::path::Path::new(path)
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
            }) {
                return Err(Failure::invalid(
                    "framework path escapes declaring directory",
                ));
            }
            let executable_field = key == "exec"
                || matches!(key.as_str(), "run" | "resolve")
                    && pointer.starts_with("/roles/")
                    && pointer.matches('/').count() == 2;
            if executable_field && value.is_object() {
                let mode = value["builtin"]
                    .as_str()
                    .ok_or_else(|| Failure::invalid("native entrypoint needs a mode name"))?;
                if !modes.contains(mode)
                    || !provenance.get(&path).is_some_and(|origin| {
                        origin.directory.starts_with(
                            builtin_root
                                .canonicalize()
                                .unwrap_or_else(|_| builtin_root.to_owned()),
                        )
                    })
                {
                    return Err(Failure::invalid(format!(
                        "unknown or untrusted native framework mode {mode} at {path}"
                    )));
                }
            }
            entrypoints(value, &path, provenance, builtin_root, modes)?;
        }
    }
    if let Some(list) = value.as_array() {
        for (i, value) in list.iter().enumerate() {
            entrypoints(
                value,
                &format!("{pointer}/{i}"),
                provenance,
                builtin_root,
                modes,
            )?;
        }
    }
    Ok(())
}

pub(super) fn base_paths(value: &mut Value, parent: &std::path::Path) -> Result<()> {
    match value {
        Value::String(path) if path.starts_with("$base/") => {
            let relative = &path[6..];
            if std::path::Path::new(relative)
                .components()
                .any(|part| part == std::path::Component::ParentDir)
            {
                return Err(Failure::invalid(
                    "framework path escapes declaring directory",
                ));
            }
            *path = parent.join(relative).to_string_lossy().into_owned();
        }
        Value::Object(object) => {
            for value in object.values_mut() {
                base_paths(value, parent)?;
            }
        }
        Value::Array(list) => {
            for value in list {
                base_paths(value, parent)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn files_and_templates(
    framework: &super::Framework,
    value: &Value,
    pointer: &str,
    context: &Value,
) -> Result<()> {
    if let Some(text) = value.as_str().filter(|text| text.contains("{{")) {
        super::render(text, context)?;
    }
    if let Some(object) = value.as_object() {
        for (key, value) in object {
            let path = format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"));
            if matches!(
                key.as_str(),
                "file" | "prompt" | "kickoff" | "request" | "resume" | "resume_note"
            ) && value.is_string()
                && let Some(text) = framework.read_text(&path)?
            {
                super::render(&text, context)?;
            }
            if matches!(key.as_str(), "exec" | "run" | "resolve") && value.is_string() {
                let entry = framework
                    .entry_point(&path)?
                    .ok_or_else(|| Failure::invalid("missing framework entrypoint"))?;
                use std::os::unix::fs::PermissionsExt;
                let metadata =
                    std::fs::metadata(&entry.path).map_err(|e| Failure::invalid(e.to_string()))?;
                if !metadata.is_file() {
                    return Err(Failure::invalid("entrypoint is not a file"));
                }
                if entry.path.extension() != Some(std::ffi::OsStr::new("py")) {
                    let bytes =
                        std::fs::read(&entry.path).map_err(|e| Failure::invalid(e.to_string()))?;
                    if metadata.permissions().mode() & 0o111 == 0 || !bytes.starts_with(b"#!") {
                        return Err(Failure::invalid(
                            "entrypoint must be executable with a shebang",
                        ));
                    }
                }
            }
            if pointer.starts_with("/roles/") && pointer.matches('/').count() == 2 && key == "name"
            {
                let name = super::render(
                    value
                        .as_str()
                        .ok_or_else(|| Failure::invalid("role name must be a template"))?,
                    context,
                )?;
                if name.is_empty()
                    || name.len() > 40
                    || !name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                {
                    return Err(Failure::invalid(
                        "role name template renders an invalid unit name",
                    ));
                }
            }
            files_and_templates(framework, value, &path, context)?;
        }
    }
    if let Some(list) = value.as_array() {
        for (i, value) in list.iter().enumerate() {
            files_and_templates(framework, value, &format!("{pointer}/{i}"), context)?;
        }
    }
    Ok(())
}

pub(super) fn overlay(
    value: &Value,
    document: &Value,
    directory: &std::path::Path,
) -> Result<BTreeMap<std::path::PathBuf, Vec<u8>>> {
    let mut files = BTreeMap::new();
    let object = value
        .as_object()
        .ok_or_else(|| Failure::invalid("repo overlay must be an object"))?;
    for (key, value) in object {
        match key.as_str() {
            "settings" if value.is_object() => {}
            "brief"
                if value
                    .as_object()
                    .is_some_and(|object| object.keys().all(|key| key == "sections")) =>
            {
                if let Some(sections) = value.get("sections") {
                    let sections = sections
                        .as_array()
                        .ok_or_else(|| Failure::invalid("repo brief sections must be an array"))?;
                    for section in sections {
                        let section = section.as_object().ok_or_else(|| {
                            Failure::invalid("repo brief section must be an object")
                        })?;
                        if section.keys().any(|key| {
                            !matches!(
                                key.as_str(),
                                "id" | "file" | "for" | "when" | "before" | "after" | "remove"
                            )
                        }) || !section
                            .get("id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| !id.is_empty())
                            || ["when", "before", "after"].iter().any(|key| {
                                section.get(*key).is_some_and(|value| !value.is_string())
                            })
                            || section
                                .get("remove")
                                .is_some_and(|value| !value.is_boolean())
                            || section.get("for").is_some_and(|value| {
                                !value
                                    .as_array()
                                    .is_some_and(|items| items.iter().all(Value::is_string))
                            })
                        {
                            return Err(Failure::invalid("invalid repo brief section fields"));
                        }
                        if let Some(file) = section.get("file") {
                            let path =
                                file.as_str().map(std::path::Path::new).ok_or_else(|| {
                                    Failure::invalid("repo brief file must be a relative path")
                                })?;
                            if path.as_os_str().is_empty()
                                || path.is_absolute()
                                || path
                                    .components()
                                    .any(|part| part == std::path::Component::ParentDir)
                            {
                                return Err(Failure::invalid(
                                    "repo brief file must be a confined relative path",
                                ));
                            }
                            let root = directory
                                .canonicalize()
                                .map_err(|e| Failure::invalid(e.to_string()))?;
                            let resolved = root
                                .join(path)
                                .canonicalize()
                                .map_err(|e| Failure::invalid(e.to_string()))?;
                            if !resolved.starts_with(&root) || !resolved.is_file() {
                                return Err(Failure::invalid(
                                    "repo brief file escapes overlay directory",
                                ));
                            }
                            let bytes = std::fs::read(resolved)
                                .map_err(|e| Failure::invalid(e.to_string()))?;
                            files.insert(directory.join(path), bytes);
                        }
                    }
                }
            }
            "roles" if value.is_object() => {
                for (name, role) in value.as_object().into_iter().flatten() {
                    if document["roles"].get(name).is_none()
                        || !role
                            .as_object()
                            .is_some_and(|object| object.keys().all(|key| key == "vars"))
                    {
                        return Err(Failure::invalid(
                            "repo overlay may only change existing role vars",
                        ));
                    }
                }
            }
            _ => return Err(Failure::invalid("repo overlay contains a forbidden block")),
        }
    }
    Ok(files)
}
