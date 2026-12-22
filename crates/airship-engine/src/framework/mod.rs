pub mod commands;
pub mod hooks;
pub mod jobs;
mod merge;
pub mod publish;
pub mod queue;
mod template;
pub mod validate;

pub use template::render;

use airship_protocol::public::Warning;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const BLOCKS: &[&str] = &[
    "roles", "brief", "tiers", "refresh", "ticks", "status", "move", "skills", "settings",
    "requires",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Failure {
    pub code: String,
    pub message: String,
    pub hint: String,
}
impl Failure {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            hint: "airship framework validate; or airship framework use none".into(),
        }
    }
    fn invalid(message: impl Into<String>) -> Self {
        Self::new("framework_invalid", message)
    }
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Failure {}
type Result<T> = std::result::Result<T, Failure>;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum EntrySpec {
    Path(String),
    Builtin { builtin: String },
}
fn lane_kind() -> String {
    "lane".into()
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Role {
    #[serde(default = "lane_kind")]
    pub kind: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub run: Option<EntrySpec>,
    #[serde(default)]
    pub resolve: Option<EntrySpec>,
    #[serde(flatten)]
    pub fields: BTreeMap<String, Value>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Tier {
    #[serde(default)]
    pub effort: BTreeMap<String, String>,
    #[serde(default)]
    pub model: BTreeMap<String, String>,
    #[serde(rename = "use", default)]
    pub usage: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Setting {
    #[serde(rename = "type")]
    pub kind: String,
    pub default: Value,
    #[serde(flatten)]
    pub fields: BTreeMap<String, Value>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tick {
    pub id: String,
    pub exec: EntrySpec,
    pub every_minutes: f64,
    #[serde(default)]
    pub applies_to: Value,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Provenance {
    pub identity: String,
    pub directory: PathBuf,
}
#[derive(Clone, Debug)]
pub struct EntryPoint {
    pub builtin: Option<String>,
    pub path: PathBuf,
    pub directory: PathBuf,
    pub framework: String,
}
#[derive(Clone, Debug)]
pub struct Framework {
    pub document: Value,
    assets: BTreeMap<PathBuf, Vec<u8>>,
    repo_assets: BTreeMap<PathBuf, Vec<u8>>,
    pub identity: String,
    pub source: String,
    pub chain: Vec<Provenance>,
    pub provenance: BTreeMap<String, Provenance>,
    pub roles: BTreeMap<String, Role>,
    pub role_order: Vec<String>,
    pub tiers: BTreeMap<String, Tier>,
    pub tier_order: Vec<String>,
    pub settings: BTreeMap<String, Setting>,
    pub values: BTreeMap<String, Value>,
    pub ticks: Vec<Tick>,
    pub warnings: Vec<Warning>,
    pub failure: Option<Failure>,
}
impl Framework {
    pub fn entry_point(&self, pointer: &str) -> Result<Option<EntryPoint>> {
        let Some(value) = self
            .document
            .pointer(pointer)
            .filter(|value| !value.is_null())
        else {
            return Ok(None);
        };
        let spec: EntrySpec =
            serde_json::from_value(value.clone()).map_err(|e| Failure::invalid(e.to_string()))?;
        let origin = self
            .provenance
            .get(pointer)
            .ok_or_else(|| Failure::invalid("entry point has no declaring framework"))?;
        let (path, builtin) = match spec {
            EntrySpec::Path(path) => (origin.directory.join(path), None),
            EntrySpec::Builtin { builtin } => (PathBuf::new(), Some(builtin)),
        };
        Ok(Some(EntryPoint {
            path,
            builtin,
            directory: origin.directory.clone(),
            framework: self.identity.clone(),
        }))
    }
    pub fn validate(&self, context: &Value) -> Result<()> {
        validate::files_and_templates(self, &self.document, "", context)
    }
    pub fn read_text(&self, pointer: &str) -> Result<Option<String>> {
        let Some(entry) = self.entry_point(pointer)? else {
            return Ok(None);
        };
        if entry.builtin.is_some() {
            return Err(Failure::invalid("native entrypoint is not a text file"));
        }
        let bytes = match self.repo_assets.get(&entry.path) {
            Some(bytes) => bytes.clone(),
            None => match self.assets.get(&entry.path) {
                Some(bytes) if !entry.directory.is_dir() => bytes.clone(),
                _ => std::fs::read(&entry.path).map_err(|e| Failure::invalid(e.to_string()))?,
            },
        };
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|e| Failure::invalid(e.to_string()))
    }
    pub fn require_role(&self, name: &str) -> Result<&Role> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        self.roles.get(name).ok_or_else(|| {
            Failure::new("role_not_found", format!("unknown framework role: {name}"))
        })
    }
    pub fn require_tier(&self, name: &str) -> Result<&Tier> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        self.tiers.get(name).ok_or_else(|| {
            Failure::new("tier_not_found", format!("unknown framework tier: {name}"))
        })
    }
    pub fn setting_values(&self, values: &Value) -> Result<BTreeMap<String, Value>> {
        self.settings
            .iter()
            .map(|(key, setting)| {
                let value = values.get(key).unwrap_or(&setting.default);
                validate::setting(setting, value)?;
                Ok((key.clone(), value.clone()))
            })
            .collect()
    }
}

#[derive(Clone)]
pub struct Loader<'a> {
    pub home: &'a Path,
    pub core_version: &'a str,
    pub strict: bool,
    pub setting_overrides: Value,
    pub repo_overlay: Option<(PathBuf, Value)>,
    pub native_modes: BTreeSet<&'a str>,
    pub bundled: BTreeMap<&'a str, &'a [u8]>,
}
impl<'a> Loader<'a> {
    pub fn new(home: &'a Path) -> Self {
        Self {
            home,
            core_version: airship_protocol::VERSION,
            strict: false,
            setting_overrides: Value::Null,
            repo_overlay: None,
            native_modes: BTreeSet::new(),
            bundled: BTreeMap::new(),
        }
    }
    fn directory(&self, name: &str) -> Result<PathBuf> {
        if let Some(path) = publish::synchronized(self.home, name)? {
            return Ok(path);
        }
        if name.contains('/') {
            return Ok(PathBuf::from(name));
        }
        if !validate::name(name) {
            return Err(Failure::invalid(format!("invalid framework name: {name}")));
        }
        let user = self.home.join("frameworks").join(name);
        if matches!(name, "default" | "none") && user.is_dir() {
            return Err(Failure::invalid(format!(
                "reserved user framework name: {name}"
            )));
        }
        if user.is_dir() {
            Ok(user)
        } else {
            Ok(self.home.join("lib/frameworks").join(name))
        }
    }
    pub fn load(&self, name: &str, overrides: &Value) -> Result<Framework> {
        let mut layers = Vec::new();
        self.read_chain(name, &mut BTreeSet::new(), &mut layers)?;
        let mut document = json!({});
        let mut provenance = BTreeMap::new();
        let mut role_order = Vec::new();
        let mut tier_order = Vec::new();
        let mut hash = Sha256::new();
        let mut chain: Vec<Provenance> = Vec::new();
        let mut warnings = Vec::new();
        for (directory, mut value, source) in layers {
            if let Some(parent) = chain.last() {
                validate::base_paths(&mut value, &parent.directory)?;
            }
            let origin = Provenance {
                identity: format!(
                    "{}@{}",
                    value["name"].as_str().unwrap_or(""),
                    value["version"].as_str().unwrap_or("")
                ),
                directory,
            };
            if origin.directory.is_dir() {
                digest_directory(&origin.directory, &origin.directory, &mut hash)?;
            } else {
                let prefix = format!("{}/", value["name"].as_str().unwrap_or(""));
                for (path, bytes) in &self.bundled {
                    if let Some(relative) = path.strip_prefix(&prefix) {
                        hash.update(relative.as_bytes());
                        hash.update([0, 0, 0]);
                        hash.update(bytes);
                        hash.update([0]);
                    }
                }
            }
            validate::manifest(&value, self.core_version, self.strict, &mut warnings)?;
            if value["roles"]["$replace"] == true {
                role_order.clear();
            }
            if value["tiers"]["$replace"] == true || value["tiers"]["levels"]["$replace"] == true {
                tier_order.clear();
            }
            merge::apply(&mut document, &value, &origin, &mut provenance)?;
            merge::order(&mut role_order, &source, "roles", &document["roles"]);
            merge::order(
                &mut tier_order,
                &source,
                "tiers.levels",
                &document["tiers"]["levels"],
            );
            chain.push(origin);
        }
        if !overrides.is_null() {
            validate::overrides(overrides)?;
            hash.update(
                serde_json::to_vec(overrides).map_err(|e| Failure::invalid(e.to_string()))?,
            );
            let origin = Provenance {
                identity: "config".into(),
                directory: self.home.to_owned(),
            };
            if overrides["roles"]["$replace"] == true {
                role_order.clear();
            }
            if overrides["tiers"]["$replace"] == true
                || overrides["tiers"]["levels"]["$replace"] == true
            {
                tier_order.clear();
            }
            merge::apply(&mut document, overrides, &origin, &mut provenance)?;
            let source = overrides.to_string();
            merge::order(&mut role_order, &source, "roles", &document["roles"]);
            merge::order(
                &mut tier_order,
                &source,
                "tiers.levels",
                &document["tiers"]["levels"],
            );
        }
        let mut repo_assets = BTreeMap::new();
        if let Some((directory, overlay)) = &self.repo_overlay {
            repo_assets = validate::overlay(overlay, &document, directory)?;
            hash.update(overlay.to_string().as_bytes());
            for (path, bytes) in &repo_assets {
                hash.update(
                    path.strip_prefix(directory)
                        .map_err(|e| Failure::invalid(e.to_string()))?
                        .as_os_str()
                        .as_encoded_bytes(),
                );
                hash.update([0]);
                hash.update(bytes);
                hash.update([0]);
            }
            let origin = Provenance {
                identity: "repo".into(),
                directory: directory.clone(),
            };
            let mut overlay = overlay.clone();
            if let Some(roles) = overlay.get_mut("roles").and_then(Value::as_object_mut) {
                for role in roles.values_mut() {
                    role["$merge"] = Value::Bool(true);
                }
            }
            merge::apply(&mut document, &overlay, &origin, &mut provenance)?;
        }
        validate::resolved(&document)?;
        validate::entrypoints(
            &document,
            "",
            &provenance,
            &self.home.join("lib/frameworks"),
            &self.native_modes,
        )?;
        let settings: BTreeMap<String, Setting> = decode(&document["settings"], BTreeMap::new())?;
        let mut values = BTreeMap::new();
        if self
            .setting_overrides
            .as_object()
            .is_some_and(|object| object.keys().any(|key| !settings.contains_key(key)))
        {
            return Err(Failure::invalid("unknown framework setting"));
        }
        for (key, schema) in &settings {
            let value = self.setting_overrides.get(key).unwrap_or(&schema.default);
            validate::setting(schema, value)?;
            values.insert(key.clone(), value.clone());
        }
        if !self.setting_overrides.is_null() {
            hash.update(self.setting_overrides.to_string().as_bytes());
        }
        let identity = format!(
            "{}@{}+{}",
            document["name"].as_str().unwrap_or(""),
            document["version"].as_str().unwrap_or(""),
            hash.finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        let source = if name.contains('/') {
            "path"
        } else if self.home.join("frameworks").join(name).is_dir() {
            "user"
        } else {
            "builtin"
        }
        .into();
        Ok(Framework {
            roles: decode(&document["roles"], BTreeMap::new())?,
            tiers: decode(&document["tiers"]["levels"], BTreeMap::new())?,
            settings,
            values,
            ticks: decode(&document["ticks"]["checks"], Vec::new())?,
            assets: self
                .bundled
                .iter()
                .map(|(path, bytes)| (self.home.join("lib/frameworks").join(path), bytes.to_vec()))
                .collect(),
            repo_assets,
            document,
            identity,
            source,
            chain,
            provenance,
            role_order,
            tier_order,
            warnings,
            failure: None,
        })
    }
    pub fn active(&self, name: &str, overrides: &Value) -> Framework {
        if self.repo_overlay.is_some() {
            let mut base = self.clone();
            base.repo_overlay = None;
            let mut framework = base.active(name, overrides);
            if framework.failure.is_some() {
                return framework;
            }
            return match self.load(name, overrides) {
                Ok(framework) => framework,
                Err(failure) => {
                    framework.warnings.push(Warning {
                        code: failure.code,
                        message: failure.message,
                        hint: Some(failure.hint),
                    });
                    framework
                }
            };
        }
        match self.load(name, overrides) {
            Ok(framework) => framework,
            Err(failure) => Framework {
                document: json!({"api": 1, "name": "none", "version": "1.0.0"}),
                assets: BTreeMap::new(),
                repo_assets: BTreeMap::new(),
                identity: "none@1.0.0".into(),
                source: "builtin".into(),
                chain: Vec::new(),
                provenance: BTreeMap::new(),
                roles: BTreeMap::new(),
                role_order: Vec::new(),
                tiers: BTreeMap::new(),
                tier_order: Vec::new(),
                settings: BTreeMap::new(),
                values: BTreeMap::new(),
                ticks: Vec::new(),
                warnings: vec![Warning {
                    code: failure.code.clone(),
                    message: failure.message.clone(),
                    hint: Some(failure.hint.clone()),
                }],
                failure: Some(failure),
            },
        }
    }
    fn read_chain(
        &self,
        name: &str,
        visited: &mut BTreeSet<PathBuf>,
        layers: &mut Vec<(PathBuf, Value, String)>,
    ) -> Result<()> {
        let directory = self.directory(name)?;
        let embedded = !self.home.join("lib/frameworks").exists()
            && !directory.is_dir()
            && !name.contains('/')
            && self
                .bundled
                .contains_key(format!("{name}/framework.json").as_str());
        let directory = if embedded {
            directory
        } else {
            directory.canonicalize().map_err(|_| {
                Failure::new(
                    "framework_missing",
                    format!("framework '{name}' is missing"),
                )
            })?
        };
        if visited.len() >= 4 || !visited.insert(directory.clone()) {
            return Err(Failure::invalid(
                "framework parent cycle or chain depth exceeds four",
            ));
        }
        let mut source = if embedded {
            String::from_utf8(
                self.bundled
                    .get(format!("{name}/framework.json").as_str())
                    .ok_or_else(|| Failure::invalid("missing bundled manifest"))?
                    .to_vec(),
            )
            .map_err(|e| Failure::invalid(e.to_string()))?
        } else {
            std::fs::read_to_string(directory.join("framework.json"))
                .map_err(|e| Failure::invalid(e.to_string()))?
        };
        let mut value: Value =
            serde_json::from_str(&source).map_err(|e| Failure::invalid(e.to_string()))?;
        if !value.is_object() {
            return Err(Failure::invalid(format!(
                "{}: expected an object",
                directory.join("framework.json").display()
            )));
        }
        if let Some(parent) = value.get("extends").filter(|v| !v.is_null()) {
            let parent = parent
                .as_str()
                .ok_or_else(|| Failure::invalid("extends must be a name or path"))?;
            let parent = if parent.contains('/') && !Path::new(parent).is_absolute() {
                directory.join(parent).to_string_lossy().into_owned()
            } else {
                parent.into()
            };
            self.read_chain(&parent, visited, layers)?;
        }
        let mut role_keys = crate::config::object_keys(&source, "roles").unwrap_or_default();
        let mut tier_keys = crate::config::object_keys(&source, "tiers.levels").unwrap_or_default();
        for block in BLOCKS {
            if let Some(path) = value[*block].as_str() {
                let path = directory.join(path);
                let block_source =
                    std::fs::read_to_string(path).map_err(|e| Failure::invalid(e.to_string()))?;
                value[*block] = serde_json::from_str(&block_source)
                    .map_err(|e| Failure::invalid(e.to_string()))?;
                if *block == "roles" {
                    role_keys = crate::config::object_keys(
                        &format!("{{\"roles\":{block_source}}}"),
                        "roles",
                    )
                    .unwrap_or_default();
                }
                if *block == "tiers" {
                    tier_keys = crate::config::object_keys(
                        &format!("{{\"tiers\":{block_source}}}"),
                        "tiers.levels",
                    )
                    .unwrap_or_default();
                }
            }
        }
        let ordered = |keys: Vec<String>| {
            format!(
                "{{{}}}",
                keys.iter()
                    .map(|key| format!("{}:null", json!(key)))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        };
        source = format!(
            "{{\"roles\":{},\"tiers\":{{\"levels\":{}}}}}",
            ordered(role_keys),
            ordered(tier_keys)
        );
        layers.push((directory, value, source));
        Ok(())
    }
}
fn decode<T: serde::de::DeserializeOwned>(value: &Value, fallback: T) -> Result<T> {
    if value.is_null() {
        Ok(fallback)
    } else {
        serde_json::from_value(value.clone()).map_err(|e| Failure::invalid(e.to_string()))
    }
}
fn digest_directory(root: &Path, dir: &Path, hash: &mut Sha256) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut pending = vec![dir.to_owned()];
    let mut files = Vec::new();
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).map_err(|e| Failure::invalid(e.to_string()))? {
            let path = entry.map_err(|e| Failure::invalid(e.to_string()))?.path();
            let metadata =
                std::fs::symlink_metadata(&path).map_err(|e| Failure::invalid(e.to_string()))?;
            if metadata.file_type().is_symlink() {
                return Err(Failure::invalid("framework files must not be symlinks"));
            }
            if metadata.is_dir() {
                pending.push(path);
            } else if metadata.is_file() {
                files.push((path, metadata.permissions().mode() & 0o111 != 0));
            }
        }
    }
    files.sort_by(|(left, _), (right, _)| {
        left.as_os_str()
            .as_encoded_bytes()
            .cmp(right.as_os_str().as_encoded_bytes())
    });
    for (path, executable) in files {
        let relative = path
            .strip_prefix(root)
            .map_err(|e| Failure::invalid(e.to_string()))?;
        let bytes = std::fs::read(&path).map_err(|e| Failure::invalid(e.to_string()))?;
        hash.update(relative.as_os_str().as_encoded_bytes());
        hash.update([0, u8::from(executable), 0]);
        hash.update(bytes);
        hash.update([0]);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
