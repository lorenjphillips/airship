use crate::config::models::{Overrides, Request, RosterModel, RuntimePolicy};
use airship_protocol::public::ErrorRecord;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct Model {
    pub id: String,
    pub label: String,
    pub window: Option<u64>,
    pub max_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_source: Option<String>,
    pub compact_pct: Option<f64>,
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
    pub hidden: bool,
    pub priority: i64,
    pub sources: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Roster {
    pub models: Vec<Model>,
    pub default_model: Option<String>,
}

impl Roster {
    pub fn codex(value: &Value, configured_default: Option<&str>) -> Result<Self, ErrorRecord> {
        let entries = value
            .as_array()
            .or_else(|| value["models"].as_array())
            .ok_or_else(|| {
                crate::config::document::error("invalid_value", "invalid native model roster")
            })?;
        if entries.len() > 4096 {
            return Err(crate::config::document::error(
                "invalid_value",
                "native model roster exceeds limit",
            ));
        }
        let mut models = BTreeMap::new();
        for entry in entries {
            let Some(id) = entry["slug"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 1024)
            else {
                continue;
            };
            let efforts = entry["supported_reasoning_levels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|level| level["effort"].as_str())
                .map(String::from)
                .collect();
            let window = entry["context_window"]
                .as_u64()
                .filter(|window| *window > 0);
            models.insert(
                id.to_owned(),
                Model {
                    id: id.into(),
                    label: entry["display_name"].as_str().unwrap_or(id).into(),
                    window,
                    max_window: entry["max_context_window"]
                        .as_u64()
                        .filter(|window| *window > 0)
                        .or(window),
                    window_source: Some("roster".into()),
                    compact_pct: entry["effective_context_window_percent"]
                        .as_f64()
                        .filter(|percent| {
                            percent.is_finite() && *percent > 0.0 && *percent <= 100.0
                        })
                        .map(|percent| percent / 100.0),
                    efforts,
                    default_effort: entry["default_reasoning_level"].as_str().map(String::from),
                    hidden: entry["visibility"].as_str() != Some("list"),
                    priority: entry["priority"].as_i64().unwrap_or(i64::MAX),
                    sources: vec!["roster".into()],
                },
            );
        }
        let mut models: Vec<_> = models.into_values().collect();
        models.sort_by(|left, right| (left.priority, &left.id).cmp(&(right.priority, &right.id)));
        let default_model = configured_default.map(String::from).or_else(|| {
            models
                .iter()
                .find(|model| !model.hidden)
                .map(|model| model.id.clone())
        });
        Ok(Self {
            models,
            default_model,
        })
    }

    pub fn include_configured(&mut self, id: &str, window: Option<u64>) {
        let window = window.filter(|window| *window > 0);
        if let Some(model) = self.models.iter_mut().find(|model| model.id == id) {
            if !model.sources.iter().any(|source| source == "config") {
                model.sources.push("config".into());
            }
            if let Some(window) = window.filter(|window| *window > 0) {
                model.window = Some(window);
                model.window_source = Some("config".into());
            }
            return;
        }
        self.models.push(Model {
            id: id.into(),
            label: id.into(),
            window,
            max_window: None,
            window_source: window.map(|_| "config".into()),
            compact_pct: None,
            efforts: Vec::new(),
            default_effort: None,
            hidden: false,
            priority: i64::MAX,
            sources: vec!["config".into()],
        });
    }
}

pub fn visible(runtime: &str, test: bool) -> bool {
    runtime != "stub" || test
}

pub fn defaults_row(
    config: &Value,
    host: &str,
    runtime: &str,
    role: &str,
    adapter: super::ReadAdapter,
    roster: &Roster,
) -> Result<Value, ErrorRecord> {
    let models: Vec<_> = roster
        .models
        .iter()
        .map(|model| RosterModel {
            id: model.id.clone(),
            window: model.window,
            efforts: model.efforts.clone(),
        })
        .collect();
    let field = |name: &str| {
        [
            &config["hosts"][host]["models"][runtime][role][name],
            &config["models"][runtime][role][name],
            &config["hosts"][host]["models"][runtime]["default"][name],
            &config["models"][runtime]["default"][name],
        ]
        .into_iter()
        .find_map(|value| value.as_str())
    };
    let provider = field("provider");
    let overrides = Overrides {
        model: if field("model").is_none() && provider.is_none() {
            roster.default_model.clone()
        } else {
            None
        },
        ..Overrides::default()
    };
    let selected = field("model").or(roster.default_model.as_deref());
    let (window, source, percent) = match adapter {
        super::ReadAdapter::Claude if provider.is_none() => {
            let window = super::claude::usage::context_window(selected, None);
            (
                Some(window),
                if selected.is_some_and(|id| id.ends_with("[1m]")) {
                    "id"
                } else {
                    "assumed"
                },
                Some(70.0),
            )
        }
        _ => (None, "unknown", None),
    };
    let efforts: Vec<_> = field("effort").into_iter().map(String::from).collect();
    let mut provider_config;
    let effective_config = if provider.is_some() {
        provider_config = config.clone();
        if let Some(record) = provider_config["models"][runtime].as_object_mut() {
            record.remove("windows");
        }
        if let Some(record) = provider_config["hosts"][host]["models"][runtime].as_object_mut() {
            record.remove("windows");
        }
        &provider_config
    } else {
        config
    };
    let resolved = Request {
        config: effective_config,
        host,
        runtime,
        role,
        tier: None,
        framework_tier: None,
        overrides: &overrides,
        saved: None,
        moving: false,
        policy: RuntimePolicy {
            efforts: &efforts,
            default_percent: percent,
            window,
            window_source: source,
            ceiling: None,
            roster: if provider.is_none() { &models } else { &[] },
        },
    }
    .resolve()?;
    let model = resolved.saved.model.as_deref().or_else(|| {
        provider
            .is_none()
            .then_some(roster.default_model.as_deref())
            .flatten()
    });
    let model_source = if resolved.saved.model.is_some() && overrides.model.is_none() {
        resolved.saved.model_source.as_str()
    } else {
        "runtime default"
    };
    let effort_source = if resolved.saved.effort.is_some() {
        resolved.saved.effort_source.as_str()
    } else {
        "none"
    };
    Ok(json!({
        "model": model, "effort": resolved.saved.effort, "provider": provider,
        "ctx_window": resolved.window, "ctx_limit": resolved.context_limit,
        "window_source": resolved.window_source,
        "sources": {"model": model_source, "effort": effort_source,
            "ctx_limit": resolved.saved.context_source.as_deref().unwrap_or("runtime default")}
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_priority_visibility_and_configured_unknown() -> Result<(), ErrorRecord> {
        let mut roster = Roster::codex(
            &json!({"models":[
                {"slug":"synthetic-hidden","priority":0,"visibility":"hidden"},
                {"slug":"synthetic-b","priority":2,"visibility":"list","context_window":100000},
                {"slug":"synthetic-a","priority":1,"visibility":"list","context_window":200000,
                 "effective_context_window_percent":90,"supported_reasoning_levels":[{"effort":"high"}]}
            ]}),
            None,
        )?;
        assert_eq!(roster.default_model.as_deref(), Some("synthetic-a"));
        assert_eq!(roster.models[1].compact_pct, Some(0.9));
        roster.include_configured("synthetic-unlisted", Some(300000));
        assert_eq!(
            roster.models.last().map(|model| model.id.as_str()),
            Some("synthetic-unlisted")
        );
        assert_eq!(roster.default_model.as_deref(), Some("synthetic-a"));
        let configured = Roster::codex(&json!([]), Some("synthetic-unlisted"))?;
        assert_eq!(
            configured.default_model.as_deref(),
            Some("synthetic-unlisted")
        );
        assert!(Roster::codex(&json!({}), None).is_err());
        Ok(())
    }

    #[test]
    fn defaults_preserve_overlay_and_context_sources() -> Result<(), ErrorRecord> {
        let config = json!({"models":{"synthetic":{"default":{"model":"synthetic-base","effort":"high"}}},
            "hosts":{"box-a":{"models":{"synthetic":{"lane":{"model":"synthetic-host"}}}}},
            "context":{"synthetic":{"limit_pct":60}}});
        let row = defaults_row(
            &config,
            "box-a",
            "synthetic",
            "lane",
            super::super::ReadAdapter::Claude,
            &Roster::default(),
        )?;
        assert_eq!(row["model"], "synthetic-host");
        assert_eq!(row["effort"], "high");
        assert_eq!(row["ctx_limit"], 120000);
        assert_eq!(
            row["sources"]["model"],
            "config:hosts.box-a.models.synthetic.lane"
        );
        assert_eq!(row["sources"]["ctx_limit"], "derived:60%");
        Ok(())
    }

    #[test]
    fn native_default_window_and_unknown_configured_model() -> Result<(), ErrorRecord> {
        let roster = Roster::codex(
            &json!([{
                "slug":"synthetic-native", "context_window":400000, "visibility":"list"
            }]),
            None,
        )?;
        let row = defaults_row(
            &json!({}),
            "box-a",
            "synthetic",
            "default",
            super::super::ReadAdapter::Codex,
            &roster,
        )?;
        assert_eq!(row["model"], "synthetic-native");
        assert_eq!(row["ctx_window"], 400000);
        assert_eq!(row["sources"]["model"], "runtime default");
        let row = defaults_row(
            &json!({"models":{"synthetic":{"default":{"model":"synthetic-unknown"}}}}),
            "box-a",
            "synthetic",
            "default",
            super::super::ReadAdapter::Codex,
            &roster,
        )?;
        assert_eq!(row["model"], "synthetic-unknown");
        assert!(row["ctx_window"].is_null());
        Ok(())
    }

    #[test]
    fn custom_provider_does_not_borrow_native_roster_window() -> Result<(), ErrorRecord> {
        let config = json!({"models":{"synthetic":{"default":{"model":"synthetic-model","provider":"endpoint-a"},"windows":{"synthetic-model":500000}}}});
        let roster = Roster::codex(
            &json!([{"slug":"synthetic-model","context_window":200000,"visibility":"list"}]),
            None,
        )?;
        let row = defaults_row(
            &config,
            "box-a",
            "synthetic",
            "default",
            super::super::ReadAdapter::Codex,
            &roster,
        )?;
        assert!(row["ctx_window"].is_null());
        assert_eq!(row["provider"], "endpoint-a");
        Ok(())
    }
}

pub(crate) const CACHE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS runtime_command_cache(key TEXT PRIMARY KEY,version TEXT NOT NULL,data TEXT NOT NULL,updated_at INTEGER NOT NULL);";
pub enum CacheRequest {
    Get {
        key: String,
        version: Option<String>,
        max_age: u64,
    },
    Put {
        key: String,
        version: String,
        data: Value,
    },
}
pub(crate) fn cache_bytes(request: &CacheRequest) -> crate::storage::Result<usize> {
    let (key, bytes) = match request {
        CacheRequest::Get { key, version, .. } => (key, version.as_ref().map_or(0, String::len)),
        CacheRequest::Put { key, version, data } => {
            (key, version.len() + serde_json::to_vec(data)?.len())
        }
    };
    if key.len() > 1024 || bytes > 2 * 1024 * 1024 {
        return Err(crate::storage::Error::InvalidRequest("runtime_cache"));
    }
    Ok(key.len() + bytes)
}
pub(crate) fn cache(
    connection: &rusqlite::Connection,
    request: CacheRequest,
    now: u64,
) -> crate::storage::Result<Option<Value>> {
    use rusqlite::{OptionalExtension, params};
    cache_bytes(&request)?;
    match request {
        CacheRequest::Get {
            key,
            version,
            max_age,
        } => {
            let value: Option<(String, String, u64)> = connection
                .query_row(
                    "SELECT version,data,updated_at FROM runtime_command_cache WHERE key=?1",
                    [key],
                    |row| Ok((row.get(0)?, row.get(1)?, crate::storage::unsigned(row, 2)?)),
                )
                .optional()?;
            value
                .filter(|(saved, _, at)| {
                    version.as_ref().is_none_or(|version| version == saved)
                        && now >= *at
                        && now - *at <= max_age.min(600)
                })
                .map(|(_, value, _)| serde_json::from_str(&value).map_err(Into::into))
                .transpose()
                .map(|value: Option<Value>| value.filter(|value| !value.is_null()))
        }
        CacheRequest::Put { key, version, data } => {
            let count: u64 =
                connection.query_row("SELECT count(*) FROM runtime_command_cache", [], |row| {
                    crate::storage::unsigned(row, 0)
                })?;
            if count >= 4096 {
                connection.execute("DELETE FROM runtime_command_cache WHERE key=(SELECT key FROM runtime_command_cache ORDER BY updated_at,key LIMIT 1)",[])?;
            }
            connection.execute("INSERT INTO runtime_command_cache VALUES(?1,?2,?3,?4) ON CONFLICT(key) DO UPDATE SET version=excluded.version,data=excluded.data,updated_at=excluded.updated_at",params![key,version,data.to_string(),crate::storage::db(now)?])?;
            Ok(None)
        }
    }
}

pub fn native_argv(adapter: super::ReadAdapter, kind: &str) -> Vec<String> {
    let name = match adapter {
        super::ReadAdapter::Claude => "claude",
        super::ReadAdapter::Codex => "codex",
    };
    let args: &[&str] = match kind {
        "version" => &["--version"],
        "help" => &["--help"],
        "login-help" => &["login", "--help"],
        "roster" => &["debug", "models"],
        "status" => super::signin::status_args(adapter),
        _ => return Vec::new(),
    };
    std::iter::once(name)
        .chain(args.iter().copied())
        .map(String::from)
        .collect()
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
    adapter: super::ReadAdapter,
    name: &str,
    installed: bool,
    version: Option<&str>,
    logged_in: Option<bool>,
) -> Value {
    let (min_version, hooks, session_id, refresh, exec) = match adapter {
        super::ReadAdapter::Claude => ("0", true, true, "handoff", true),
        super::ReadAdapter::Codex => ("0", false, false, "compact", true),
    };
    json!({"name":name,"installed":installed,"version":version,"min_version":min_version,"logged_in":logged_in,"remedy":if logged_in==Some(true){Value::Null}else{json!(format!("airship runtimes sign-in {name}"))},"caps":{"hooks":hooks,"session_id_at_launch":session_id,"refresh_mode":refresh,"exec_mode":exec},"permission_modes":["ask","auto","unattended"]})
}

pub fn parse_help_models(help: &[u8]) -> Vec<String> {
    let Ok(help) = std::str::from_utf8(help) else {
        return Vec::new();
    };
    if help.len() > 65536 {
        return Vec::new();
    }
    let mut models = Vec::new();
    for line in help.lines().filter(|line| line.contains("--model")) {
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
    adapter: super::ReadAdapter,
    environment: &BTreeMap<String, String>,
) -> Option<(std::path::PathBuf, Vec<&'static str>)> {
    let home = std::path::PathBuf::from(environment.get("HOME")?);
    let (root, files) = match adapter {
        super::ReadAdapter::Claude => (
            environment
                .get("CLAUDE_CONFIG_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| home.join(".claude")),
            vec!["settings.json"],
        ),
        super::ReadAdapter::Codex => (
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
    let efforts = help
        .lines()
        .find(|line| line.contains("--effort"))
        .map(|line| {
            line.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-')
                .filter(|word| {
                    matches!(
                        *word,
                        "low" | "medium" | "high" | "max" | "xhigh" | "minimal" | "none"
                    )
                })
                .map(String::from)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json!({"models":parse_help_models(help.as_bytes()),"efforts":efforts,"auto":help.contains("approve-for-me")||help.contains("permission-prompts")})
}
pub fn load_native(
    adapter: super::ReadAdapter,
    environment: &BTreeMap<String, String>,
    help: &Value,
    native: Option<&Value>,
) -> Result<Roster, ErrorRecord> {
    let files = native_files(adapter, environment);
    let read = |name: &str| {
        files
            .as_ref()
            .and_then(|(root, _)| read_native_file(&root.join(name)).ok())
    };
    match adapter {
        super::ReadAdapter::Codex => {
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
        super::ReadAdapter::Claude => {
            let mut roster = Roster::default();
            let mut add = |id: &str, source: &str| {
                if id.is_empty() || id.len() > 1024 || id.chars().any(char::is_control) {
                    return;
                }
                if let Some(model) = roster.models.iter_mut().find(|model| model.id == id) {
                    if !model.sources.iter().any(|saved| saved == source) {
                        model.sources.push(source.into());
                    }
                } else {
                    let window = super::claude::usage::context_window(Some(id), None);
                    roster.models.push(Model {
                        id: id.into(),
                        label: id.into(),
                        window: Some(window),
                        max_window: Some(window),
                        window_source: Some(
                            if id.ends_with("[1m]") {
                                "id"
                            } else {
                                "assumed"
                            }
                            .into(),
                        ),
                        compact_pct: None,
                        efforts: help["efforts"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect(),
                        default_effort: None,
                        hidden: false,
                        priority: i64::MAX,
                        sources: vec![source.into()],
                    });
                }
            };
            for id in help["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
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
                if let Ok(projects) = std::fs::read_dir(root.join("projects")) {
                    for project in projects.take(4096).flatten() {
                        if !project
                            .file_type()
                            .is_ok_and(|kind| kind.is_dir() && !kind.is_symlink())
                        {
                            continue;
                        }
                        if let Ok(entries) = std::fs::read_dir(project.path()) {
                            for entry in entries.take(4096).flatten() {
                                if entry
                                    .path()
                                    .extension()
                                    .is_some_and(|extension| extension == "jsonl")
                                    && entry.file_type().is_ok_and(|kind| kind.is_file())
                                {
                                    if let Ok(metadata) = entry.metadata() {
                                        transcripts.push((metadata.modified().ok(), entry.path()));
                                    }
                                }
                            }
                        }
                        if transcripts.len() > 4096 {
                            break;
                        }
                    }
                }
                transcripts.sort_by(|left, right| right.0.cmp(&left.0));
                for (_, path) in transcripts.into_iter().take(20) {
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
            roster.models.sort_by(|left, right| left.id.cmp(&right.id));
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

pub fn has_native_roster(adapter: super::ReadAdapter) -> bool {
    matches!(adapter, super::ReadAdapter::Codex)
}

#[cfg(test)]
mod native_metadata_tests {
    use super::*;
    #[test]
    fn native_metadata_uses_explicit_model_fields_and_version_scoped_cache()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            toml_model(b"model = \"synthetic-model\" # retained\n[projects]\nmodel = \"other\""),
            Some("synthetic-model".into())
        );
        assert_eq!(
            toml_model(b"model = 'synthetic-model'\n"),
            Some("synthetic-model".into())
        );
        assert_eq!(
            native_version(b"synthetic-runtime 1.2.3\n", b""),
            Some("1.2.3".into())
        );
        assert!(native_version(b"unknown native output", b"").is_none());
        let connection = rusqlite::Connection::open_in_memory()?;
        connection.execute_batch(CACHE_SCHEMA)?;
        cache(
            &connection,
            CacheRequest::Put {
                key: "models:synthetic".into(),
                version: "1.2.3".into(),
                data: json!({"models":[]}),
            },
            100,
        )?;
        assert!(
            cache(
                &connection,
                CacheRequest::Get {
                    key: "models:synthetic".into(),
                    version: Some("1.2.4".into()),
                    max_age: 600
                },
                101
            )?
            .is_none()
        );
        assert!(
            cache(
                &connection,
                CacheRequest::Get {
                    key: "models:synthetic".into(),
                    version: None,
                    max_age: 600
                },
                701
            )?
            .is_none()
        );
        assert!(
            cache(
                &connection,
                CacheRequest::Get {
                    key: "models:synthetic".into(),
                    version: Some("1.2.3".into()),
                    max_age: 600
                },
                101
            )?
            .is_some()
        );
        Ok(())
    }
}
