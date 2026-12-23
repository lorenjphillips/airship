pub mod control;
pub mod host_apply;
pub(crate) mod identity;
use airship_protocol::public::{ErrorRecord, Warning};
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub mod document;
pub mod models;
mod notification_settings;
pub mod permissions;
pub mod proposals;
pub mod tiers;
pub mod write;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod title_tests;

pub struct Config {
    pub host: String,
    pub hosts: Vec<String>,
    pub framework: String,
    pub warnings: Vec<Warning>,
}

pub fn home() -> PathBuf {
    std::env::var_os("AIRSHIP_HOME").map_or_else(
        || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".airship"),
        PathBuf::from,
    )
}

pub fn command_path(
    home: &Path,
    base: &std::ffi::OsStr,
) -> Result<std::ffi::OsString, ErrorRecord> {
    let document = document::Document::load(home)?;
    let host = document.raw["self"].as_str().unwrap_or("local");
    let extra = document.raw["hosts"][host]["extra_path"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(PathBuf::from);
    std::env::join_paths(extra.chain(std::env::split_paths(base)))
        .map_err(|failure| document::error("config_invalid", failure.to_string()))
}

fn invalid(message: String, path: &Path, key: Option<&str>, code: &str) -> ErrorRecord {
    let mut error =
        ErrorRecord::registered(code, &message).unwrap_or_else(|| ErrorRecord::usage(message));
    error.details = json!({"path": path, "line": null, "key": key});
    error
}

pub fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && (value.as_bytes()[0].is_ascii_lowercase() || value.as_bytes()[0].is_ascii_digit())
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && !matches!(value, "auto" | "all")
}

fn drop_retired(raw: &mut Value) {
    for host in raw
        .get_mut("hosts")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(|hosts| hosts.values_mut())
        .filter_map(Value::as_object_mut)
    {
        host.remove("heavy_slots");
    }
}

impl Config {
    pub fn load(home: &Path) -> Result<Self, ErrorRecord> {
        let controller = home.join("config.json");
        let worker = home.join("host.json");
        let path = if controller.exists() {
            &controller
        } else {
            &worker
        };
        if !path.exists() {
            return Ok(Self {
                host: "local".into(),
                hosts: vec!["local".into()],
                framework: "default".into(),
                warnings: Vec::new(),
            });
        }
        let source = std::fs::read_to_string(path)
            .map_err(|e| invalid(e.to_string(), path, None, "config_invalid"))?;
        let mut raw: Value = serde_json::from_str(&source).map_err(|e| {
            let mut error = invalid(e.to_string(), path, None, "config_invalid");
            error.details["line"] = json!(e.line());
            error
        })?;
        let mut hosts = object_keys(&source, "hosts").unwrap_or_default();
        if path == &worker {
            if raw["schema"] != "airship/host/v1" {
                return Err(invalid(
                    "invalid host document schema".into(),
                    path,
                    None,
                    "config_invalid",
                ));
            }
            for key in ["host", "inventory", "settings"] {
                if !raw[key].is_object() {
                    return Err(invalid(
                        format!("host document needs {key}"),
                        path,
                        None,
                        "config_invalid",
                    ));
                }
            }
            if !raw["self"].as_str().is_some_and(valid_id) {
                return Err(invalid(
                    "invalid host identity".into(),
                    path,
                    None,
                    "config_invalid",
                ));
            }
            let digest_data = json!({"host": raw["host"], "inventory": raw["inventory"], "settings": raw["settings"]});
            if raw["digest"] != document::digest(&digest_data)? {
                return Err(invalid(
                    "host document digest mismatch".into(),
                    path,
                    None,
                    "config_invalid",
                ));
            }
            let major = raw["airship_version"]
                .as_str()
                .unwrap_or("0")
                .split('.')
                .next()
                .unwrap_or("0")
                .parse::<u64>()
                .map_err(|_| {
                    invalid("invalid host version".into(), path, None, "config_invalid")
                })?;
            if major > 1 {
                let mut error =
                    ErrorRecord::registered("version_skew", "host document requires a newer CLI")
                        .unwrap_or_else(|| {
                            ErrorRecord::usage("host document requires a newer CLI")
                        });
                error.hint = Some(format!(
                    "airship host deploy {}",
                    raw["self"].as_str().unwrap_or("")
                ));
                return Err(error);
            }
            hosts = object_keys(&source, "inventory").unwrap_or_default();
            let identity = raw["self"].clone();
            let entry = raw["host"].clone();
            let mut inventory = raw["inventory"].clone();
            let Some(id) = identity.as_str().filter(|s| valid_id(s)) else {
                return Err(invalid(
                    "invalid host identity".into(),
                    path,
                    None,
                    "config_invalid",
                ));
            };
            if !hosts.iter().any(|h| h == id) {
                hosts.push(id.into());
            }
            inventory[id] = entry;
            if let Some(inventory) = inventory.as_object_mut() {
                for entry in inventory.values_mut().filter_map(Value::as_object_mut) {
                    if let Some(mode) = entry.remove("permission_mode") {
                        entry.insert("permissions".into(), json!({"mode": mode}));
                    }
                }
            }
            raw = raw["settings"].clone();
            raw["self"] = identity;
            raw["hosts"] = inventory;
        }
        drop_retired(&mut raw);
        document::validate(&raw).map_err(|mut failure| {
            failure.details["path"] = json!(path);
            failure
        })?;
        let mut problems = Vec::new();
        if !raw.is_object() {
            problems.push("config: must be an object".to_owned());
        }
        if let Some(version) = raw.get("version") {
            if !version.is_u64() {
                problems.push("version: must be a nonnegative integer".into());
            }
            if version.is_i64() && version != 1 {
                problems.push("version: unsupported config major".into());
            }
        }
        for key in ["self", "framework"] {
            if raw.get(key).is_some_and(|v| !v.is_string()) {
                problems.push(format!("{key}: must be a string"));
            }
        }
        if raw
            .get("self")
            .is_some_and(|v| !v.as_str().is_some_and(valid_id))
        {
            problems.push("self: invalid host id".into());
        }
        let host = raw["self"].as_str().unwrap_or("local");
        if let Some(inventory) = raw.get("hosts") {
            if let Some(inventory) = inventory.as_object() {
                for (id, entry) in inventory {
                    if !valid_id(id) {
                        problems.push(format!("hosts.{id}: invalid host id"));
                    }
                    if !entry.is_object() {
                        problems.push(format!("hosts.{id}: must be an object"));
                        continue;
                    }
                    for key in ["slots", "min_free_pct"] {
                        if entry.get(key).is_some_and(|v| !v.is_u64()) {
                            problems
                                .push(format!("hosts.{id}.{key}: must be a nonnegative integer"));
                        }
                    }
                    for key in ["accepts", "tags", "extra_path"] {
                        if entry.get(key).is_some_and(|v| {
                            !v.as_array()
                                .is_some_and(|values| values.iter().all(Value::is_string))
                        }) {
                            problems.push(format!("hosts.{id}.{key}: must be an array of strings"));
                        }
                    }
                    for key in [
                        "permissions",
                        "repos",
                        "models",
                        "context",
                        "tiers",
                        "notify",
                        "titles",
                        "checkpoints",
                        "moves",
                        "providers",
                    ] {
                        if entry.get(key).is_some_and(|v| !v.is_object()) {
                            problems.push(format!("hosts.{id}.{key}: must be an object"));
                        }
                    }
                    if entry
                        .get("evacuate_target")
                        .is_some_and(|v| !v.is_boolean())
                    {
                        problems.push(format!("hosts.{id}.evacuate_target: must be a boolean"));
                    }
                    if entry
                        .get("min_disk_gb")
                        .is_some_and(|v| !v.as_f64().is_some_and(|n| n >= 0.0))
                    {
                        problems.push(format!(
                            "hosts.{id}.min_disk_gb: must be a nonnegative number"
                        ));
                    }
                    for key in ["ssh", "label", "python", "worktree_root"] {
                        if entry.get(key).is_some_and(|v| {
                            !(key == "python" && v.is_null())
                                && !v.as_str().is_some_and(|s| !s.is_empty())
                        }) {
                            problems.push(format!("hosts.{id}.{key}: must be a nonempty string"));
                        }
                    }
                    if entry["label"]
                        .as_str()
                        .is_some_and(|v| v.chars().count() > 32)
                    {
                        problems.push(format!("hosts.{id}.label: at most 32 characters"));
                    }
                    if entry["min_free_pct"].as_u64().is_some_and(|v| v > 90) {
                        problems.push(format!("hosts.{id}.min_free_pct: must be between 0 and 90"));
                    }
                    if entry["accepts"].as_array().is_some_and(|values| {
                        values.iter().any(|v| {
                            !["orchestrator", "lane", "agent"]
                                .iter()
                                .any(|role| v == role)
                        })
                    }) {
                        problems.push(format!("hosts.{id}.accepts: invalid role"));
                    }
                    if entry["permissions"].get("mode").is_some_and(|v| {
                        !["ask", "auto", "unattended"].iter().any(|mode| v == mode)
                    }) {
                        problems.push(format!("hosts.{id}.permissions.mode: invalid mode"));
                    }
                    if entry["repos"]
                        .as_object()
                        .is_some_and(|values| values.values().any(|v| !v.is_string()))
                    {
                        problems.push(format!("hosts.{id}.repos: paths must be strings"));
                    }
                    if entry["ssh"].as_str().is_some_and(|s| {
                        s.starts_with('-') || s.chars().any(|c| c.is_whitespace() || c.is_control())
                    }) {
                        problems.push(format!("hosts.{id}.ssh: invalid ssh alias"));
                    }
                }
                if raw.get("self").is_some_and(Value::is_string) && !inventory.contains_key(host) {
                    problems.push("self: must name an inventory host".into());
                }
            } else {
                problems.push("hosts: must be an object".into());
            }
        } else if host != "local" {
            problems.push("self: must name an inventory host".into());
        }
        if !problems.is_empty() {
            let key = problems[0].split(':').next();
            return Err(invalid(
                problems.join("; "),
                path,
                key,
                if raw["version"].as_u64().is_some_and(|v| v > 1) {
                    "config_version"
                } else {
                    "config_invalid"
                },
            ));
        }
        if raw.get("hosts").is_none() {
            hosts.push("local".into());
        }
        Ok(Self {
            host: host.into(),
            hosts,
            framework: raw["framework"].as_str().unwrap_or("default").into(),
            warnings: unknown_warnings(&raw),
        })
    }
}

pub fn object_keys(source: &str, field: &str) -> Result<Vec<String>, serde_json::Error> {
    struct Keys<'a>(Option<&'a str>);
    impl<'de> Visitor<'de> for Keys<'_> {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut keys = Vec::new();
            while let Some(key) = map.next_key::<String>()? {
                if let Some(field) = self.0 {
                    let (head, tail) = field
                        .split_once('.')
                        .map_or((field, None), |(head, tail)| (head, Some(tail)));
                    if key == head {
                        keys = map.next_value_seed(Keys(tail))?;
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                } else {
                    map.next_value::<IgnoredAny>()?;
                    keys.push(key);
                }
            }
            Ok(keys)
        }
    }
    impl<'de> DeserializeSeed<'de> for Keys<'_> {
        type Value = Vec<String>;
        fn deserialize<D: serde::Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            deserializer.deserialize_map(self)
        }
    }
    Keys(Some(field)).deserialize(&mut serde_json::Deserializer::from_str(source))
}

fn unknown_warnings(raw: &Value) -> Vec<Warning> {
    let known = [
        "version",
        "self",
        "framework",
        "framework_settings",
        "framework_overrides",
        "defaults",
        "providers",
        "models",
        "context",
        "tiers",
        "role_tiers",
        "decisions",
        "notify",
        "titles",
        "tick",
        "lanes",
        "history",
        "tmux",
        "terminal",
        "checkpoints",
        "moves",
        "hosts",
        "operator",
    ];
    let host_keys = [
        "terminal",
        "slots",
        "min_free_pct",
        "min_disk_gb",
        "accepts",
        "tags",
        "evacuate_target",
        "permissions",
        "repos",
        "extra_path",
        "models",
        "context",
        "tiers",
        "notify",
        "titles",
        "checkpoints",
        "moves",
        "providers",
        "ssh",
        "label",
        "python",
        "worktree_root",
    ];
    let mut unknown = Vec::new();
    for key in raw.as_object().into_iter().flatten().map(|(key, _)| key) {
        if !known.contains(&key.as_str()) {
            unknown.push(key.clone());
        }
    }
    for (id, entry) in raw["hosts"].as_object().into_iter().flatten() {
        for (key, _) in entry.as_object().into_iter().flatten() {
            if !host_keys.contains(&key.as_str()) {
                unknown.push(format!("hosts.{id}.{key}"));
            }
        }
    }
    unknown
        .into_iter()
        .map(|key| Warning {
            code: "unknown_config_key".into(),
            message: format!("unknown config key: {key}"),
            hint: None,
        })
        .collect()
}
