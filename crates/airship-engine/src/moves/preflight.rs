use super::{command, deps, options::check, session};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Source {
    pub checks: Vec<Value>,
    pub mcp: BTreeSet<String>,
    pub tools: BTreeSet<String>,
    pub pins: BTreeMap<String, String>,
    pub ports: BTreeSet<u16>,
    #[serde(default)]
    pub workspace_mode: String,
}

fn read(path: &Path) -> Option<String> {
    crate::runtimes::roster::read_native_file(path)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
}

fn output(program: &Path, args: &[&str], cwd: &Path, seconds: u64) -> Option<String> {
    let args = args
        .iter()
        .map(std::ffi::OsString::from)
        .collect::<Vec<_>>();
    command::run_env(
        program,
        &args,
        Some(cwd),
        Duration::from_secs(seconds),
        1024 * 1024,
        &std::env::var("PATH")
            .ok()
            .map(|path| [("PATH".into(), path)].into())
            .unwrap_or_default(),
    )
    .ok()
    .filter(|result| result.status.success())
    .map(|result| String::from_utf8_lossy(&result.stdout).into_owned())
}

fn executable(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        return None;
    }
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .chain([
            PathBuf::from("/usr/bin"),
            PathBuf::from("/usr/sbin"),
            PathBuf::from("/bin"),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ])
        .map(|path| path.join(name))
        .find(|path| {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(path).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}

pub fn mcp(files: &[PathBuf]) -> Result<BTreeSet<String>, crate::runtimes::AdapterError> {
    let mut names = BTreeSet::new();
    for file in files {
        let bytes = match crate::runtimes::roster::read_native_file(file) {
            Ok(bytes) => bytes,
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => continue,
            Err(failure) => return Err(session::error(failure)),
        };
        let text = String::from_utf8(bytes).map_err(session::error)?;
        {
            if file
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                let value: Value = serde_json::from_str(&text).map_err(session::error)?;
                for key in ["mcpServers", "mcp_servers"] {
                    names.extend(
                        value[key]
                            .as_object()
                            .into_iter()
                            .flat_map(|servers| servers.keys().cloned()),
                    );
                }
            }
            for line in text.lines() {
                if let Some(name) = line
                    .trim()
                    .strip_prefix("[mcp_servers.")
                    .and_then(|line| line.strip_suffix(']'))
                {
                    let name = if let Some(quoted) = name.strip_prefix('"') {
                        quoted.split('"').next().unwrap_or(quoted)
                    } else {
                        name.split('.').next().unwrap_or(name)
                    };
                    names.insert(name.to_owned());
                }
            }
        }
    }
    Ok(names)
}

fn matches_pattern(pattern: &str, text: &str) -> Result<bool, crate::runtimes::AdapterError> {
    regex::RegexBuilder::new(pattern)
        .size_limit(1024 * 1024)
        .build()
        .map(|regex| regex.is_match(text))
        .map_err(session::error)
}

pub fn inspect(
    root: &Path,
    mcp_files: &[PathBuf],
    framework: &Value,
    tree: &[Value],
    trusted: bool,
    after_blockers: bool,
) -> Result<Source, crate::runtimes::AdapterError> {
    let mut source = Source::default();
    match mcp(mcp_files) {
        Ok(names) => source.mcp = names,
        Err(failure) => source.checks.push(check(
            "session.mcp",
            "warn",
            format!("Source MCP inspection failed: {}", failure.message),
            "Repair the user-scope MCP configuration",
        )),
    }
    match deps::scan(root)? {
        Some(jobs) => {
            for job in jobs {
                if let Some(tool) = job.argv.first().filter(|tool| !tool.contains('/')) {
                    source.tools.insert(tool.clone());
                }
            }
        }
        None => source.checks.push(check(
            "ws.dependency_scan",
            "fail",
            format!(
                "Folder too large to scan for dependencies (over {} entries)",
                deps::SCAN_BOUND
            ),
            "Move a smaller project folder, or start the unit in the repository it works on",
        )),
    }
    for (file, tool) in [
        (".nvmrc", "node"),
        (".node-version", "node"),
        (".python-version", "python3"),
    ] {
        if let Some(pin) = read(&root.join(file)) {
            source
                .pins
                .insert(tool.into(), pin.trim().trim_start_matches('v').into());
            source.tools.insert(tool.into());
        }
    }
    if let Some(package) =
        read(&root.join("package.json")).and_then(|text| serde_json::from_str::<Value>(&text).ok())
    {
        if let Some(pin) = package["engines"]["node"].as_str() {
            source
                .pins
                .entry("node".into())
                .or_insert_with(|| pin.into());
            source.tools.insert("node".into());
        }
        if let Some((tool, version)) = package["packageManager"]
            .as_str()
            .and_then(|pin| pin.split_once('@'))
        {
            if !probe_tool(tool) {
                return Err(session::error(
                    "Unsupported packageManager tool in workspace metadata",
                ));
            }
            source.pins.insert(
                tool.into(),
                version.split('+').next().unwrap_or(version).into(),
            );
            source.tools.insert(tool.into());
        }
    }
    let base = output(
        Path::new("/usr/bin/git"),
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        root,
        2,
    )
    .and_then(|path| PathBuf::from(path.trim()).parent().map(Path::to_path_buf))
    .unwrap_or_else(|| root.into());
    source.workspace_mode = if base.join(".git").exists() || root.join(".git").exists() {
        "git"
    } else {
        "directory"
    }
    .into();
    let repo = match read(&base.join(".airship/move.json")) {
        Some(text) => serde_json::from_str::<Value>(&text).map_err(session::error)?,
        None => Value::Null,
    };
    let blockers = repo
        .get("blockers")
        .unwrap_or(&framework["move"]["blockers"]);
    source.checks.extend(blockers_checks(
        root,
        blockers,
        tree,
        trusted,
        after_blockers,
    )?);
    match listening_ports(root, tree) {
        Ok(ports) => source.ports = ports,
        Err(failure) => source.checks.push(check(
            "dest.ports",
            "warn",
            format!("Source port inspection failed: {failure}"),
            "Restore the source listening-port inspector",
        )),
    }
    let mut owned = Vec::new();
    let mut shared = Vec::new();
    if let Some(docker) = executable("docker") {
        if let Some(ids) = output(&docker, &["ps", "-q"], root, 2) {
            let ids = ids.split_whitespace().take(128).collect::<Vec<_>>();
            if !ids.is_empty() {
                let mut args = vec!["inspect"];
                args.extend(ids);
                if let Some(containers) = output(&docker, &args, root, 3)
                    .and_then(|text| serde_json::from_str::<Vec<Value>>(&text).ok())
                {
                    (owned, shared) = compose_projects(root, tree, &containers);
                } else {
                    source.checks.push(check(
                        "shared.containers",
                        "warn",
                        "Container inspection failed",
                        "Restore the Docker inspection connection",
                    ));
                }
            }
        } else {
            for id in ["shared.stack", "shared.containers"] {
                source.checks.push(check(
                    id,
                    "warn",
                    "Docker did not answer the bounded container inspection",
                    "Restore Docker before inspecting compose ownership",
                ));
            }
        }
    } else if tree.iter().any(compose_process) {
        for id in ["shared.stack", "shared.containers"] {
            source.checks.push(check(
                id,
                "warn",
                "Docker client unavailable for an active compose process",
                "Restore Docker before inspecting active compose projects",
            ));
        }
    }
    if let Some(pattern) = blockers["compose_project"].as_str() {
        let projects = owned
            .iter()
            .chain(&shared)
            .filter_map(|project| match matches_pattern(pattern, project) {
                Ok(true) => Some(Ok(project.clone())),
                Ok(false) => None,
                Err(failure) => Some(Err(failure)),
            })
            .collect::<Result<Vec<_>, _>>()?;
        if !projects.is_empty() {
            for check in source
                .checks
                .iter_mut()
                .filter(|check| check["id"] == "shared.blockers")
            {
                check["level"] = json!(if after_blockers { "wait" } else { "fail" });
                check["title"] = json!(format!(
                    "{}; compose blockers: {}",
                    check["title"].as_str().unwrap_or(""),
                    projects.join(", ")
                ));
            }
        }
    }
    if !source
        .checks
        .iter()
        .any(|check| check["id"] == "shared.stack")
    {
        source.checks.push(stack_check(&shared, after_blockers));
    }
    if !source
        .checks
        .iter()
        .any(|check| check["id"] == "shared.containers")
    {
        source.checks.push(check(
            "shared.containers",
            if owned.is_empty() { "pass" } else { "warn" },
            format!("Owned containers retained on source: {}", owned.join(", ")),
            owned
                .iter()
                .map(|project| format!("docker compose -p {project} stop"))
                .collect::<Vec<_>>()
                .join("; ")
                .to_string(),
        ));
    }
    source.checks.push(check(
        "shared.strays",
        "info",
        format!(
            "{} verified source processes inspected; unowned processes remain on source",
            tree.len()
        ),
        "",
    ));
    Ok(source)
}

fn argv(process: &Value) -> String {
    process["argv"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn probe(
    home: &Path,
    mcp_files: &[PathBuf],
    request: &Source,
    required: &BTreeSet<String>,
    requirements: &Value,
) -> Value {
    let until = std::time::Instant::now() + Duration::from_secs(7);
    let names = request
        .tools
        .iter()
        .chain(required)
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut tools = BTreeMap::new();
    for batch in names.chunks(8) {
        let results = std::thread::scope(|scope| {
            let workers = batch
                .iter()
                .map(|tool| {
                    scope.spawn(move || {
                        let program = executable(tool);
                        let version = if std::time::Instant::now() < until {
                            program
                                .as_ref()
                                .and_then(|program| output(program, &["--version"], home, 2))
                                .map(|text| text.lines().next().unwrap_or("").to_owned())
                        } else {
                            None
                        };
                        let required_ok = if required.contains(tool) && std::time::Instant::now()<until {
                            Some(if let Some(args)=requirements[tool]["check"].as_array() {
                                let args=args.iter().filter_map(Value::as_str).collect::<Vec<_>>();
                                args.first().and_then(|name|executable(name)).and_then(|program|output(&program,&args[1..],home,6)).is_some()
                            } else {version.is_some()})
                        } else {None};
                        (
                            tool.clone(),
                            json!({"available":program.is_some(),"version":version,"required_ok":required_ok}),
                        )
                    })
                })
                .collect::<Vec<_>>();
            workers
                .into_iter()
                .filter_map(|worker| worker.join().ok())
                .collect::<Vec<_>>()
        });
        tools.extend(results);
    }
    let ports = request
        .ports
        .iter()
        .map(|port| {
            let free = port_free(*port);
            let owner = if free || std::time::Instant::now() >= until {
                None
            } else {
                executable("lsof").and_then(|program| {
                    output(
                        &program,
                        &["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fpc"],
                        home,
                        1,
                    )
                })
            };
            (port.to_string(), json!({"free":free,"owner":owner}))
        })
        .collect::<BTreeMap<_, _>>();
    let case = case_insensitive(home).ok();
    json!({"mcp":mcp(mcp_files).ok(),"tools":tools,"required":required,"ports":ports,"case_insensitive":case})
}

fn case_insensitive(root: &Path) -> std::io::Result<bool> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
    let name = format!(
        ".airship-case-{}",
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    let path = root.join(&name);
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let insensitive = root.join(name.to_uppercase()).try_exists();
    drop(file);
    fs::remove_file(path)?;
    insensitive
}

pub fn checks(source: &Source, facts: &Value, required: &BTreeSet<String>) -> Vec<Value> {
    let mut checks = source.checks.clone();
    let required: BTreeSet<_> = required
        .iter()
        .cloned()
        .chain(
            facts["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from),
        )
        .collect();
    let missing = source
        .mcp
        .iter()
        .filter(|name| {
            !facts["mcp"].as_array().is_some_and(|names| {
                names
                    .iter()
                    .any(|value| value.as_str() == Some(name.as_str()))
            })
        })
        .cloned()
        .collect::<Vec<_>>();
    checks.push(check(
        "session.mcp",
        if !missing.is_empty() { "warn" } else { "pass" },
        if missing.is_empty() {
            "Destination MCP requirements satisfied".into()
        } else {
            format!("Missing destination MCP servers: {}", missing.join(", "))
        },
        "Configure missing user-scope MCP servers on the destination",
    ));
    let absent = source
        .tools
        .iter()
        .chain(&required)
        .filter(|tool| {
            facts["tools"][*tool]["available"] != true
                || required.contains(*tool) && facts["tools"][*tool]["required_ok"] == false
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    let required_unknown = required
        .iter()
        .any(|tool| !facts["tools"][tool]["required_ok"].is_boolean());
    checks.push(check(
        "dest.tools",
        if absent.iter().any(|tool| required.contains(tool)) {
            "fail"
        } else if !absent.is_empty() || required_unknown {
            "warn"
        } else {
            "pass"
        },
        if absent.is_empty() {
            if required_unknown {
                "Destination required tool checks are unavailable".into()
            } else {
                "Destination tool requirements satisfied".into()
            }
        } else {
            format!(
                "Missing or failing destination tools: {}",
                absent.into_iter().collect::<Vec<_>>().join(", ")
            )
        },
        "Install required commands and satisfy the destination framework command checks",
    ));
    let mismatches = source
        .pins
        .iter()
        .filter(|(tool, pin)| {
            !facts["tools"][*tool]["version"]
                .as_str()
                .is_some_and(|version| version_matches(pin, version))
        })
        .map(|(tool, pin)| {
            format!(
                "{tool}: requires {pin}, found {}",
                facts["tools"][tool]["version"]
            )
        })
        .collect::<Vec<_>>();
    checks.push(check(
        "dest.toolchain",
        if mismatches.is_empty() {
            "pass"
        } else {
            "warn"
        },
        if mismatches.is_empty() {
            "Destination toolchain requirements satisfied".into()
        } else {
            format!("Toolchain mismatches: {}", mismatches.join("; "))
        },
        "Install the pinned workspace toolchain on the destination",
    ));
    let busy = source
        .ports
        .iter()
        .filter(|port| facts["ports"][port.to_string()]["free"] != true)
        .map(|port| {
            format!(
                "{port} ({})",
                facts["ports"][port.to_string()]["owner"]
                    .as_str()
                    .unwrap_or("owner unavailable")
            )
        })
        .collect::<Vec<_>>();
    checks.push(check(
        "dest.ports",
        if busy.is_empty() { "pass" } else { "warn" },
        if busy.is_empty() {
            "Destination port requirements satisfied".into()
        } else {
            format!("Destination ports unavailable: {}", busy.join(", "))
        },
        "Free the listed destination listening ports",
    ));
    checks.push(check(
        "dest.case_insensitive",
        if facts["case_insensitive"].is_boolean() {
            "info"
        } else {
            "warn"
        },
        match facts["case_insensitive"].as_bool() {
            Some(true) => "Destination filesystem is case insensitive",
            Some(false) => "Destination filesystem is case sensitive",
            None => "Destination filesystem case sensitivity could not be inspected",
        },
        "Use a writable destination filesystem to probe case sensitivity",
    ));
    checks
}

pub fn requirements(framework: &Value, role: &str) -> BTreeSet<String> {
    framework["requires"]["commands"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, requirement)| {
            requirement["for_roles"]
                .as_array()
                .is_none_or(|roles| roles.iter().any(|value| value == role))
        })
        .map(|(name, _)| name.clone())
        .collect()
}

pub fn probe_tool(tool: &str) -> bool {
    matches!(
        tool,
        "node"
            | "python3"
            | "pnpm"
            | "npm"
            | "yarn"
            | "bun"
            | "uv"
            | "poetry"
            | "pipenv"
            | "bundle"
            | "composer"
            | "mix"
            | "dart"
    )
}

fn version_matches(pin: &str, output: &str) -> bool {
    fn parts(text: &str) -> Vec<u64> {
        text.trim_start_matches('v')
            .split('.')
            .take(3)
            .map_while(|part| part.parse().ok())
            .collect()
    }
    let actual = output
        .split_whitespace()
        .map(parts)
        .find(|parts| !parts.is_empty())
        .unwrap_or_default();
    if actual.is_empty() {
        return false;
    }
    pin.split("||").any(|alternative| {
        alternative.split_whitespace().all(|constraint| {
            let operator = [">=", "<=", ">", "<", "^", "~", "="]
                .into_iter()
                .find(|operator| constraint.starts_with(operator))
                .unwrap_or("");
            let wanted = parts(constraint.trim_start_matches(operator));
            if wanted.is_empty() {
                return constraint == "*";
            }
            let mut left = actual.clone();
            left.resize(3, 0);
            let mut right = wanted.clone();
            right.resize(3, 0);
            match operator {
                ">=" => left >= right,
                "<=" => left <= right,
                ">" => left > right,
                "<" => left < right,
                "^" => {
                    left >= right && left[0] == right[0] && (right[0] != 0 || left[1] == right[1])
                }
                "~" => {
                    left >= right
                        && left[0] == right[0]
                        && (wanted.len() == 1 || left[1] == right[1])
                }
                _ => left.starts_with(&wanted),
            }
        })
    })
}

fn blockers_checks(
    root: &Path,
    blockers: &Value,
    tree: &[Value],
    trusted: bool,
    after_blockers: bool,
) -> Result<Vec<Value>, crate::runtimes::AdapterError> {
    let mut checks = Vec::new();
    let mut entries = blockers.as_array().cloned().unwrap_or_default();
    if let Some(short) = blockers.as_object() {
        for pattern in short
            .get("process_argv")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            entries.push(json!({"argv":pattern,"label":pattern,"status":"wait"}));
        }
        for path in short
            .get("lock_files")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            entries.push(json!({"pidfile":path,"label":path,"status":"wait"}));
        }
    }
    let mut active = Vec::new();
    let mut hard_fail = false;
    for entry in entries {
        let mut reason = None;
        if let Some(path) = entry["pidfile"].as_str() {
            let path = root.join(path);
            reason = read(&path)
                .and_then(|pid| pid.trim().parse::<u64>().ok())
                .filter(|pid| {
                    tree.iter()
                        .any(|process| process["pid"].as_u64() == Some(*pid))
                })
                .map(|_| {
                    entry["label"]
                        .as_str()
                        .unwrap_or("pidfile blocker")
                        .to_owned()
                });
        }
        if let Some(pattern) = entry["argv"].as_str()
            && tree
                .iter()
                .map(|process| matches_pattern(pattern, &argv(process)))
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .any(|matched| matched)
        {
            reason = Some(entry["label"].as_str().unwrap_or(pattern).to_owned());
        }
        if let Some(script) = entry["command"].as_str() {
            if !trusted {
                checks.push(check("ws.repo_config","warn","Untrusted blocker command skipped", "Trust the repository with airship repo trust before evaluating executable blockers"));
                continue;
            }
            let args = ["-c".into(), script.into()];
            let result = command::run(
                Path::new("/bin/sh"),
                &args,
                Some(root),
                Duration::from_secs(10),
                65536,
            );
            if !result.as_ref().is_ok_and(|output| output.status.success()) {
                reason = Some(
                    result
                        .ok()
                        .and_then(|output| String::from_utf8(output.stdout).ok())
                        .and_then(|text| text.lines().next().map(String::from))
                        .filter(|line| !line.is_empty())
                        .unwrap_or_else(|| {
                            entry["label"]
                                .as_str()
                                .unwrap_or("blocker command failed")
                                .into()
                        }),
                );
            }
        }
        if let Some(reason) = reason {
            hard_fail |= entry["status"] == "fail";
            active.push(reason);
        }
    }
    checks.push(check(
        "shared.blockers",
        if active.is_empty() {
            "pass"
        } else if after_blockers && !hard_fail {
            "wait"
        } else {
            "fail"
        },
        if active.is_empty() {
            "No active declared blockers".into()
        } else {
            active.join("; ")
        },
        "Finish declared blockers or use --after-blockers",
    ));
    Ok(checks)
}

fn compose_projects(
    root: &Path,
    tree: &[Value],
    containers: &[Value],
) -> (Vec<String>, Vec<String>) {
    let mut owned = Vec::new();
    let mut shared = Vec::new();
    for container in containers {
        let labels = &container["Config"]["Labels"];
        let Some(project) = labels["com.docker.compose.project"].as_str() else {
            continue;
        };
        let dir = labels["com.docker.compose.project.working_dir"]
            .as_str()
            .unwrap_or("");
        if !dir.is_empty() && Path::new(dir).starts_with(root) {
            owned.push(project.to_owned());
        } else if tree.iter().any(|process| {
            if !compose_process(process) {
                return false;
            }
            let args = process["argv"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>();
            let explicit = args
                .windows(2)
                .find(|pair| matches!(pair[0], "-p" | "--project-name"))
                .map(|pair| pair[1])
                .or_else(|| {
                    args.iter()
                        .find_map(|arg| arg.strip_prefix("--project-name="))
                });
            match explicit {
                Some(name) => name == project,
                None => process["cwd"].as_str() == Some(dir),
            }
        }) {
            shared.push(project.to_owned());
        }
    }
    (owned, shared)
}

pub fn apply_case(checks: &mut [Value], facts: &Value) {
    for check in checks
        .iter_mut()
        .filter(|check| check["id"] == "ws.case_collision")
    {
        if facts["case_insensitive"] == false {
            check["level"] = json!("pass");
        } else if !facts["case_insensitive"].is_boolean() && check["level"] == "fail" {
            check["level"] = json!("warn");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    type TestResult = Result<(), Box<dyn std::error::Error>>;
    fn level(checks: &[Value], id: &str) -> String {
        checks
            .iter()
            .find(|check| check["id"] == id)
            .and_then(|check| check["level"].as_str())
            .unwrap_or("missing")
            .to_owned()
    }
    fn facts() -> Value {
        json!({"mcp":["synthetic-server"],"tools":{"node":{"available":true,"version":"v22.1.0"}},"ports":{"4321":{"free":true}},"case_insensitive":false})
    }

    #[test]
    fn mcp_reads_user_json_and_toml_names_without_credentials() -> TestResult {
        let root = std::env::temp_dir().join(format!(
            "airship-preflight-{}",
            crate::operations::random_hex(8)?
        ));
        fs::create_dir(&root)?;
        fs::write(
            root.join("config.toml"),
            "[mcp_servers.synthetic]\ncommand = 'private-value'\n",
        )?;
        fs::write(
            root.join("settings.json"),
            r#"{"mcpServers":{"second":{"token":"private-value"}}}"#,
        )?;
        assert_eq!(
            mcp(&[root.join("settings.json"), root.join("config.toml")])?,
            ["synthetic".into(), "second".into()].into()
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn mcp_warns_only_for_missing_server_names_and_strict_rejects() {
        let source = Source {
            mcp: ["synthetic-server".into()].into(),
            ..Default::default()
        };
        assert_eq!(
            level(&checks(&source, &facts(), &BTreeSet::new()), "session.mcp"),
            "pass"
        );
        let mut missing = facts();
        missing["mcp"] = json!([]);
        let mut checks = checks(&source, &missing, &BTreeSet::new());
        assert_eq!(level(&checks, "session.mcp"), "warn");
        assert_eq!(
            super::super::options::complete_checks(&mut checks, &json!({"strict":true})),
            "fail"
        );
    }

    #[test]
    fn blocker_regex_and_pidfile_match_only_the_verified_tree() -> TestResult {
        let root = std::env::temp_dir().join(format!(
            "airship-blockers-{}",
            crate::operations::random_hex(8)?
        ));
        fs::create_dir(&root)?;
        fs::write(root.join("owned.pid"), "77")?;
        fs::write(root.join("foreign.pid"), "99")?;
        let tree = vec![json!({"pid":77,"argv":["make","check"]})];
        let blockers = json!([{"argv":r"(^|/)make\s+check\b","label":"gate"},{"pidfile":"owned.pid","label":"owned"},{"pidfile":"foreign.pid","label":"foreign"}]);
        let checks = blockers_checks(&root, &blockers, &tree, false, false)?;
        assert_eq!(level(&checks, "shared.blockers"), "fail");
        assert!(
            checks[0]["title"]
                .as_str()
                .is_some_and(|title| title.contains("gate")
                    && title.contains("owned")
                    && !title.contains("foreign"))
        );
        assert_eq!(
            level(
                &blockers_checks(&root, &blockers, &tree, false, true)?,
                "shared.blockers"
            ),
            "wait"
        );
        assert_eq!(
            level(
                &blockers_checks(&root, &blockers, &[], false, false)?,
                "shared.blockers"
            ),
            "pass"
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn untrusted_blocker_commands_are_reported_without_execution() -> TestResult {
        let checks = blockers_checks(
            Path::new("/synthetic"),
            &json!([{"command":"exit 1"}]),
            &[],
            false,
            false,
        )?;
        assert_eq!(level(&checks, "ws.repo_config"), "warn");
        Ok(())
    }

    #[test]
    fn compose_ownership_distinguishes_workspace_and_shared_stack() {
        let container = |project: &str, dir: &str| json!({"Config":{"Labels":{"com.docker.compose.project":project,"com.docker.compose.project.working_dir":dir}}});
        let tree = vec![json!({"argv":["docker","compose","-p","shared","up"]})];
        let (owned, shared) = compose_projects(
            Path::new("/synthetic/workspace"),
            &tree,
            &[
                container("owned", "/synthetic/workspace/services"),
                container("shared", "/synthetic/other"),
                container("foreign", "/foreign"),
            ],
        );
        assert_eq!(owned, vec!["owned"]);
        assert_eq!(shared, vec!["shared"]);
    }

    #[test]
    fn destination_tools_use_warning_for_dependencies_and_failure_for_framework() {
        let source = Source {
            tools: ["uv".into()].into(),
            ..Default::default()
        };
        assert_eq!(
            level(&checks(&source, &facts(), &BTreeSet::new()), "dest.tools"),
            "warn"
        );
        assert_eq!(
            level(
                &checks(&source, &facts(), &["uv".into()].into()),
                "dest.tools"
            ),
            "fail"
        );
        let mut destination = facts();
        destination["required"] = json!(["uv"]);
        assert_eq!(
            level(
                &checks(&source, &destination, &BTreeSet::new()),
                "dest.tools"
            ),
            "fail"
        );
    }

    #[test]
    fn toolchain_pins_compare_versions_and_supported_ranges() {
        for pin in ["22", "22.1.0", ">=20 <23", "^22.0.0", "~22.1.0", "20 || 22"] {
            assert!(version_matches(pin, "Node v22.1.0"), "{pin}");
        }
        assert!(!version_matches("20", "v22.1.0"));
        let source = Source {
            pins: [("node".into(), "20".into())].into(),
            ..Default::default()
        };
        assert_eq!(
            level(
                &checks(&source, &facts(), &BTreeSet::new()),
                "dest.toolchain"
            ),
            "warn"
        );
    }

    #[test]
    fn ports_are_checked_and_busy_owner_is_reported() {
        let source = Source {
            ports: [4321].into(),
            ..Default::default()
        };
        assert_eq!(
            level(&checks(&source, &facts(), &BTreeSet::new()), "dest.ports"),
            "pass"
        );
        let mut busy = facts();
        busy["ports"]["4321"] = json!({"free":false,"owner":"synthetic-listener"});
        let checks = checks(&source, &busy, &BTreeSet::new());
        assert_eq!(level(&checks, "dest.ports"), "warn");
        assert!(checks.iter().any(|check| {
            check["title"]
                .as_str()
                .is_some_and(|title| title.contains("synthetic-listener"))
        }));
    }

    #[test]
    fn filesystem_probe_cleans_its_file_and_collisions_depend_on_destination() -> TestResult {
        let root = std::env::temp_dir().join(format!(
            "airship-case-{}",
            crate::operations::random_hex(8)?
        ));
        fs::create_dir(&root)?;
        let _ = case_insensitive(&root)?;
        assert_eq!(fs::read_dir(&root)?.count(), 0);
        fs::remove_dir(root)?;
        let mut checks = vec![check("ws.case_collision", "fail", "One and one", "")];
        apply_case(&mut checks, &json!({"case_insensitive":true}));
        assert_eq!(level(&checks, "ws.case_collision"), "fail");
        apply_case(&mut checks, &json!({"case_insensitive":false}));
        assert_eq!(level(&checks, "ws.case_collision"), "pass");
        Ok(())
    }

    #[test]
    fn framework_requirements_follow_destination_roles() {
        let framework = json!({"requires":{"commands":{"one":{"for_roles":["synthetic-role"]},"two":{"for_roles":["other-role"]},"three":{}}}});
        assert_eq!(
            requirements(&framework, "synthetic-role"),
            ["one".into(), "three".into()].into()
        );
    }
}

fn stack_check(shared: &[String], after_blockers: bool) -> Value {
    check(
        "shared.stack",
        if shared.is_empty() {
            "pass"
        } else if after_blockers {
            "wait"
        } else {
            "fail"
        },
        format!("Shared compose projects: {}", shared.join(", ")),
        "Finish shared compose stacks or use --after-blockers",
    )
}

fn port_free(port: u16) -> bool {
    if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err()
        || TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).is_err()
    {
        return false;
    }
    for address in [
        std::net::Ipv6Addr::LOCALHOST,
        std::net::Ipv6Addr::UNSPECIFIED,
    ] {
        match TcpListener::bind((address, port)) {
            Ok(_) => {}
            Err(failure)
                if failure.kind() == std::io::ErrorKind::AddrNotAvailable
                    || failure.kind() == std::io::ErrorKind::Unsupported => {}
            Err(_) => return false,
        }
    }
    true
}

#[cfg(target_os = "macos")]
fn listening_ports(root: &Path, tree: &[Value]) -> std::io::Result<BTreeSet<u16>> {
    let pids = tree
        .iter()
        .filter_map(|process| process["pid"].as_u64())
        .map(|pid| pid.to_string())
        .collect::<Vec<_>>()
        .join(",");
    if pids.is_empty() {
        return Ok(BTreeSet::new());
    }
    let program = executable("lsof").ok_or_else(|| std::io::Error::other("lsof unavailable"))?;
    let args = ["-nP", "-a", "-p", &pids, "-iTCP", "-sTCP:LISTEN", "-Fn"]
        .iter()
        .map(std::ffi::OsString::from)
        .collect::<Vec<_>>();
    let result = command::run(
        &program,
        &args,
        Some(root),
        Duration::from_secs(3),
        1024 * 1024,
    )?;
    if !result.status.success() && (result.status.code() != Some(1) || !result.stderr.is_empty()) {
        return Err(std::io::Error::other("lsof listening-port probe failed"));
    }
    Ok(String::from_utf8_lossy(&result.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix('n'))
        .filter_map(|line| line.rsplit(':').next()?.parse().ok())
        .collect())
}

#[cfg(target_os = "linux")]
fn listening_ports(_root: &Path, tree: &[Value]) -> std::io::Result<BTreeSet<u16>> {
    let mut inodes = BTreeSet::new();
    for pid in tree.iter().filter_map(|process| process["pid"].as_u64()) {
        for entry in fs::read_dir(format!("/proc/{pid}/fd"))? {
            let path = entry?.path();
            if let Ok(link) = fs::read_link(path) {
                if let Some(inode) = link
                    .to_str()
                    .and_then(|link| link.strip_prefix("socket:["))
                    .and_then(|inode| inode.strip_suffix(']'))
                {
                    inodes.insert(inode.to_owned());
                }
            }
        }
    }
    let mut ports = BTreeSet::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => continue,
            Err(failure) => return Err(failure),
        };
        for line in text.lines().skip(1) {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            if fields.get(3) == Some(&"0A")
                && fields.get(9).is_some_and(|inode| inodes.contains(*inode))
            {
                if let Some(port) = fields
                    .get(1)
                    .and_then(|address| address.rsplit(':').next())
                    .and_then(|port| u16::from_str_radix(port, 16).ok())
                {
                    ports.insert(port);
                }
            }
        }
    }
    Ok(ports)
}

#[cfg(test)]
mod additional_tests {
    use super::*;
    #[test]
    fn shared_stack_severity_and_permanent_blocker_failures_follow_the_catalogue()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(stack_check(&[], false)["level"], "pass");
        assert_eq!(stack_check(&["synthetic".into()], false)["level"], "fail");
        assert_eq!(stack_check(&["synthetic".into()], true)["level"], "wait");
        let checks = blockers_checks(
            Path::new("/synthetic"),
            &json!([{"argv":"synthetic-command","status":"fail"}]),
            &[json!({"argv":["synthetic-command"]})],
            false,
            true,
        )?;
        assert_eq!(checks[0]["level"], "fail");
        Ok(())
    }
    #[test]
    fn destination_bind_probe_detects_an_owned_disposable_listener() -> std::io::Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        assert!(!port_free(port));
        drop(listener);
        assert!(port_free(port));
        Ok(())
    }
}

fn compose_process(process: &Value) -> bool {
    let args = process["argv"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let program = args
        .first()
        .and_then(|program| Path::new(program).file_name())
        .and_then(|name| name.to_str());
    (program == Some("docker-compose")
        || program == Some("docker") && args.get(1) == Some(&"compose"))
        && args.contains(&"up")
}

#[cfg(test)]
mod compose_tests {
    use super::*;
    #[test]
    fn runtime_prompts_and_project_substrings_cannot_match_shared_stacks() {
        let containers = vec![
            json!({"Config":{"Labels":{"com.docker.compose.project":"synthetic","com.docker.compose.project.working_dir":"/synthetic/stack"}}}),
        ];
        for process in [
            json!({"argv":["synthetic-runtime","--prompt","docker compose -p synthetic up"]}),
            json!({"argv":["docker","compose","-p","synthetic-other","up"]}),
        ] {
            assert!(
                compose_projects(Path::new("/synthetic/workspace"), &[process], &containers)
                    .1
                    .is_empty()
            );
        }
        let process = json!({"argv":["docker","compose","up"],"cwd":"/synthetic/stack"});
        assert_eq!(
            compose_projects(Path::new("/synthetic/workspace"), &[process], &containers).1,
            vec!["synthetic"]
        );
    }
}

#[cfg(test)]
mod requirement_tests {
    use super::*;
    #[test]
    fn installed_framework_commands_must_also_pass_their_configured_check() {
        let source = Source::default();
        let mut facts = json!({"mcp":[],"tools":{"synthetic":{"available":true,"required_ok":false}},"required":["synthetic"],"case_insensitive":false});
        let evaluated = checks(&source, &facts, &BTreeSet::new());
        assert!(
            evaluated
                .iter()
                .any(|check| check["id"] == "dest.tools" && check["level"] == "fail")
        );
        facts["tools"]["synthetic"]["required_ok"] = json!(true);
        assert!(
            checks(&source, &facts, &BTreeSet::new())
                .iter()
                .any(|check| check["id"] == "dest.tools" && check["level"] == "pass")
        );
    }
}

#[cfg(test)]
mod empty_requirement_tests {
    use super::*;

    #[test]
    fn empty_requirements_have_no_missing_subject_warnings() {
        let checks = checks(&Source::default(), &Value::Null, &BTreeSet::new());
        for id in ["session.mcp", "dest.tools", "dest.toolchain", "dest.ports"] {
            assert!(
                checks
                    .iter()
                    .any(|check| check["id"] == id && check["level"] == "pass")
            );
        }
        assert!(checks.iter().all(|check| {
            !check["title"]
                .as_str()
                .is_some_and(|title| title.ends_with(": ") || title.ends_with(": null"))
        }));
    }
}
