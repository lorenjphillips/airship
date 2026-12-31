use super::*;
use crate::host::probe::ProbeInput;

pub fn discovery_request(
    adapter: super::super::ReadAdapter,
    cwd: &std::path::Path,
) -> (Vec<String>, ProbeInput) {
    let (argv, requests) = match adapter {
        super::super::ReadAdapter::Antigravity => return (Vec::new(), ProbeInput::default()),
        super::super::ReadAdapter::Claude => (
            vec![
                "claude",
                "--print",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--no-session-persistence",
                "--settings",
                "{\"disableAllHooks\":true}",
            ],
            vec![
                json!({"type":"control_request","request_id":"commands","request":{"subtype":"initialize","hooks":{}}}),
            ],
        ),
        super::super::ReadAdapter::Codex => (
            vec!["codex", "app-server"],
            vec![
                json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"airship","version":airship_protocol::VERSION}}}),
                json!({"method":"initialized","params":{}}),
                json!({"id":2,"method":"skills/list","params":{"cwds":[cwd]}}),
                json!({"id":3,"method":"config/read","params":{"cwd":cwd,"includeLayers":false}}),
            ],
        ),
    };
    (
        argv.into_iter().map(String::from).collect(),
        ProbeInput {
            reply_ids: requests
                .iter()
                .filter_map(|request| request["id"].as_u64())
                .collect(),
            text: requests
                .into_iter()
                .map(|request| format!("{request}\n"))
                .collect(),
        },
    )
}
fn command_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':'))
}
fn command_row(
    name: &str,
    description: &str,
    hint: &str,
    source: &str,
    group: &str,
    behavior: &str,
    invocation: String,
) -> Value {
    json!({"name":name,"description":description.chars().filter(|ch|!ch.is_control()).take(1024).collect::<String>(),"argument_hint":hint.chars().filter(|ch|!ch.is_control()).take(256).collect::<String>(),"source":source,"group":group,"behavior":behavior,"invocation":invocation})
}
pub fn frontmatter(path: &std::path::Path) -> BTreeMap<String, String> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
    else {
        return BTreeMap::new();
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return BTreeMap::new();
    }
    let mut bytes = Vec::new();
    if file.take(16384).read_to_end(&mut bytes).is_err() {
        return BTreeMap::new();
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return BTreeMap::new();
    };
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return BTreeMap::new();
    }
    let mut result = BTreeMap::new();
    let mut folded = None::<String>;
    for line in lines {
        if line.trim() == "---" {
            return result;
        }
        if line.starts_with(char::is_whitespace)
            && let Some(key) = folded.as_ref()
        {
            let value = result.entry(key.clone()).or_insert_with(String::new);
            if !value.is_empty() {
                value.push(' ');
            }
            value.push_str(line.trim());
            continue;
        }
        folded = None;
        if let Some((key, value)) = line.split_once(':') {
            if ![
                "name",
                "description",
                "argument-hint",
                "argument_hint",
                "user-invocable",
            ]
            .contains(&key.trim())
            {
                continue;
            }
            let key = key.trim().to_owned();
            let value = value
                .trim()
                .trim_matches(|ch| matches!(ch, '\'' | '"'))
                .to_owned();
            if matches!(value.as_str(), ">" | "|" | ">-" | "|-") {
                folded = Some(key.clone());
                result.insert(key, String::new());
            } else {
                result.insert(key, value);
            }
        }
    }
    BTreeMap::new()
}
fn local_commands(
    adapter: super::super::ReadAdapter,
    cwd: &std::path::Path,
    environment: &BTreeMap<String, String>,
) -> BTreeMap<String, (BTreeMap<String, String>, String, String)> {
    let mut result = BTreeMap::new();
    if !matches!(adapter, super::super::ReadAdapter::Claude) {
        return result;
    }
    let started = std::time::Instant::now();
    let mut scanned = 0;
    let mut roots = Vec::new();
    if let Some((root, _)) = native_files(adapter, environment) {
        roots.push((root, "user"));
    }
    let mut ancestors = Vec::new();
    for ancestor in cwd.ancestors().take(64) {
        ancestors.push(ancestor);
        if ancestor.join(".git").exists() {
            break;
        }
    }
    for ancestor in ancestors.into_iter().rev() {
        roots.push((ancestor.join(".claude"), "project"));
    }
    for (root, source) in roots {
        if let Ok(skills) = std::fs::read_dir(root.join("skills")) {
            for skill in skills.take(512).flatten() {
                scanned += 1;
                if scanned > 8192 || started.elapsed().as_millis() >= 500 {
                    return result;
                }
                if !skill.file_type().is_ok_and(|kind| kind.is_dir()) {
                    continue;
                }
                let metadata = frontmatter(&skill.path().join("SKILL.md"));
                let name = metadata
                    .get("name")
                    .cloned()
                    .unwrap_or_else(|| skill.file_name().to_string_lossy().into_owned());
                if command_name(&name)
                    && metadata
                        .get("user-invocable")
                        .is_none_or(|value| value != "false")
                {
                    result.insert(name, (metadata, source.into(), "skill".into()));
                }
            }
        }
        let directory = root.join("commands");
        let mut pending = vec![(directory.clone(), 0)];
        let mut count = 0;
        while let Some((path, depth)) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(path) else {
                continue;
            };
            for entry in entries.take(512).flatten() {
                scanned += 1;
                if scanned > 8192 || started.elapsed().as_millis() >= 500 {
                    return result;
                }
                count += 1;
                if count > 512 {
                    break;
                }
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) && depth < 4 {
                    pending.push((entry.path(), depth + 1));
                    continue;
                }
                if !entry.file_type().is_ok_and(|kind| kind.is_file())
                    || !entry.path().extension().is_some_and(|extension| {
                        extension
                            .to_str()
                            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
                    })
                {
                    continue;
                }
                if let Ok(relative) = entry.path().strip_prefix(&directory) {
                    let name = relative
                        .with_extension("")
                        .components()
                        .map(|part| part.as_os_str().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join(":");
                    if command_name(&name) {
                        result.insert(
                            name,
                            (frontmatter(&entry.path()), source.into(), "custom".into()),
                        );
                    }
                }
            }
            if count > 512 {
                break;
            }
        }
    }
    result
}
pub fn discovery(
    adapter: super::super::ReadAdapter,
    cwd: &std::path::Path,
    environment: &BTreeMap<String, String>,
    output: &[u8],
) -> Result<Value, ErrorRecord> {
    if output.len() > 2 * 1024 * 1024 {
        return Err(crate::config::document::error(
            "timeout",
            "native command metadata exceeded its bound",
        ));
    }
    let messages = output
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .take(4096)
        .collect::<Vec<_>>();
    let mut commands = BTreeMap::<String, Value>::new();
    match adapter {
        super::super::ReadAdapter::Antigravity => {
            return Err(crate::config::document::error(
                "unsupported",
                "Antigravity native command discovery is unavailable",
            ));
        }
        super::super::ReadAdapter::Claude => {
            let local = local_commands(adapter, cwd, environment);
            let native = messages
                .iter()
                .find(|message| {
                    message["type"] == "control_response"
                        && message["response"]["request_id"] == "commands"
                        && message["response"]["subtype"] == "success"
                })
                .and_then(|message| message["response"]["response"]["commands"].as_array())
                .ok_or_else(|| {
                    crate::config::document::error(
                        "timeout",
                        "native command initialization failed",
                    )
                })?;
            for entry in native.iter().take(4096) {
                let Some(name) = entry["name"].as_str().filter(|name| command_name(name)) else {
                    continue;
                };
                let builtin = entry["builtin"] == true;
                if commands
                    .get(name)
                    .is_some_and(|saved| saved["source"] == "built-in")
                    && !builtin
                {
                    continue;
                }
                let annotation = local.get(name);
                let metadata = annotation.map(|(metadata, _, _)| metadata);
                let source = if builtin {
                    "built-in"
                } else if entry.get("plugin").is_some() {
                    "plugin"
                } else if let Some((_, source, _)) = annotation {
                    source
                } else {
                    "prompt"
                };
                let group = if builtin {
                    "builtin"
                } else {
                    annotation
                        .map(|(_, _, group)| group.as_str())
                        .unwrap_or("custom")
                };
                let description = entry["description"]
                    .as_str()
                    .or_else(|| {
                        metadata
                            .and_then(|metadata| metadata.get("description").map(String::as_str))
                    })
                    .unwrap_or_default();
                let hint = entry["argumentHint"]
                    .as_str()
                    .or_else(|| {
                        metadata.and_then(|metadata| {
                            metadata
                                .get("argument-hint")
                                .or_else(|| metadata.get("argument_hint"))
                                .map(String::as_str)
                        })
                    })
                    .unwrap_or_default();
                let behavior = if builtin && name != "compact" {
                    "terminal"
                } else {
                    "send"
                };
                commands.insert(
                    name.into(),
                    command_row(
                        name,
                        description,
                        hint,
                        source,
                        group,
                        behavior,
                        format!("/{name}"),
                    ),
                );
            }
            for (name, description) in [
                ("compact", "Compact the conversation"),
                ("model", "Choose a model"),
                ("status", "Show runtime status"),
                ("help", "Show native commands"),
            ] {
                commands.entry(name.into()).or_insert_with(|| {
                    command_row(
                        name,
                        description,
                        "",
                        "built-in",
                        "builtin",
                        if name == "compact" {
                            "send"
                        } else {
                            "terminal"
                        },
                        format!("/{name}"),
                    )
                });
            }
        }
        super::super::ReadAdapter::Codex => {
            let response = |id: u64, method: &str| {
                let frame = messages
                    .iter()
                    .find(|message| message.get("method").is_none() && message["id"] == id);
                if frame.is_some_and(|message| message.get("error").is_some()) {
                    return Err(crate::config::document::error(
                        "timeout",
                        format!("native runtime rejected {method}"),
                    ));
                }
                frame
                    .and_then(|message| message.get("result"))
                    .ok_or_else(|| {
                        crate::config::document::error(
                            "timeout",
                            format!("native discovery ended without a {method} response"),
                        )
                    })
            };
            let initialized = response(1, "initialize")?;
            let skills = response(2, "skills/list")?["data"]
                .as_array()
                .ok_or_else(|| {
                    crate::config::document::error("timeout", "invalid native skills/list response")
                })?;
            let config = response(3, "config/read")?.get("config").ok_or_else(|| {
                crate::config::document::error("timeout", "invalid native config/read response")
            })?;
            for (name, description) in [
                ("help", "Show native commands"),
                ("model", "Choose a model"),
                ("permissions", "Choose permission settings"),
                ("status", "Show runtime status"),
                ("compact", "Compact the conversation"),
                ("new", "Start a new conversation"),
                ("resume", "Choose a saved conversation"),
                ("review", "Review changes"),
                ("diff", "Show changes"),
                ("quit", "Exit the runtime"),
                ("skills", "Show available skills"),
                ("plugins", "Manage runtime plugins"),
                ("goal", "Manage the current goal"),
            ] {
                if name == "plugins" && config["features"]["plugins"] == false
                    || name == "goal" && config["features"]["goals"] == false
                {
                    continue;
                }
                commands.insert(
                    name.into(),
                    command_row(
                        name,
                        description,
                        "",
                        "built-in",
                        "builtin",
                        if matches!(name, "review" | "compact") {
                            "send"
                        } else {
                            "terminal"
                        },
                        format!("/{name}"),
                    ),
                );
            }
            for group in skills {
                if group["cwd"]
                    .as_str()
                    .is_some_and(|path| std::path::Path::new(path) != cwd)
                {
                    continue;
                }
                if group["errors"]
                    .as_array()
                    .is_some_and(|errors| !errors.is_empty())
                {
                    return Err(crate::config::document::error(
                        "timeout",
                        "native skill metadata reported errors",
                    ));
                }
                for skill in group["skills"].as_array().into_iter().flatten().take(4096) {
                    let Some(name) = skill["name"].as_str().filter(|name| command_name(name))
                    else {
                        continue;
                    };
                    if skill["enabled"] == false || commands.contains_key(name) {
                        continue;
                    }
                    let source = if skill.get("pluginId").is_some() {
                        "plugin"
                    } else {
                        match skill["scope"].as_str() {
                            Some("repo" | "project") => "project",
                            Some("system" | "admin") => "built-in",
                            _ => "user",
                        }
                    };
                    let metadata = skill["path"]
                        .as_str()
                        .map(|path| frontmatter(std::path::Path::new(path)))
                        .unwrap_or_default();
                    let hint = metadata
                        .get("argument-hint")
                        .or_else(|| metadata.get("argument_hint"))
                        .map(String::as_str)
                        .unwrap_or_default();
                    commands.insert(
                        name.into(),
                        command_row(
                            name,
                            skill["description"].as_str().unwrap_or_default(),
                            hint,
                            source,
                            "skill",
                            "send",
                            format!("${name}"),
                        ),
                    );
                }
            }
            let legacy = initialized["userAgent"]
                .as_str()
                .and_then(|agent| agent.split('/').nth(1))
                .and_then(|version| version.strip_prefix("0."))
                .and_then(|version| version.split_once('.').map(|(minor, _)| minor))
                .and_then(|minor| minor.parse::<u64>().ok())
                .is_some_and(|minor| minor < 160);
            if legacy
                && let Some((root, _)) = native_files(adapter, environment)
                && let Ok(entries) = std::fs::read_dir(root.join("prompts"))
            {
                for entry in entries.take(512).flatten() {
                    if !entry.file_type().is_ok_and(|kind| kind.is_file())
                        || !entry.path().extension().is_some_and(|extension| {
                            extension
                                .to_str()
                                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
                        })
                    {
                        continue;
                    }
                    let name = format!(
                        "prompts:{}",
                        entry
                            .path()
                            .file_stem()
                            .unwrap_or_default()
                            .to_string_lossy()
                    );
                    if !command_name(&name) {
                        continue;
                    }
                    let metadata = frontmatter(&entry.path());
                    commands.insert(
                        name.clone(),
                        command_row(
                            &name,
                            metadata
                                .get("description")
                                .map(String::as_str)
                                .unwrap_or_default(),
                            metadata
                                .get("argument-hint")
                                .or_else(|| metadata.get("argument_hint"))
                                .map(String::as_str)
                                .unwrap_or_default(),
                            "prompt",
                            "custom",
                            "send",
                            format!("/{name}"),
                        ),
                    );
                }
            }
        }
    }
    for row in commands.values_mut() {
        if let Some(invocation) = row["invocation"].as_str()
            && adapter.input_control(invocation).is_err()
        {
            row["behavior"] = json!("unsupported");
            row["description"] = json!("Open Terminal and enter this session command manually.");
        }
    }
    Ok(
        json!({"commands":commands.into_values().collect::<Vec<_>>(),"mid_message":false,"discovery":"native metadata"}),
    )
}
