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

pub fn resolve_launch(
    mut request: Request<'_>,
    adapter: Option<super::ReadAdapter>,
) -> Result<crate::config::models::Resolved, ErrorRecord> {
    if let Some(super::ReadAdapter::Claude) = adapter {
        let selected = request.model();
        request.policy.window = Some(super::claude::usage::context_window(
            selected.as_deref(),
            None,
        ));
        request.policy.window_source = if selected.as_deref().is_some_and(|id| id.ends_with("[1m]"))
        {
            "id"
        } else {
            "assumed"
        };
        request.policy.default_percent = Some(70.0);
    }
    request.resolve()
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
    let provider = field("provider").filter(|id| !id.is_empty());
    let overrides = Overrides {
        model: if field("model").is_none() && provider.is_none() {
            roster.default_model.clone()
        } else {
            None
        },
        ..Overrides::default()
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
    let resolved = resolve_launch(
        Request {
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
                default_percent: None,
                window: None,
                window_source: "unknown",
                ceiling: None,
                roster: if provider.is_none() { &models } else { &[] },
            },
        },
        provider.is_none().then_some(adapter),
    )?;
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
    fn claude_start_context_matches_defaults_without_limit_override() -> Result<(), ErrorRecord> {
        for configured in [false, true] {
            for (model, window, source) in [
                (None, 200000, "assumed"),
                (Some("synthetic-model"), 200000, "assumed"),
                (Some("synthetic-model[1m]"), 1000000, "id"),
            ] {
                let mut config = json!({});
                if configured {
                    config["context"] = json!({"claude":{"limit":"70%"}});
                }
                let overrides = Overrides {
                    model: model.map(String::from),
                    ..Overrides::default()
                };
                let resolved = resolve_launch(
                    Request {
                        config: &config,
                        host: "box-a",
                        runtime: "claude",
                        role: "agent",
                        tier: None,
                        framework_tier: None,
                        overrides: &overrides,
                        saved: None,
                        moving: false,
                        policy: RuntimePolicy {
                            efforts: &[],
                            default_percent: None,
                            window: None,
                            window_source: "unknown",
                            ceiling: None,
                            roster: &[],
                        },
                    },
                    Some(super::super::ReadAdapter::Claude),
                )?;
                config["models"] = json!({"claude":{"agent":{"model":model}}});
                let defaults = defaults_row(
                    &config,
                    "box-a",
                    "claude",
                    "agent",
                    super::super::ReadAdapter::Claude,
                    &Roster::default(),
                )?;
                assert_eq!(resolved.window, Some(window));
                assert_eq!(resolved.context_limit, Some(window * 70 / 100));
                assert_eq!(resolved.window_source, source);
                assert_eq!(
                    resolved.saved.context_source.as_deref(),
                    Some("derived:70%")
                );
                assert_eq!(defaults["ctx_window"], json!(resolved.window));
                assert_eq!(defaults["ctx_limit"], json!(resolved.context_limit));
                assert_eq!(resolved.saved.model.as_deref(), model);
            }
        }
        Ok(())
    }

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
    let started = std::time::Instant::now();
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

pub fn discovery_request(
    adapter: super::ReadAdapter,
    cwd: &std::path::Path,
) -> (Vec<String>, String) {
    let (argv, requests) = match adapter {
        super::ReadAdapter::Claude => (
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
        super::ReadAdapter::Codex => (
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
        requests
            .into_iter()
            .map(|request| format!("{request}\n"))
            .collect(),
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
    adapter: super::ReadAdapter,
    cwd: &std::path::Path,
    environment: &BTreeMap<String, String>,
) -> BTreeMap<String, (BTreeMap<String, String>, String, String)> {
    let mut result = BTreeMap::new();
    if !matches!(adapter, super::ReadAdapter::Claude) {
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
    adapter: super::ReadAdapter,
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
        super::ReadAdapter::Claude => {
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
        super::ReadAdapter::Codex => {
            let skills = messages
                .iter()
                .find(|message| message["id"] == 2 && message.get("error").is_none())
                .and_then(|message| message["result"]["data"].as_array())
                .ok_or_else(|| {
                    crate::config::document::error("timeout", "native skill discovery failed")
                })?;
            let config = messages
                .iter()
                .find(|message| message["id"] == 3 && message.get("error").is_none())
                .and_then(|message| message["result"].get("config"))
                .ok_or_else(|| {
                    crate::config::document::error(
                        "timeout",
                        "native configuration discovery failed",
                    )
                })?;
            if !messages
                .iter()
                .any(|message| message["id"] == 1 && message.get("result").is_some())
            {
                return Err(crate::config::document::error(
                    "timeout",
                    "native metadata initialization failed",
                ));
            }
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
            let legacy = messages
                .iter()
                .find(|message| message["id"] == 1)
                .and_then(|message| message["result"]["userAgent"].as_str())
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
    Ok(
        json!({"commands":commands.into_values().collect::<Vec<_>>(),"mid_message":false,"discovery":"native metadata"}),
    )
}

#[cfg(test)]
mod command_metadata_tests {
    use super::*;
    #[test]
    fn plain_units_have_no_runtime() {
        assert!(no_runtime("none"));
        assert!(no_runtime(""));
        assert!(!no_runtime("synthetic"));
    }

    #[test]
    fn discovery_never_starts_a_thread_and_keeps_native_visibility() -> Result<(), ErrorRecord> {
        let cwd = std::path::Path::new("/synthetic/project");
        let (_, requests) = discovery_request(super::super::ReadAdapter::Codex, cwd);
        assert!(!requests.contains("thread/start"));
        assert!(!requests.contains("turn/start"));
        let bytes=b"{\"id\":1,\"result\":{\"userAgent\":\"synthetic/0.160.0\"}}\n{\"id\":2,\"result\":{\"data\":[{\"cwd\":\"/synthetic/project\",\"skills\":[{\"name\":\"sample-skill\",\"scope\":\"repo\",\"enabled\":true},{\"name\":\"hidden-skill\",\"enabled\":false}],\"errors\":[]}]}}\n{\"id\":3,\"result\":{\"config\":{\"features\":{\"plugins\":false}}}}\n";
        let data = discovery(
            super::super::ReadAdapter::Codex,
            cwd,
            &BTreeMap::new(),
            bytes,
        )?;
        let commands = data["commands"]
            .as_array()
            .ok_or_else(|| crate::config::document::error("internal", "missing commands"))?;
        assert!(
            commands
                .iter()
                .any(|command| command["name"] == "sample-skill"
                    && command["invocation"] == "$sample-skill"
                    && command["source"] == "project")
        );
        assert!(
            !commands
                .iter()
                .any(|command| command["name"] == "hidden-skill" || command["name"] == "plugins")
        );
        assert!(
            discovery(
                super::super::ReadAdapter::Codex,
                cwd,
                &BTreeMap::new(),
                b"{\"id\":2,\"error\":{}}\n"
            )
            .is_err()
        );
        Ok(())
    }
}

pub fn no_runtime(name: &str) -> bool {
    name.is_empty() || name == "none"
}

pub fn adapter(name: &str) -> Option<super::ReadAdapter> {
    match name {
        "claude" => Some(super::ReadAdapter::Claude),
        "codex" => Some(super::ReadAdapter::Codex),
        _ => None,
    }
}
