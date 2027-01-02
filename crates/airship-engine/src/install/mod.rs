pub mod manager;
mod publish;
pub mod recovery;
pub mod terminfo;
pub mod uninstall;

use crate::{
    config::{
        document::{self, Document},
        permissions::{Change, Mode},
    },
    operations::Authorization,
    paths::Paths,
    storage,
};
use airship_protocol::public::ErrorRecord;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::os::unix::fs::MetadataExt;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) use publish::{SCHEMA, apply, recover, recovery_identity};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Resource {
    pub path: String,
    pub bytes: Vec<u8>,
    pub executable: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Options {
    pub framework: Option<String>,
    pub permissions: Option<String>,
    pub confirmation: Option<String>,
    pub scheduler: Option<bool>,
    pub host_mode: bool,
    pub controller_id: Option<String>,
}

pub struct Request {
    pub authorization: Authorization,
    pub options: Options,
    pub resources: Vec<Resource>,
    pub terminfo: Vec<Resource>,
    pub user_home: PathBuf,
    pub executable: PathBuf,
    pub dry_run: bool,
    pub manager: std::sync::Arc<dyn manager::ServiceManager>,
    pub tmux_executable: Option<PathBuf>,
}

impl Request {
    pub(crate) fn bytes(&self) -> storage::Result<usize> {
        let size = serde_json::to_vec(&self.options)?.len()
            + self
                .resources
                .iter()
                .chain(self.terminfo.iter())
                .map(|r| r.path.len() + r.bytes.len())
                .sum::<usize>();
        if size > 4 * 1024 * 1024 {
            return Err(storage::Error::InvalidRequest("install_size"));
        }
        Ok(size)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub scheduler: bool,
    pub outside: Vec<Registration>,
    #[serde(default)]
    pub(crate) mutation: Option<Mutation>,
    #[serde(default)]
    pub(crate) migration: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Mutation {
    operation: String,
    principal: String,
    asker: String,
    policy_revision: u64,
    generation: String,
    transitions: Vec<crate::config::permissions::Transition>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Registration {
    pub path: PathBuf,
    pub digest: String,
    pub label: String,
}

pub fn state(home: &Path) -> storage::Result<Option<State>> {
    let path = home.join("state/control.sqlite3");
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(m) if !m.is_file() || m.file_type().is_symlink() => {
            return Err(storage::Error::InvalidRequest("install_database"));
        }
        Ok(_) => {}
    }
    let connection = crate::storage::open_connection(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='installation')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(None);
    }
    let value: Option<String> = connection
        .query_row(
            "SELECT content FROM installation WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    value
        .map(|v| serde_json::from_str(&v).map_err(Into::into))
        .transpose()
}

pub fn initial_host(home: &Path) -> Result<String, ErrorRecord> {
    let config = crate::config::Config::load(home)?;
    if config.host != "local" || !Document::load(home)?.controller {
        return Ok(config.host);
    }
    if let Some(target) = crate::transport::rename::pending_target(home)
        .map_err(|_| document::error("config_invalid", "controller rotation record unavailable"))?
    {
        return Ok(target);
    }
    #[cfg(target_os = "macos")]
    let hostname = {
        use sysctl::Sysctl;
        sysctl::Ctl::new("kern.hostname")
            .and_then(|ctl| ctl.value_string())
            .unwrap_or_default()
    };
    #[cfg(not(target_os = "macos"))]
    let hostname = fs::read_to_string("/etc/hostname").unwrap_or_default();
    let short = hostname
        .trim()
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut host = short
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>();
    host = host.trim_matches('-').chars().take(32).collect();
    if !crate::config::valid_id(&host)
        || [
            "local",
            "localhost",
            "mac",
            "macbook",
            "computer",
            "desktop",
        ]
        .contains(&host.as_str())
    {
        host = format!(
            "host-{}",
            crate::operations::random_hex(4)
                .map_err(|e| document::error("internal", e.to_string()))?
        );
    }
    let document = Document::load(home)?;
    let base = host.clone();
    let mut suffix = 2;
    while document.raw["hosts"].get(&host).is_some() {
        let ending = format!("-{suffix}");
        host = format!(
            "{}{}",
            base.chars().take(32 - ending.len()).collect::<String>(),
            ending
        );
        suffix += 1;
    }
    Ok(host)
}

pub fn controller_target(home: &Path, added: Option<&str>) -> Result<String, ErrorRecord> {
    let mut next = initial_host(home)?;
    let document = Document::load(home)?;
    let base = next.clone();
    let mut suffix = 2;
    while added == Some(next.as_str()) || document.raw["hosts"].get(&next).is_some() {
        let ending = format!("-{suffix}");
        next = format!(
            "{}{}",
            base.chars().take(32 - ending.len()).collect::<String>(),
            ending
        );
        suffix += 1;
    }
    Ok(next)
}

pub fn preview(
    home: &Path,
    host: &str,
    options: &Options,
    user_home: &Path,
    saved: Option<&State>,
) -> Result<Value, ErrorRecord> {
    let host = options.controller_id.as_deref().unwrap_or(host);
    validate(home, host, options, true)?;
    let scheduler = options
        .scheduler
        .unwrap_or(saved.is_none_or(|s| s.scheduler));
    let mut outside = if scheduler {
        definitions(user_home)
            .into_iter()
            .map(|(path, _)| path)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    outside.extend([
        user_home.join(".terminfo/x/xterm-ghostty"),
        user_home.join(".terminfo/78/xterm-ghostty"),
    ]);
    Ok(
        json!({"dry_run":true,"host":host,"scheduler":scheduler,"files_outside_home":outside,"terminfo":{"optional":true,"directory":user_home.join(".terminfo")}}),
    )
}

fn validate(
    home: &Path,
    host: &str,
    options: &Options,
    dry_run: bool,
) -> Result<Document, ErrorRecord> {
    let mut document = Document::load(home)?;
    if !document.controller {
        if !options.host_mode {
            return Err(document::error(
                "not_controller",
                "worker maintenance requires init --host-mode",
            ));
        }
        if options.framework.is_some() || options.permissions.is_some() {
            return Err(document::error(
                "not_controller",
                "worker settings are owned by the controller",
            ));
        }
        return Ok(document);
    }
    if options.host_mode {
        return Err(document::error(
            "invalid_value",
            "host mode requires a pushed worker document",
        ));
    }
    if document.raw["self"] == "local" && host != "local" {
        crate::config::identity::rename_document(&mut document.raw, host)?;
    }
    if document.raw.get("self").is_none() {
        document.raw["self"] = json!(host);
    }
    if document.raw.get("hosts").is_none() {
        document.raw["hosts"] = json!({host:{}});
    }
    if let Some(framework) = &options.framework {
        document.raw["framework"] = json!(framework);
    }
    if let Some(mode) = &options.permissions {
        let from = Mode::parse(
            document.raw["hosts"][host]["permissions"]["mode"]
                .as_str()
                .unwrap_or("ask"),
        )?;
        let to = Mode::parse(mode)?;
        Change {
            host,
            from,
            to,
            apply: None,
            confirmation: options.confirmation.as_deref(),
            dry_run,
        }
        .external_plan(&[])?;
        document.raw["hosts"][host]["permissions"]["mode"] = json!(to);
    }
    document::validate(&document.raw)?;
    Ok(document)
}

pub fn definitions(user_home: &Path) -> Vec<(PathBuf, &'static str)> {
    if cfg!(target_os = "macos") {
        vec![
            (
                user_home.join("Library/LaunchAgents/party.airship.service.plist"),
                "party.airship.service",
            ),
            (
                user_home.join("Library/LaunchAgents/party.airship.tmux.plist"),
                "party.airship.tmux",
            ),
        ]
    } else {
        vec![
            (
                user_home.join(".config/systemd/user/airship.service"),
                "airship.service",
            ),
            (
                user_home.join(".config/systemd/user/airship-tmux.service"),
                "airship-tmux.service",
            ),
        ]
    }
}

pub fn registered_hosting(
    paths: &Paths,
    socket: crate::host::tmux::Socket,
) -> storage::Result<Option<manager::NativeHostingManager>> {
    let Some(state) = state(paths.home())?.filter(|s| s.scheduler) else {
        return Ok(None);
    };
    let Some(registration) = state
        .outside
        .into_iter()
        .find(|r| r.label == "party.airship.tmux" || r.label == "airship-tmux.service")
    else {
        return Ok(None);
    };
    let backend = if cfg!(target_os = "macos") {
        manager::Backend::Launchd
    } else {
        manager::Backend::Systemd
    };
    Ok(Some(manager::NativeHostingManager {
        manager: manager::NativeManager::new(manager::OwnedDefinition {
            path: registration.path,
            digest: registration.digest,
            label: registration.label,
            uid: fs::metadata(paths.home())?.uid(),
            backend,
        }),
        socket,
        owner: if cfg!(target_os = "macos") {
            crate::host::tmux::RegisteredOwner::LaunchAgent
        } else {
            crate::host::tmux::RegisteredOwner::Systemd
        },
    }))
}

#[cfg(test)]
mod tests;

pub fn external_source(path: &Path, uid: u32) -> storage::Result<Option<Vec<u8>>> {
    publish::source(path, uid)
}

pub fn external_parents(path: &Path, create: bool) -> storage::Result<()> {
    publish::parents(path, create)
}

pub fn socket(paths: &Paths, user_home: &Path) -> Result<crate::host::tmux::Socket, ErrorRecord> {
    let document = Document::load(paths.home())?;
    let selected = std::env::var("AIRSHIP_TMUX_SOCKET")
        .ok()
        .or_else(|| document.raw["tmux"]["socket"].as_str().map(String::from));
    Ok(match selected {
        Some(value) if value.starts_with('/') => crate::host::tmux::Socket::Path(value.into()),
        Some(value) => crate::host::tmux::Socket::Name(value),
        None if user_home.join(".airship").canonicalize().ok().as_deref() == Some(paths.home()) => {
            crate::host::tmux::Socket::Name("airship".into())
        }
        None => crate::host::tmux::Socket::Name(crate::units::socket_name(paths)),
    })
}
