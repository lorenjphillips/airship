use super::{AdapterError, ReadAdapter, claude, codex};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub const VARIABLE: &str = "AIRSHIP_ACCOUNT";
const FILE: &str = "accounts.json";
const DEFAULT: &str = "default";

fn error(code: &str, message: impl Into<String>) -> AdapterError {
    AdapterError {
        code: code.into(),
        message: message.into(),
    }
}

fn io(failure: std::io::Error) -> AdapterError {
    error("internal", format!("account storage failed: {failure}"))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub runtime: String,
    pub name: String,
    pub home: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registry {
    #[serde(default)]
    pub accounts: Vec<Account>,
    #[serde(default)]
    pub default: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub signed_in: Option<bool>,
    pub email: Option<String>,
    pub plan: Option<String>,
}

pub fn id(runtime: &str, name: &str) -> String {
    format!("{runtime}:{name}")
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 24
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !name.starts_with('-')
}

pub fn of(runtime: &str, env: &BTreeMap<String, String>) -> String {
    env.get(VARIABLE)
        .filter(|value| {
            value
                .split_once(':')
                .is_some_and(|(owner, _)| owner == runtime)
        })
        .cloned()
        .unwrap_or_else(|| id(runtime, DEFAULT))
}

impl Registry {
    pub fn load(home: &Path) -> Result<Self, AdapterError> {
        match fs::read(home.join(FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| error("invalid_value", "accounts.json is not valid")),
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(failure) => Err(io(failure)),
        }
    }

    pub fn save(&self, home: &Path) -> Result<(), AdapterError> {
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|_| error("internal", "account serialization failed"))?;
        let staged = home.join(format!("{FILE}.{}.tmp", std::process::id()));
        let written = (|| {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&staged)?;
            file.write_all(&bytes)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            fs::rename(&staged, home.join(FILE))
        })();
        if written.is_err() {
            let _ = fs::remove_file(&staged);
        }
        written.map_err(io)
    }

    pub fn with_runtimes<'a>(mut self, runtimes: impl IntoIterator<Item = &'a str>) -> Self {
        for runtime in runtimes {
            let implicit = id(runtime, DEFAULT);
            if !self.accounts.iter().any(|account| account.id == implicit) {
                self.accounts.push(Account {
                    id: implicit.clone(),
                    runtime: runtime.into(),
                    name: DEFAULT.into(),
                    home: None,
                });
            }
            let chosen = self.default.get(runtime);
            if !chosen.is_some_and(|chosen| self.accounts.iter().any(|row| &row.id == chosen)) {
                self.default.insert(runtime.into(), implicit);
            }
        }
        self.accounts.sort_by(|left, right| {
            (&left.runtime, left.home.is_some(), &left.name).cmp(&(
                &right.runtime,
                right.home.is_some(),
                &right.name,
            ))
        });
        self
    }

    pub fn is_default(&self, account: &Account) -> bool {
        self.default.get(&account.runtime) == Some(&account.id)
    }

    pub fn get(&self, selector: &str) -> Result<&Account, AdapterError> {
        self.accounts
            .iter()
            .find(|account| account.id == selector)
            .ok_or_else(|| error("invalid_value", format!("no account {selector}")))
    }

    pub fn select(&self, runtime: &str, selector: Option<&str>) -> Result<&Account, AdapterError> {
        let wanted = match selector {
            Some(selector) if selector.contains(':') => selector.to_owned(),
            Some(name) => id(runtime, name),
            None => self
                .default
                .get(runtime)
                .cloned()
                .unwrap_or_else(|| id(runtime, DEFAULT)),
        };
        let account = self.get(&wanted)?;
        if account.runtime != runtime {
            return Err(error(
                "invalid_value",
                format!("account {wanted} belongs to another runtime"),
            ));
        }
        Ok(account)
    }

    pub fn add(
        &mut self,
        home: &Path,
        adapter: ReadAdapter,
        runtime: &str,
        name: &str,
        shared: &Path,
    ) -> Result<Account, AdapterError> {
        if !valid_name(name) || name == DEFAULT {
            return Err(error(
                "invalid_value",
                "account names use lowercase letters, digits and dashes, and cannot be default",
            ));
        }
        let account = Account {
            id: id(runtime, name),
            runtime: runtime.into(),
            name: name.into(),
            home: Some(home.join("accounts").join(runtime).join(name)),
        };
        if self.accounts.iter().any(|row| row.id == account.id) {
            return Err(error(
                "invalid_value",
                format!("account {} already exists", account.id),
            ));
        }
        let directory = account.home.as_deref().unwrap_or(home);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)
            .map_err(io)?;
        for entry in adapter.shared_entries() {
            let source = shared.join(entry);
            let target = directory.join(entry);
            if source.exists() && fs::symlink_metadata(&target).is_err() {
                std::os::unix::fs::symlink(&source, &target).map_err(io)?;
            }
        }
        self.accounts.push(account.clone());
        Ok(account)
    }

    pub fn set_default(&mut self, selector: &str) -> Result<Account, AdapterError> {
        let account = self.get(selector)?.clone();
        self.default
            .insert(account.runtime.clone(), account.id.clone());
        Ok(account)
    }

    pub fn remove(&mut self, home: &Path, selector: &str) -> Result<Account, AdapterError> {
        let account = self.get(selector)?.clone();
        let Some(directory) = &account.home else {
            return Err(error(
                "invalid_value",
                "the runtime default account cannot be removed",
            ));
        };
        self.accounts.retain(|row| row.id != account.id);
        if self.default.get(&account.runtime) == Some(&account.id) {
            self.default.remove(&account.runtime);
        }
        let parent = home.join("accounts").join(&account.runtime);
        let owned = valid_name(&account.name)
            && valid_name(&account.runtime)
            && *directory == parent.join(&account.name)
            && fs::canonicalize(home).is_ok_and(|root| {
                fs::canonicalize(&parent)
                    .is_ok_and(|actual| actual == root.join("accounts").join(&account.runtime))
            });
        if owned && fs::symlink_metadata(directory).is_ok_and(|metadata| metadata.is_dir()) {
            fs::remove_dir_all(directory).map_err(io)?;
        }
        Ok(account)
    }
}

pub fn apply(
    account: &Account,
    adapter: Option<ReadAdapter>,
    inherited: Option<String>,
    env: &mut BTreeMap<String, String>,
) {
    if account.home.is_some() {
        env.insert(VARIABLE.into(), account.id.clone());
    } else {
        env.remove(VARIABLE);
    }
    let Some(adapter) = adapter else {
        return;
    };
    env.extend(adapter.login_environment());
    let variable = adapter.home_variable();
    match (&account.home, inherited) {
        (Some(home), _) => {
            env.insert(variable.into(), home.display().to_string());
        }
        (None, Some(inherited)) => {
            env.insert(variable.into(), inherited);
        }
        (None, None) => {
            env.remove(variable);
        }
    }
}

impl ReadAdapter {
    pub fn config_home(self, env: &BTreeMap<String, String>) -> std::path::PathBuf {
        let (variable, directory) = match self {
            Self::Antigravity => ("GEMINI_HOME", ".gemini"),
            Self::Claude => ("CLAUDE_CONFIG_DIR", ".claude"),
            Self::Codex => ("CODEX_HOME", ".codex"),
        };
        env.get(variable)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::Path::new(env.get("HOME").map(String::as_str).unwrap_or_default())
                    .join(directory)
            })
    }

    pub fn login_environment(self) -> BTreeMap<String, String> {
        match self {
            Self::Antigravity => BTreeMap::from([
                ("AGY_ACP_FORCE_FILE_STORAGE".into(), "1".into()),
                ("AGY_CLI_DISABLE_AUTO_UPDATE".into(), "true".into()),
            ]),
            _ => BTreeMap::new(),
        }
    }

    pub fn home_variable(self) -> &'static str {
        match self {
            Self::Antigravity => "GEMINI_HOME",
            Self::Claude => "CLAUDE_CONFIG_DIR",
            Self::Codex => "CODEX_HOME",
        }
    }

    pub fn shared_entries(self) -> &'static [&'static str] {
        match self {
            Self::Antigravity => &[],
            Self::Claude => &[
                "settings.json",
                "CLAUDE.md",
                "skills",
                "plugins",
                "agents",
                "commands",
            ],
            Self::Codex => &["config.toml", "AGENTS.md", "skills", "rules", "plugins"],
        }
    }

    pub fn account_arguments(self, env: &BTreeMap<String, String>) -> Vec<String> {
        match self {
            Self::Codex
                if env.contains_key("CODEX_HOME")
                    && env
                        .get(VARIABLE)
                        .is_some_and(|account| !account.ends_with(":default")) =>
            {
                vec!["-c".into(), "cli_auth_credentials_store=\"file\"".into()]
            }
            _ => Vec::new(),
        }
    }

    pub fn login_home_arguments(self, home: &Path) -> Vec<String> {
        match self {
            Self::Antigravity => vec![format!("--gemini_dir={}", home.display())],
            _ => Vec::new(),
        }
    }

    pub fn login_arguments(self, named: bool) -> Vec<String> {
        match self {
            Self::Antigravity => vec!["login".into()],
            Self::Claude => vec!["auth".into(), "login".into()],
            Self::Codex if named => vec![
                "-c".into(),
                "cli_auth_credentials_store=\"file\"".into(),
                "login".into(),
                "--device-auth".into(),
            ],
            Self::Codex => vec!["login".into(), "--device-auth".into()],
        }
    }

    pub fn status_arguments(self, named: bool) -> Vec<String> {
        match self {
            Self::Antigravity => vec!["--help".into()],
            Self::Claude => vec!["auth".into(), "status".into(), "--json".into()],
            Self::Codex if named => vec![
                "-c".into(),
                "cli_auth_credentials_store=\"file\"".into(),
                "login".into(),
                "status".into(),
            ],
            Self::Codex => vec!["login".into(), "status".into()],
        }
    }

    pub fn stored_identity(self, home: &Path) -> Option<Identity> {
        match self {
            Self::Antigravity => Some(Identity::default()),
            Self::Claude => None,
            Self::Codex => {
                let path = home.join("auth.json");
                if fs::metadata(&path).is_ok_and(|metadata| metadata.len() > 1024 * 1024) {
                    return None;
                }
                match fs::read(&path) {
                    Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
                        .ok()
                        .map(|value| codex_identity(&value)),
                    Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {
                        Some(Identity {
                            signed_in: Some(false),
                            ..Identity::default()
                        })
                    }
                    Err(_) => None,
                }
            }
        }
    }

    pub fn probed_identity(self, exit: Option<i32>, stdout: &[u8], stderr: &[u8]) -> Identity {
        let signed_in = super::signin::status(self, exit, stdout, stderr);
        match self {
            Self::Antigravity => Identity::default(),
            Self::Claude => {
                let value: Value = serde_json::from_slice(stdout).unwrap_or(Value::Null);
                Identity {
                    signed_in,
                    email: bounded(&value["email"]),
                    plan: bounded(&value["subscriptionType"])
                        .or_else(|| bounded(&value["planTier"])),
                }
            }
            Self::Codex => Identity {
                signed_in,
                ..Identity::default()
            },
        }
    }

    pub fn recent_usage(self, home: &Path) -> Option<Value> {
        match self {
            Self::Antigravity => None,
            Self::Claude => None,
            Self::Codex => {
                let path = newest_rollout(&home.join("sessions"))?;
                let session = codex::session::metadata(&path)?["id"].as_str()?.to_owned();
                let snapshot = codex::usage::read_tail(&path, &session);
                (!snapshot.windows.is_empty()).then(|| snapshot.public())
            }
        }
    }

    pub fn carry_session(
        self,
        from: &Path,
        to: &Path,
        cwd: &Path,
        session: &str,
    ) -> Result<bool, AdapterError> {
        if from == to {
            return Ok(true);
        }
        match self {
            Self::Antigravity => Err(super::antigravity::unsupported()),
            Self::Claude => {
                if !claude::session::valid_id(session) {
                    return Err(error("invalid_value", "invalid session id"));
                }
                let key = claude::session::project_key(cwd)
                    .ok_or_else(|| error("invalid_value", "workspace is unavailable"))?;
                let relative = Path::new("projects").join(key);
                let transcript = relative.join(format!("{session}.jsonl"));
                if !from.join(&transcript).is_file() {
                    return Ok(false);
                }
                copy_file(&from.join(&transcript), &to.join(&transcript))?;
                let side = relative.join(session);
                if from.join(&side).is_dir() {
                    copy_tree(&from.join(&side), &to.join(&side), 0)?;
                }
                Ok(true)
            }
            Self::Codex => {
                if !codex::session::valid_id(session) {
                    return Err(error("invalid_value", "invalid session id"));
                }
                let Some(source) = find_rollout(&from.join("sessions"), session) else {
                    return Ok(false);
                };
                let relative = source
                    .strip_prefix(from)
                    .map_err(|_| error("internal", "rollout path left its home"))?;
                copy_rollout(&source, &to.join(relative))?;
                Ok(true)
            }
        }
    }
}

fn bounded(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty() && text.len() <= 256)
        .map(String::from)
}

fn codex_identity(auth: &Value) -> Identity {
    let present = |value: &Value| value.as_str().is_some_and(|text| !text.is_empty());
    let tokens = &auth["tokens"];
    let claims = tokens["id_token"]
        .as_str()
        .and_then(|token| token.split('.').nth(1))
        .and_then(base64url)
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or(Value::Null);
    let scoped = &claims["https://api.openai.com/auth"];
    let key = present(&auth["OPENAI_API_KEY"]);
    Identity {
        signed_in: Some(
            present(&tokens["access_token"]) || present(&tokens["refresh_token"]) || key,
        ),
        email: bounded(&claims["email"]),
        plan: bounded(&scoped["chatgpt_plan_type"]).or_else(|| key.then(|| "api-key".to_owned())),
    }
}

fn base64url(text: &str) -> Option<Vec<u8>> {
    if text.len() > 64 * 1024 {
        return None;
    }
    let mut output = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in text.bytes().filter(|byte| *byte != b'=') {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(output)
}

fn sorted(directory: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .take(4096)
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    entries.reverse();
    entries
}

fn rollouts(sessions: &Path) -> impl Iterator<Item = PathBuf> {
    sorted(sessions)
        .into_iter()
        .flat_map(|year| sorted(&year))
        .flat_map(|month| sorted(&month))
        .flat_map(|day| sorted(&day))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
        })
}

fn newest_rollout(sessions: &Path) -> Option<PathBuf> {
    rollouts(sessions).next()
}

fn find_rollout(sessions: &Path, session: &str) -> Option<PathBuf> {
    let suffix = format!("-{session}.jsonl");
    rollouts(sessions).take(20_000).find(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(&suffix))
    })
}

fn copy_file(source: &Path, target: &Path) -> Result<(), AdapterError> {
    let parent = target
        .parent()
        .ok_or_else(|| error("internal", "session target has no directory"))?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(io)?;
    let staged = parent.join(format!(".airship-carry-{}", std::process::id()));
    let copied = fs::copy(source, &staged).and_then(|_| fs::rename(&staged, target));
    if copied.is_err() {
        let _ = fs::remove_file(&staged);
    }
    copied.map_err(io)
}

fn copy_rollout(source: &Path, target: &Path) -> Result<(), AdapterError> {
    use std::io::{BufRead, Write};
    let parent = target
        .parent()
        .ok_or_else(|| error("internal", "session target has no directory"))?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(io)?;
    let staged = parent.join(format!(".airship-carry-{}", std::process::id()));
    let copied = (|| {
        let mut reader = std::io::BufReader::new(fs::File::open(source)?);
        let mut writer = std::io::BufWriter::new(
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&staged)?,
        );
        let mut line = Vec::new();
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            let needle = b"\"rate_limits\"";
            let record = line
                .windows(needle.len())
                .any(|window| window == needle)
                .then(|| serde_json::from_slice::<Value>(&line).ok())
                .flatten()
                .filter(|record| {
                    record["type"] == "event_msg"
                        && record["payload"]["type"] == "token_count"
                        && !record["payload"]["rate_limits"].is_null()
                });
            match record {
                Some(mut record) => {
                    record["payload"]["rate_limits"] = Value::Null;
                    serde_json::to_writer(&mut writer, &record)?;
                    if line.ends_with(b"\n") {
                        writer.write_all(b"\n")?;
                    }
                }
                None => writer.write_all(&line)?,
            }
        }
        writer.flush()?;
        fs::rename(&staged, target)
    })();
    if copied.is_err() {
        let _ = fs::remove_file(&staged);
    }
    copied.map_err(io)
}

fn copy_tree(source: &Path, target: &Path, depth: usize) -> Result<(), AdapterError> {
    if depth > 8 {
        return Ok(());
    }
    for entry in fs::read_dir(source).map_err(io)?.take(10_000) {
        let entry = entry.map_err(io)?;
        let kind = entry.file_type().map_err(io)?;
        let destination = target.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &destination, depth + 1)?;
        } else if kind.is_file() {
            copy_file(&entry.path(), &destination)?;
        }
    }
    Ok(())
}

pub fn exhausted_until(usage: &Value, now: f64) -> Option<f64> {
    let future = |value: &Value| value.as_f64().filter(|reset| *reset > now);
    let full = usage["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|window| {
            window["used_percent"]
                .as_f64()
                .is_some_and(|used| used >= 100.0)
        })
        .filter_map(|window| future(&window["resets_at"]))
        .fold(None, |latest: Option<f64>, reset| {
            Some(latest.map_or(reset, |latest| latest.max(reset)))
        });
    full.or_else(|| future(&usage["limit_until"]))
}

pub fn windows(usage: &Value, now: f64) -> Vec<Value> {
    usage["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|window| {
            let minutes = window["window_minutes"].as_u64();
            let label = match minutes {
                Some(300) => "5h".to_owned(),
                Some(10080) => "7d".to_owned(),
                Some(minutes) if minutes % 1440 == 0 => format!("{}d", minutes / 1440),
                Some(minutes) if minutes % 60 == 0 => format!("{}h", minutes / 60),
                Some(minutes) => format!("{minutes}m"),
                None => window["id"].as_str()?.to_owned(),
            };
            let reset = window["resets_at"].as_f64();
            let expired = reset.is_some_and(|reset| reset <= now);
            let observed = window["observed_at"]
                .as_f64()
                .or_else(|| usage["observed_at"].as_f64())
                .filter(|observed| observed.is_finite() && *observed > 0.0);
            let state = match observed {
                _ if expired => "reset_passed",
                None => "unknown",
                Some(observed) if observed > now + 60.0 || observed + 900.0 < now => "stale",
                Some(_) => "fresh",
            };
            Some(json!({
                "id": label,
                "used_percent": if expired { json!(0.0) } else { window["used_percent"].clone() },
                "resets_at": reset.filter(|_| !expired).map(|reset| reset as i64),
                "window_minutes": minutes,
                "observed_at": observed.map(|observed| observed as i64),
                "state": state,
            }))
        })
        .collect()
}

pub fn limit(data: &Value, account: &str, now: f64) -> Option<Value> {
    let until = exhausted_until(&data["usage"], now);
    let flagged = data["limit"]["at"].is_number();
    if until.is_none() && !flagged {
        return None;
    }
    let until = until.map(|until| until as i64);
    Some(json!({
        "kind": "limit",
        "text": format!("{account} reached its usage limit"),
        "options": [],
        "fingerprint": format!("limit:{account}:{}", until.unwrap_or_default()),
        "since": data["limit"]["at"].as_i64().unwrap_or(now as i64),
        "source": "usage",
        "until": until,
        "account": account,
    }))
}

#[cfg(test)]
#[path = "accounts_tests.rs"]
mod tests;

pub fn status_args(adapter: ReadAdapter) -> &'static [&'static str] {
    match adapter {
        ReadAdapter::Antigravity => &["--help"],
        ReadAdapter::Claude => &["auth", "status", "--json"],
        ReadAdapter::Codex => &["login", "status"],
    }
}

pub(super) fn trust_config(adapter: ReadAdapter, env: &BTreeMap<String, String>) -> PathBuf {
    match adapter {
        ReadAdapter::Antigravity => adapter
            .config_home(env)
            .join("antigravity-cli/settings.json"),
        ReadAdapter::Claude => env
            .get("CLAUDE_CONFIG_DIR")
            .map(|path| Path::new(path).join(".claude.json"))
            .unwrap_or_else(|| {
                Path::new(env.get("HOME").map(String::as_str).unwrap_or("")).join(".claude.json")
            }),
        ReadAdapter::Codex => adapter.config_home(env).join("config.toml"),
    }
}
