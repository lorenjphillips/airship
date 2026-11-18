use airship_protocol::public::{ErrorRecord, Warning};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub fn error(code: &str, message: impl Into<String>) -> ErrorRecord {
    let message = message.into();
    ErrorRecord::registered(code, &message).unwrap_or_else(|| ErrorRecord::usage(message))
}

pub fn merge(base: &mut Value, overlay: &Value) {
    if let (Some(base), Some(overlay)) = (base.as_object_mut(), overlay.as_object()) {
        for (key, value) in overlay {
            merge(base.entry(key).or_insert(Value::Null), value);
        }
    } else {
        *base = overlay.clone();
    }
}

pub fn defaults(operator: &str) -> Result<Value, ErrorRecord> {
    let mut value: Value = serde_json::from_str(include_str!("defaults.json"))
        .map_err(|e| error("internal", e.to_string()))?;
    value["operator"] = json!(operator);
    Ok(value)
}

pub struct Document {
    pub raw: Value,
    pub path: PathBuf,
    pub controller: bool,
    pub warnings: Vec<Warning>,
}

impl Document {
    pub fn host_document(
        &self,
        id: &str,
        pushed_at: u64,
        operator: &str,
        home: &Path,
    ) -> Result<Value, ErrorRecord> {
        if !self.controller {
            return Err(error(
                "not_controller",
                "only the controller can publish host documents",
            ));
        }
        let mut settings = self.resolved(Some(id), operator, home)?;
        let mut host = settings["hosts"][id].clone();
        let mut inventory = json!({});
        for (peer, entry) in settings["hosts"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(peer, _)| peer.as_str() != id)
        {
            let mut record = json!({"permission_mode":entry["permissions"]["mode"]});
            for key in [
                "ssh",
                "label",
                "accepts",
                "tags",
                "slots",
                "heavy_slots",
                "evacuate_target",
            ] {
                if let Some(value) = entry.get(key) {
                    record[key] = value.clone();
                }
            }
            inventory[peer] = record;
        }
        let controller = settings["self"].clone();
        if let Some(settings) = settings.as_object_mut() {
            for key in ["self", "hosts", "version"] {
                settings.remove(key);
            }
        }
        if let Some(host) = host.as_object_mut() {
            for key in [
                "ssh",
                "models",
                "context",
                "tiers",
                "notify",
                "titles",
                "checkpoints",
                "moves",
                "providers",
            ] {
                host.remove(key);
            }
        }
        let digest = digest(&json!({"host":host,"inventory":inventory,"settings":settings}))?;
        Ok(
            json!({"schema":"airship/host/v1","self":id,"controller":controller,"pushed_at":pushed_at,"airship_version":airship_protocol::VERSION,"digest":digest,"host":host,"inventory":inventory,"settings":settings}),
        )
    }

    pub fn load(home: &Path) -> Result<Self, ErrorRecord> {
        let summary = super::Config::load(home)?;
        let controller = home.join("config.json").exists() || !home.join("host.json").exists();
        let path = home.join(if controller {
            "config.json"
        } else {
            "host.json"
        });
        let raw = read(&path)?;
        let raw = if controller {
            raw
        } else {
            let mut settings = raw["settings"].clone();
            settings["self"] = raw["self"].clone();
            let mut inventory = raw["inventory"].clone();
            if let Some(id) = raw["self"].as_str() {
                inventory[id] = raw["host"].clone();
            }
            for entry in inventory
                .as_object_mut()
                .into_iter()
                .flat_map(|entries| entries.values_mut())
            {
                if let Some(mode) = entry
                    .as_object_mut()
                    .and_then(|entry| entry.remove("permission_mode"))
                {
                    entry["permissions"] = json!({"mode":mode});
                }
            }
            settings["hosts"] = inventory;
            settings
        };
        validate(&raw).map_err(|mut failure| {
            failure.details["path"] = json!(path);
            failure
        })?;
        Ok(Self {
            raw,
            path,
            controller,
            warnings: summary.warnings,
        })
    }

    pub fn resolved(
        &self,
        host: Option<&str>,
        operator: &str,
        home: &Path,
    ) -> Result<Value, ErrorRecord> {
        let mut resolved = defaults(operator)?;
        merge(&mut resolved, &self.raw);
        if let Some(hosts) = self.raw.get("hosts") {
            resolved["hosts"] = hosts.clone();
        }
        let identity = resolved["self"].as_str().unwrap_or("local").to_owned();
        let selected = host.unwrap_or(&identity);
        let entry = resolved["hosts"]
            .get(selected)
            .ok_or_else(|| error("host_not_found", format!("unknown host: {selected}")))?
            .clone();
        for key in [
            "models",
            "context",
            "tiers",
            "notify",
            "titles",
            "checkpoints",
            "moves",
            "providers",
        ] {
            if let Some(overlay) = entry.get(key) {
                merge(&mut resolved[key], overlay);
            }
        }
        for (id, entry) in resolved["hosts"].as_object_mut().into_iter().flatten() {
            let mut fields = host_defaults(id, home);
            merge(&mut fields, entry);
            *entry = fields;
        }
        Ok(resolved)
    }

    pub fn get(
        &self,
        key: Option<&str>,
        host: Option<&str>,
        resolved: bool,
        operator: &str,
        home: &Path,
    ) -> Result<Value, ErrorRecord> {
        let value = if resolved {
            let mut value = self.resolved(host, operator, home)?;
            apply_environment(&mut value)?;
            value
        } else {
            self.raw.clone()
        };
        match key {
            None => Ok(json!({"config":value})),
            Some(key) => {
                let found = lookup(&value, key)
                    .ok_or_else(|| error("unknown_key", format!("unknown config key: {key}")))?;
                let source = if lookup(&self.raw, key).is_some() {
                    if self.controller { "config" } else { "host" }
                } else {
                    "default"
                };
                Ok(json!({"key":key,"value":found,"source":source}))
            }
        }
    }

    pub fn changed(
        &self,
        key: &str,
        value: Option<Value>,
        host: Option<&str>,
    ) -> Result<Value, ErrorRecord> {
        if !self.controller {
            return Err(error(
                "not_controller",
                "configuration changes require the controller",
            ));
        }
        let key = host.map_or_else(|| key.to_owned(), |host| format!("hosts.{host}.{key}"));
        let names = key_parts(&key);
        let parts: Vec<_> = names.iter().map(String::as_str).collect();
        if parts.first() == Some(&"hosts")
            && (parts.len() <= 2
                || parts
                    .get(2)
                    .is_some_and(|key| key.starts_with("permissions")))
        {
            let mut failure = error(
                "protected_key",
                "host permissions must be changed with host set",
            );
            failure.hint = Some(format!(
                "airship host set {} --permissions …",
                parts.get(1).copied().unwrap_or("<id>")
            ));
            return Err(failure);
        }
        if !known_path(&parts) || parts.iter().any(|part| part.is_empty()) {
            return Err(error("unknown_key", format!("unknown config key: {key}")));
        }
        let mut changed = self.raw.clone();
        let mut target = &mut changed;
        for part in &parts[..parts.len() - 1] {
            if target.is_null() {
                *target = json!({});
            }
            target = target
                .as_object_mut()
                .ok_or_else(|| error("invalid_value", "config parent is not an object"))?
                .entry(*part)
                .or_insert(json!({}));
        }
        let entries = target
            .as_object_mut()
            .ok_or_else(|| error("invalid_value", "config parent is not an object"))?;
        let leaf = parts[parts.len() - 1];
        if let Some(value) = value {
            entries.insert(leaf.into(), value);
        } else {
            entries.remove(leaf);
        }
        validate(&changed).map_err(|mut failure| {
            failure.code = "invalid_value".into();
            failure
        })?;
        Ok(changed)
    }
}

pub fn lookup<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    key_parts(key)
        .iter()
        .try_fold(value, |value, part| value.get(part))
}

fn key_parts(key: &str) -> Vec<String> {
    let mut parts: Vec<_> = key.split('.').map(str::to_owned).collect();
    let offset = if parts.first().is_some_and(|key| key == "hosts") {
        2
    } else {
        0
    };
    let names: Vec<_> = parts.iter().skip(offset).map(String::as_str).collect();
    let tail = match names.as_slice() {
        ["framework_settings" | "repos", ..] => Some(offset + 1),
        ["models", _, "windows", ..] => Some(offset + 3),
        _ => None,
    };
    if let Some(tail) = tail.filter(|tail| parts.len() > tail + 1) {
        let leaf = parts[tail..].join(".");
        parts.truncate(tail);
        parts.push(leaf);
    }
    parts
}

pub fn digest(value: &Value) -> Result<String, ErrorRecord> {
    let canonical =
        serde_json::to_string(value).map_err(|e| error("config_invalid", e.to_string()))?;
    let mut ascii = String::new();
    for character in canonical.chars() {
        if character.is_ascii() {
            ascii.push(character);
        } else {
            for unit in character.encode_utf16(&mut [0; 2]) {
                ascii.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    Ok(format!(
        "sha256:{}",
        Sha256::digest(ascii.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
}

pub fn apply_environment(resolved: &mut Value) -> Result<(), ErrorRecord> {
    for (variable, section, key) in [
        ("AIRSHIP_FRAMEWORK", None, "framework"),
        ("AIRSHIP_TMUX_SOCKET", Some("tmux"), "socket"),
    ] {
        if let Some(value) = std::env::var(variable)
            .ok()
            .filter(|value| !value.is_empty())
        {
            if let Some(section) = section {
                resolved[section][key] = json!(value);
            } else {
                resolved[key] = json!(value);
            }
        }
    }
    for (key, value) in std::env::vars().filter_map(|(name, value)| {
        name.strip_prefix("AIRSHIP_MOVE_")
            .map(|key| (key.to_lowercase(), value))
    }) {
        if let Some(expected) = resolved["moves"].get(&key) {
            let value: Value = serde_json::from_str(&value)
                .map_err(|_| error("invalid_value", format!("invalid move override: {key}")))?;
            validate_shape(&format!("moves.{key}"), &value, expected)?;
            resolved["moves"][&key] = value;
        }
    }
    Ok(())
}

pub fn read(path: &Path) -> Result<Value, ErrorRecord> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
        Err(e) => return Err(super::invalid(e.to_string(), path, None, "config_invalid")),
    };
    serde_json::from_slice(&bytes).map_err(|e| {
        let mut failure = super::invalid(e.to_string(), path, None, "config_invalid");
        failure.details["line"] = json!(e.line());
        failure
    })
}

pub fn validation(home: &Path) -> Value {
    match Document::load(home) {
        Ok(_) => json!({"valid":true,"errors":[]}),
        Err(failure) => {
            json!({"valid":false,"errors":[{"path":failure.details["path"],"line":failure.details["line"],"key":failure.details["key"],"message":failure.message}]})
        }
    }
}

pub fn host_defaults(id: &str, home: &Path) -> Value {
    json!({"label":id,"slots":2,"heavy_slots":1,"min_free_pct":10,"min_disk_gb":5,"accepts":["orchestrator","lane","agent"],"tags":[],"evacuate_target":true,"permissions":{"mode":"ask"},"repos":{},"worktree_root":home.join("worktrees"),"extra_path":[],"python":null,"terminal":{"backend":"tmux","units":{}}})
}

pub fn host_list(document: &Document, operator: &str, home: &Path) -> Result<Value, ErrorRecord> {
    let resolved = document.resolved(None, operator, home)?;
    let mut hosts = Vec::new();
    let source = std::fs::read_to_string(&document.path).unwrap_or_else(|_| "{}".into());
    let mut order = super::object_keys(
        &source,
        if document.controller {
            "hosts"
        } else {
            "inventory"
        },
    )
    .unwrap_or_default();
    for id in resolved["hosts"]
        .as_object()
        .into_iter()
        .flat_map(|entries| entries.keys())
    {
        if !order.contains(id) {
            order.push(id.clone());
        }
    }
    for id in order {
        let host = &resolved["hosts"][&id];
        let mode =
            super::permissions::Mode::parse(host["permissions"]["mode"].as_str().unwrap_or("ask"))?;
        hosts.push(json!({"id":id,"label":host["label"],"ssh":host["ssh"],"local":resolved["self"] == id,"slots":host["slots"],"heavy_slots":host["heavy_slots"],"accepts":host["accepts"],"tags":host["tags"],"permissions":{"mode":mode,"label":mode.label()},"evacuate_target":host["evacuate_target"]}));
    }
    Ok(json!({"hosts":hosts}))
}

fn known_path(parts: &[&str]) -> bool {
    match parts {
        ["hosts", id, rest @ ..] => super::valid_id(id) && known_host_path(rest),
        ["framework_settings" | "framework_overrides", ..] => true,
        ["providers", id] => crate::secrets::valid_id(id),
        ["models", _, role, leaf]
            if ["default", "orchestrator", "lane", "agent"].contains(role) =>
        {
            ["model", "effort", "provider"].contains(leaf)
        }
        ["models", _, "windows", _] | ["models", _, "extra"] => true,
        ["context", _, "limit" | "limit_pct"] => true,
        ["tiers", _, _, "model" | "effort" | "provider"] => true,
        [key] => [
            "version",
            "self",
            "operator",
            "framework",
            "defaults",
            "models",
            "context",
            "tiers",
            "decisions",
            "notify",
            "titles",
            "tick",
            "history",
            "tmux",
            "terminal",
            "checkpoints",
            "moves",
        ]
        .contains(key),
        [key, leaf] => defaults("")
            .ok()
            .is_some_and(|value| value[*key].get(*leaf).is_some()),
        ["terminal", "units", _] => true,
        _ => false,
    }
}

fn known_host_path(parts: &[&str]) -> bool {
    match parts {
        [
            "models" | "context" | "tiers" | "notify" | "checkpoints" | "moves" | "providers"
            | "terminal" | "titles",
            ..,
        ] => known_path(parts),
        ["repos", _] => true,
        [key] => host_defaults("local", Path::new(".")).get(*key).is_some() || *key == "ssh",
        _ => false,
    }
}

pub fn validate(raw: &Value) -> Result<(), ErrorRecord> {
    if !raw.is_object() {
        return Err(invalid_key("config", "must be an object"));
    }
    if let Some(version) = raw.get("version") {
        if version.as_u64().is_some_and(|version| version > 1) {
            let mut failure = invalid_key("version", "config major is newer than this CLI");
            failure.code = "config_version".into();
            return Err(failure);
        }
        if version != 1 {
            return Err(invalid_key("version", "must equal 1"));
        }
    }
    validate_terminal(&raw["terminal"])?;
    for host in raw["hosts"]
        .as_object()
        .into_iter()
        .flat_map(|hosts| hosts.values())
    {
        validate_terminal(&host["terminal"])?;
    }
    crate::runtimes::providers::configured(raw)?;
    for host in raw["hosts"]
        .as_object()
        .into_iter()
        .flat_map(|hosts| hosts.values())
    {
        if let Some(overlay) = host.get("providers") {
            let mut providers = raw.get("providers").cloned().unwrap_or_else(|| json!({}));
            merge(&mut providers, overlay);
            crate::runtimes::providers::configured(&json!({"providers":providers}))?;
        }
    }
    let builtins = defaults("")?;
    for (key, value) in raw.as_object().into_iter().flatten() {
        if let Some(expected) = builtins.get(key).filter(|_| key.as_str() != "hosts") {
            validate_shape(key, value, expected)?;
        }
    }
    for (id, host) in raw["hosts"].as_object().into_iter().flatten() {
        if !super::valid_id(id) {
            return Err(invalid_key(&format!("hosts.{id}"), "invalid host id"));
        }
        validate_shape(
            &format!("hosts.{id}"),
            host,
            &host_defaults(id, Path::new(".")),
        )?;
        if host["min_free_pct"]
            .as_u64()
            .is_some_and(|value| value > 90)
        {
            return Err(invalid_key(
                &format!("hosts.{id}.min_free_pct"),
                "must be between 0 and 90",
            ));
        }
        if host["label"]
            .as_str()
            .is_some_and(|value| value.chars().count() > 32)
        {
            return Err(invalid_key(
                &format!("hosts.{id}.label"),
                "at most 32 characters",
            ));
        }
        if host.get("ssh").is_some_and(|value| {
            !value.as_str().is_some_and(|value| {
                !value.is_empty()
                    && !value.starts_with('-')
                    && !value.chars().any(|c| c.is_whitespace() || c.is_control())
            })
        }) {
            return Err(invalid_key(&format!("hosts.{id}.ssh"), "invalid SSH alias"));
        }
        if host["accepts"].as_array().is_some_and(|values| {
            values.iter().any(|value| {
                !value
                    .as_str()
                    .is_some_and(|role| ["orchestrator", "lane", "agent"].contains(&role))
            })
        }) {
            return Err(invalid_key(&format!("hosts.{id}.accepts"), "invalid role"));
        }
        if host["repos"]
            .as_object()
            .is_some_and(|values| values.values().any(|value| !value.is_string()))
        {
            return Err(invalid_key(
                &format!("hosts.{id}.repos"),
                "paths must be strings",
            ));
        }
        if host
            .get("python")
            .is_some_and(|value| !value.is_null() && !value.is_string())
        {
            return Err(invalid_key(
                &format!("hosts.{id}.python"),
                "must be a path or null",
            ));
        }
        for section in [
            "models",
            "context",
            "tiers",
            "notify",
            "titles",
            "checkpoints",
            "moves",
        ] {
            if let Some(value) = host.get(section) {
                validate_shape(&format!("hosts.{id}.{section}"), value, &builtins[section])?;
            }
        }
        if host
            .get("permissions")
            .and_then(|value| value.get("mode"))
            .is_some_and(|value| {
                !value
                    .as_str()
                    .is_some_and(|mode| super::permissions::Mode::parse(mode).is_ok())
            })
        {
            return Err(invalid_key(
                &format!("hosts.{id}.permissions.mode"),
                "invalid permission mode",
            ));
        }
        validate_model_sections(host, &format!("hosts.{id}."))?;
        if let Some(notify) = host.get("notify") {
            super::notification_settings::validate_notify(notify, &format!("hosts.{id}.notify"))?;
        }
    }
    if raw.get("hosts").is_some_and(|value| !value.is_object()) {
        return Err(invalid_key("hosts", "must be an object"));
    }
    if raw.get("self").is_some_and(|value| {
        !value.as_str().is_some_and(|id| {
            super::valid_id(id)
                && (raw["hosts"].get(id).is_some() || id == "local" && raw.get("hosts").is_none())
        })
    }) {
        return Err(invalid_key("self", "must name an inventory host"));
    }
    for (key, value) in raw["tick"].as_object().into_iter().flatten() {
        if value.as_u64() == Some(0) {
            return Err(invalid_key(&format!("tick.{key}"), "must be positive"));
        }
    }
    validate_model_sections(raw, "")?;
    if raw["operator"]
        .as_str()
        .is_some_and(|value| value.chars().count() > 40)
    {
        return Err(invalid_key("operator", "at most 40 characters"));
    }
    for (scope, value) in std::iter::once(("titles".to_owned(), &raw["titles"])).chain(
        raw["hosts"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(id, host)| (format!("hosts.{id}.titles"), &host["titles"])),
    ) {
        if let Some(mode) = value.get("mode")
            && !mode
                .as_str()
                .is_some_and(|mode| ["off", "local", "generated"].contains(&mode))
        {
            return Err(invalid_key(
                &scope,
                "mode must be off, local or generated (generation is unavailable)",
            ));
        }
    }
    if let Some(notify) = raw.get("notify") {
        super::notification_settings::validate_notify(notify, "notify")?;
    }
    if let Some(defaults) = raw["defaults"].as_object() {
        for (key, runtime) in defaults {
            if !runtime.as_str().is_some_and(|runtime| {
                builtins["models"].get(runtime).is_some()
                    || runtime == "stub"
                        && std::env::var("AIRSHIP_TEST").is_ok_and(|value| value == "1")
            }) {
                return Err(invalid_key(&format!("defaults.{key}"), "invalid runtime"));
            }
        }
    }
    Ok(())
}

fn validate_shape(key: &str, value: &Value, expected: &Value) -> Result<(), ErrorRecord> {
    if key.ends_with(".notify.desktop") || key == "notify.desktop" {
        return if value == "auto" || value == "app" || value.is_boolean() {
            Ok(())
        } else {
            Err(invalid_key(key, "must be auto, app or boolean"))
        };
    }
    if key.ends_with(".min_disk_gb") {
        return if value
            .as_f64()
            .is_some_and(|number| number.is_finite() && number >= 0.0)
        {
            Ok(())
        } else {
            Err(invalid_key(key, "must be a nonnegative number"))
        };
    }
    let valid = match expected {
        Value::Object(_) => value.is_object(),
        Value::Array(_) => value
            .as_array()
            .is_some_and(|values| values.iter().all(Value::is_string)),
        Value::Bool(_) => value.is_boolean(),
        Value::Number(_) => {
            value.is_null() && (key.ends_with(".limit_pct") || key.ends_with(".limit"))
                || value.as_u64().is_some()
        }
        Value::String(_) => value.is_string(),
        Value::Null => true,
    };
    if !valid {
        return Err(invalid_key(key, "invalid type"));
    }
    if let Some(expected) = expected.as_object() {
        for (child, value) in value.as_object().into_iter().flatten() {
            if let Some(expected) = expected.get(child) {
                validate_shape(&format!("{key}.{child}"), value, expected)?;
            }
        }
    }
    Ok(())
}

fn validate_model_sections(raw: &Value, prefix: &str) -> Result<(), ErrorRecord> {
    for section in ["models", "context", "tiers"] {
        if raw.get(section).is_some_and(|value| !value.is_object()) {
            return Err(invalid_key(
                &format!("{prefix}{section}"),
                "must be an object",
            ));
        }
    }
    for (runtime, entries) in raw["models"].as_object().into_iter().flatten() {
        if !entries.is_object() {
            return Err(invalid_key(
                &format!("{prefix}models.{runtime}"),
                "must be an object",
            ));
        }
        for (role, value) in entries.as_object().into_iter().flatten() {
            let key = format!("{prefix}models.{runtime}.{role}");
            if role == "windows" {
                if !value.as_object().is_some_and(|values| {
                    values.values().all(|v| v.as_u64().is_some_and(|n| n > 0))
                }) {
                    return Err(invalid_key(&key, "windows must be positive token counts"));
                }
            } else if role == "extra" {
                if !value
                    .as_array()
                    .is_some_and(|values| values.iter().all(Value::is_string))
                {
                    return Err(invalid_key(&key, "must be a list of model ids"));
                }
            } else {
                validate_model_record(value, &key)?;
            }
        }
    }
    for (runtime, value) in raw["context"].as_object().into_iter().flatten() {
        let key = format!("{prefix}context.{runtime}");
        if !value.is_object() {
            return Err(invalid_key(&key, "must be an object"));
        }
        if let Some(limit) = value.get("limit").filter(|value| !value.is_null()) {
            super::models::Limit::parse_value(limit)
                .map_err(|_| invalid_key(&format!("{key}.limit"), "invalid context limit"))?;
        }
        if value.get("limit_pct").is_some_and(|value| {
            !value.is_null() && !value.as_u64().is_some_and(|n| (1..=95).contains(&n))
        }) {
            return Err(invalid_key(
                &format!("{key}.limit_pct"),
                "must be 1–95 or null",
            ));
        }
    }
    for (tier, runtimes) in raw["tiers"].as_object().into_iter().flatten() {
        if !runtimes.is_object() {
            return Err(invalid_key(
                &format!("{prefix}tiers.{tier}"),
                "must be an object",
            ));
        }
        for (runtime, value) in runtimes.as_object().into_iter().flatten() {
            validate_model_record(value, &format!("{prefix}tiers.{tier}.{runtime}"))?;
        }
    }
    Ok(())
}

fn validate_model_record(value: &Value, key: &str) -> Result<(), ErrorRecord> {
    if !value.is_object() {
        return Err(invalid_key(key, "must be an object"));
    }
    for field in ["model", "effort", "provider"] {
        if value.get(field).is_some_and(|value| {
            !value.is_null() && !value.as_str().is_some_and(|value| !value.is_empty())
        }) {
            return Err(invalid_key(
                &format!("{key}.{field}"),
                "must be a nonempty string or null",
            ));
        }
    }
    Ok(())
}

pub(super) fn invalid_key(key: &str, message: &str) -> ErrorRecord {
    let mut failure = error("config_invalid", format!("{key}: {message}"));
    failure.details = json!({"path":null,"line":null,"key":key});
    failure
}

fn validate_terminal(value: &Value) -> Result<(), ErrorRecord> {
    if value.is_null() {
        return Ok(());
    }
    if !value.is_object() {
        return Err(invalid_key("terminal", "must be an object"));
    }
    if value
        .get("backend")
        .is_some_and(|backend| !matches!(backend.as_str(), Some("tmux" | "supervisor")))
    {
        return Err(invalid_key(
            "terminal.backend",
            "must be tmux or supervisor",
        ));
    }
    if let Some(units) = value.get("units") {
        let units = units
            .as_object()
            .ok_or_else(|| invalid_key("terminal.units", "must be an object"))?;
        if units.iter().any(|(unit, backend)| {
            !crate::units::valid_name(unit)
                || !matches!(backend.as_str(), Some("tmux" | "supervisor"))
        }) {
            return Err(invalid_key(
                "terminal.units",
                "requires valid unit names and tmux or supervisor backends",
            ));
        }
    }
    Ok(())
}
