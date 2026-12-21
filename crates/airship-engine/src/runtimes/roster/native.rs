use super::*;

pub fn native_argv(adapter: super::super::ReadAdapter, kind: &str) -> Vec<String> {
    if matches!(adapter, super::super::ReadAdapter::Antigravity) {
        return match kind {
            "version" | "status" | "help" => vec!["agy".into(), "--help".into()],
            "update" => vec!["agy".into(), "update".into()],
            _ => Vec::new(),
        };
    }
    if kind == "roster" && matches!(adapter, super::super::ReadAdapter::Claude) {
        let (mut argv, _) = discovery_request(adapter, std::path::Path::new("/"));
        argv.push("--strict-mcp-config".into());
        return argv;
    }
    let name = match adapter {
        super::super::ReadAdapter::Antigravity => "agy",
        super::super::ReadAdapter::Claude => "claude",
        super::super::ReadAdapter::Codex => "codex",
    };
    let args: &[&str] = match kind {
        "version" => &["--version"],
        "help" => &["--help"],
        "login-help" => &["login", "--help"],
        "roster" => &["debug", "models"],
        "update" => &["update"],
        "status" => super::super::signin::status_args(adapter),
        _ => return Vec::new(),
    };
    std::iter::once(name)
        .chain(args.iter().copied())
        .map(String::from)
        .collect()
}
pub fn roster_input(adapter: super::super::ReadAdapter) -> Option<String> {
    matches!(adapter, super::super::ReadAdapter::Claude)
        .then(|| discovery_request(adapter, std::path::Path::new("/")).1)
}
pub fn native_roster(adapter: super::super::ReadAdapter, output: &[u8]) -> Option<Value> {
    match adapter {
        super::super::ReadAdapter::Antigravity => None,
        super::super::ReadAdapter::Claude => super::super::claude::roster::parse(output),
        super::super::ReadAdapter::Codex => serde_json::from_slice(output).ok(),
    }
}
pub fn native_version(stdout: &[u8], stderr: &[u8]) -> Option<String> {
    if stdout.len() + stderr.len() > 65536 {
        return None;
    }
    let output = std::str::from_utf8(if stdout.is_empty() { stderr } else { stdout }).ok()?;
    output
        .split_whitespace()
        .find(|word| {
            word.len() <= 64
                && word.split('.').count() >= 2
                && word
                    .chars()
                    .all(|ch| ch.is_ascii_digit() || matches!(ch,'.'|'-'|'+'| 'a'..='z'|'A'..='Z'))
                && word.starts_with(|ch: char| ch.is_ascii_digit())
        })
        .map(String::from)
}
pub fn tool_row(
    adapter: super::super::ReadAdapter,
    name: &str,
    installed: bool,
    version: Option<&str>,
    logged_in: Option<bool>,
) -> Value {
    let (min_version, hooks, session_id, refresh, exec) = match adapter {
        super::super::ReadAdapter::Antigravity => ("0", false, false, "unsupported", true),
        super::super::ReadAdapter::Claude => ("0", true, true, "handoff", true),
        super::super::ReadAdapter::Codex => ("0", false, false, "compact", true),
    };
    let remedy = match adapter {
        super::super::ReadAdapter::Antigravity => {
            "airship accounts sign-in antigravity:default".to_owned()
        }
        _ => format!("airship runtimes sign-in {name}"),
    };
    json!({"name":name,"installed":installed,"version":version,"min_version":min_version,"logged_in":logged_in,"remedy":if logged_in==Some(true){Value::Null}else{json!(remedy)},"caps":{"hooks":hooks,"session_id_at_launch":session_id,"refresh_mode":refresh,"exec_mode":exec},"permission_modes":["ask","auto","unattended"]})
}

pub fn parse_help_models(help: &[u8]) -> Vec<String> {
    let Ok(help) = std::str::from_utf8(help) else {
        return Vec::new();
    };
    if help.len() > 65536 {
        return Vec::new();
    }
    let mut models = Vec::new();
    let mut described = false;
    for line in help.lines() {
        if line.trim_start().starts_with('-') {
            described = line.contains("--model");
        }
        if !described && !line.contains("--model") {
            continue;
        }
        let mut quoted = false;
        let mut word = String::new();
        for ch in line.chars() {
            if matches!(ch, '\'' | '"' | '`') {
                if quoted && !word.is_empty() && word.len() <= 256 {
                    models.push(std::mem::take(&mut word));
                }
                quoted = !quoted;
            } else if quoted {
                word.push(ch);
            }
        }
    }
    models.sort();
    models.dedup();
    models
}
pub fn native_files(
    adapter: super::super::ReadAdapter,
    environment: &BTreeMap<String, String>,
) -> Option<(std::path::PathBuf, Vec<&'static str>)> {
    let home = std::path::PathBuf::from(environment.get("HOME")?);
    let (root, files) = match adapter {
        super::super::ReadAdapter::Antigravity => return None,
        super::super::ReadAdapter::Claude => (
            environment
                .get("CLAUDE_CONFIG_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| home.join(".claude")),
            vec!["settings.json"],
        ),
        super::super::ReadAdapter::Codex => (
            environment
                .get("CODEX_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| home.join(".codex")),
            vec!["models_cache.json", "config.toml"],
        ),
    };
    root.is_absolute().then_some((root, files))
}
pub fn read_native_file(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("invalid runtime metadata file"));
    }
    let mut bytes = Vec::new();
    file.take(2 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 2 * 1024 * 1024 {
        return Err(std::io::Error::other("runtime metadata exceeds limit"));
    }
    Ok(bytes)
}
pub fn toml_model(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            break;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "model" {
            continue;
        }
        let value = value.trim();
        if value.starts_with('"') {
            let mut values = serde_json::Deserializer::from_str(value).into_iter::<String>();
            return values.next()?.ok().filter(|value| {
                !value.is_empty() && value.len() <= 1024 && !value.chars().any(char::is_control)
            });
        }
        return value
            .strip_prefix('\'')?
            .split_once('\'')
            .map(|(value, _)| value.to_owned())
            .filter(|value| !value.is_empty() && value.len() <= 1024);
    }
    None
}

pub fn help_metadata(help: &[u8]) -> Value {
    let help = std::str::from_utf8(help).unwrap_or_default();
    let mut described = help
        .lines()
        .skip_while(|line| !line.contains("--effort"))
        .take(4);
    let mut efforts = Vec::new();
    if let Some(first) = described.next() {
        let continued = described.take_while(|line| !line.trim_start().starts_with('-'));
        for line in std::iter::once(first).chain(continued) {
            efforts.extend(
                line.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-')
                    .filter(|word| {
                        matches!(
                            *word,
                            "low" | "medium" | "high" | "max" | "xhigh" | "minimal" | "none"
                        )
                    })
                    .map(String::from),
            );
        }
    }
    json!({"models":parse_help_models(help.as_bytes()),"efforts":efforts,"auto":help.contains("approve-for-me")||help.contains("permission-prompts")||help.contains("--mode") && help.contains("accept-edits, auto, plan")})
}
pub fn load_native(
    adapter: super::super::ReadAdapter,
    environment: &BTreeMap<String, String>,
    help: &Value,
    native: Option<&Value>,
) -> Result<Roster, ErrorRecord> {
    let started = std::time::Instant::now();
    let files = native_files(adapter, environment);
    let read = |name: &str| {
        files
            .as_ref()
            .and_then(|(root, _)| read_native_file(&root.join(name)).ok())
    };
    match adapter {
        super::super::ReadAdapter::Antigravity => Ok(Roster::default()),
        super::super::ReadAdapter::Codex => {
            let default = read("config.toml").and_then(|bytes| toml_model(&bytes));
            let fallback = read("models_cache.json")
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
            match native.or(fallback.as_ref()) {
                Some(value) => Roster::codex(value, default.as_deref()),
                None => Ok(Roster {
                    models: Vec::new(),
                    default_model: default,
                }),
            }
        }
        super::super::ReadAdapter::Claude => {
            use super::super::claude::roster as claude;
            let mut roster = Roster {
                models: claude::offered(native),
                default_model: None,
            };
            let offered = !roster.models.is_empty();
            let efforts: Vec<String> = help["efforts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            let mut add = |id: &str, source: &str| {
                if let Some(model) = roster.models.iter_mut().find(|model| model.id == id) {
                    if !model.sources.iter().any(|saved| saved == source) {
                        model.sources.push(source.into());
                    }
                } else if let Some(mut model) = claude::model(id, source, efforts.clone()) {
                    model.hidden = offered && source == "observed";
                    roster.models.push(model);
                }
            };
            for id in help["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|_| !offered)
            {
                add(id, "alias");
            }
            let settings = read("settings.json")
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .unwrap_or(Value::Null);
            for id in settings["modelSettings"]
                .as_object()
                .into_iter()
                .flat_map(|values| values.keys())
            {
                add(id, "settings");
            }
            if let Some(id) = settings["model"].as_str() {
                add(id, "settings");
            }
            if let Some(id) = environment.get("ANTHROPIC_MODEL") {
                add(id, "settings");
            }
            if let Some((root, _)) = &files {
                let mut transcripts = Vec::new();
                let mut scanned = 0;
                if let Ok(projects) = std::fs::read_dir(root.join("projects")) {
                    'projects: for project in projects.take(4096).flatten() {
                        if started.elapsed().as_millis() >= 500 {
                            break;
                        }
                        if !project
                            .file_type()
                            .is_ok_and(|kind| kind.is_dir() && !kind.is_symlink())
                        {
                            continue;
                        }
                        if let Ok(entries) = std::fs::read_dir(project.path()) {
                            for entry in entries.take(4096).flatten() {
                                scanned += 1;
                                if scanned > 8192 || started.elapsed().as_millis() >= 500 {
                                    break 'projects;
                                }
                                if entry
                                    .path()
                                    .extension()
                                    .is_some_and(|extension| extension == "jsonl")
                                    && entry.file_type().is_ok_and(|kind| kind.is_file())
                                    && let Ok(metadata) = entry.metadata()
                                {
                                    transcripts.push((metadata.modified().ok(), entry.path()));
                                }
                            }
                        }
                        if transcripts.len() > 4096 {
                            break;
                        }
                    }
                }
                transcripts.sort_by_key(|entry| std::cmp::Reverse(entry.0));
                for (_, path) in transcripts.into_iter().take(20) {
                    if started.elapsed().as_millis() >= 500 {
                        break;
                    }
                    if let Ok(bytes) = read_native_tail(&path) {
                        for line in bytes.split(|byte| *byte == b'\n') {
                            if let Ok(value) = serde_json::from_slice::<Value>(line)
                                && let Some(id) = value["message"]["model"].as_str()
                            {
                                add(id, "observed");
                            }
                        }
                    }
                }
            }
            drop(add);
            roster.default_model = environment
                .get("ANTHROPIC_MODEL")
                .cloned()
                .or_else(|| settings["model"].as_str().map(String::from));
            roster
                .models
                .sort_by(|left, right| (left.priority, &left.id).cmp(&(right.priority, &right.id)));
            Ok(roster)
        }
    }
}
fn read_native_tail(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::other("invalid runtime transcript"));
    }
    file.seek(SeekFrom::Start(metadata.len().saturating_sub(1024 * 1024)))?;
    let mut bytes = Vec::new();
    file.take(1024 * 1024).read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn has_login_help(adapter: super::super::ReadAdapter) -> bool {
    matches!(adapter, super::super::ReadAdapter::Codex)
}

pub fn permission_flags() -> Value {
    let adapter = super::super::claude::Claude {
        capabilities: Default::default(),
        efforts: Vec::new(),
        effort_source: super::super::claude::EffortSource::Explicit,
        hook_command: Vec::new(),
        statusline_settings: Value::Null,
    };
    let other = super::super::codex::Codex::default();
    let mut flags = json!({});
    for mode in ["ask", "auto", "unattended"] {
        flags["antigravity"][mode] = super::super::antigravity::Antigravity
            .permission_argv(mode)
            .map(|v| json!(v))
            .unwrap_or(Value::Null);
        flags["claude"][mode] = adapter
            .permission_argv(mode, false)
            .map(|v| json!(v))
            .unwrap_or(Value::Null);
        flags["codex"][mode] = other
            .permission_argv(mode, "tui")
            .map(|v| json!(v))
            .unwrap_or(Value::Null);
    }
    flags
}
