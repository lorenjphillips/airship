use super::*;
use crate::{
    host::tmux::{self, HostedBy, ManagedServer, RegisteredOwner},
    install::manager::{self, Backend},
    operations::random_hex,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostPlan {
    pub owner: String,
    pub path: Option<PathBuf>,
    pub label: Option<String>,
    pub content: Option<String>,
    pub socket: String,
    pub running: bool,
    pub pid: Option<u32>,
    pub hosted_by: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostingState {
    pub plan: HostPlan,
    pub pending: bool,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub actions: Vec<HostingAction>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostingAction {
    pub effect: HostingEffect,
    pub phase: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum HostingEffect {
    Manager {
        definition: manager::OwnedDefinition,
        action: manager::Action,
    },
    Publish,
    Retire {
        definition: manager::OwnedDefinition,
    },
}
#[derive(Clone, Copy)]
pub enum HostingChange {
    Prepare,
    Intent,
    Applied,
    Publish,
    Retire,
    Complete,
}

pub fn plan(
    owner: &str,
    app: Option<&Path>,
    user_home: &Path,
    paths: &Paths,
    tmux: &Path,
    socket: &Path,
) -> Result<HostPlan, ErrorRecord> {
    let invalid = |message: &str| crate::config::document::error("invalid_value", message);
    if !user_home.is_absolute() || !tmux.is_absolute() || !socket.is_absolute() {
        return Err(invalid("hosting paths must be absolute"));
    }
    if app.is_some() && owner != "app" {
        return Err(invalid("--app requires app hosting"));
    }
    let (path, label, backend, argv) = match owner {
        "cli" => {
            return Ok(HostPlan {
                owner: owner.into(),
                path: None,
                label: None,
                content: None,
                socket: String::new(),
                running: false,
                pid: None,
                hosted_by: None,
            });
        }
        "launchd" if cfg!(target_os = "macos") => (
            user_home.join("Library/LaunchAgents/party.airship.tmux.plist"),
            "party.airship.tmux",
            Backend::Launchd,
            vec![
                tmux.display().to_string(),
                "-S".into(),
                socket.display().to_string(),
                "-f".into(),
                "/dev/null".into(),
                "-D".into(),
            ],
        ),
        "systemd" if cfg!(target_os = "linux") => (
            user_home.join(".config/systemd/user/airship-tmux.service"),
            "airship-tmux.service",
            Backend::Systemd,
            vec![
                tmux.display().to_string(),
                "-S".into(),
                socket.display().to_string(),
                "-f".into(),
                "/dev/null".into(),
                "-D".into(),
            ],
        ),
        "app" if cfg!(target_os = "macos") => {
            let bundle = app
                .map(Path::to_owned)
                .unwrap_or_else(|| PathBuf::from("/Applications/Airship.app"));
            let bundle = bundle
                .canonicalize()
                .map_err(|_| invalid("copy Airship.app to Applications before rehosting"))?;
            let value = bundle.to_string_lossy();
            if value.starts_with("/Volumes/")
                || value.contains("/AppTranslocation/")
                || !bundle.ends_with("Airship.app")
            {
                return Err(invalid("copy Airship.app to Applications before rehosting"));
            }
            let executable = bundle.join("Contents/MacOS/Airship");
            if !executable.is_file() {
                return Err(invalid("app executable is missing"));
            }
            (
                user_home.join("Library/LaunchAgents/party.airship.app.tmux.plist"),
                "party.airship.app.tmux",
                Backend::Launchd,
                vec![executable.display().to_string(), "--tmux-server".into()],
            )
        }
        _ => return Err(invalid("hosting mode is unavailable on this platform")),
    };
    let content = manager::definition(backend, label, &argv, paths.home())
        .map_err(|failure| invalid(&failure.to_string()))?;
    Ok(HostPlan {
        owner: owner.into(),
        path: Some(path),
        label: Some(label.into()),
        content: Some(content),
        socket: String::new(),
        running: false,
        pid: None,
        hosted_by: None,
    })
}

pub fn hosting(connection: &Connection) -> storage::Result<Value> {
    let content: Option<String> = connection
        .query_row(
            "SELECT content FROM server_hosting WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    content
        .map(|content| serde_json::from_str(&content).map_err(Into::into))
        .transpose()
        .map(|value| value.unwrap_or(Value::Null))
}

pub(crate) fn apply(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    authorization: Authorization,
    plan: HostPlan,
    now: u64,
    dry_run: bool,
) -> storage::Result<Value> {
    let previous: Option<HostingState> = if hosting(connection)?.is_null() {
        None
    } else {
        Some(serde_json::from_value(hosting(connection)?)?)
    };
    if let Some(previous) = &previous {
        if previous.pending
            && (previous.plan.owner != plan.owner
                || previous.plan.path != plan.path
                || previous.plan.content != plan.content)
        {
            return Err(storage::Error::RevisionChanged);
        }
        if previous.pending && !previous.actions.is_empty() {
            return Ok(
                json!({"socket":plan.socket,"running":plan.running,"pid":plan.pid,"hosted_by":plan.hosted_by,"service":previous.plan.label,"rehost_pending":true,"desired_owner":previous.plan.owner,"files_outside_home":[],"files_pending":previous.plan.path.iter().collect::<Vec<_>>(),"dry_run":dry_run}),
            );
        }
    }
    let actions = prepare_actions(paths, &plan, previous.as_ref())?;
    if let (Some(path), Some(content), Some(label)) = (&plan.path, &plan.content, &plan.label) {
        files::publish(
            connection,
            paths,
            owner,
            files::Publication {
                path,
                content: content.as_bytes(),
                label,
            },
            &authorization.principal_key,
            now,
            true,
        )?;
    }
    let state = HostingState {
        pending: true,
        plan,
        revision: previous
            .map(|saved| {
                saved
                    .revision
                    .checked_add(1)
                    .ok_or(storage::Error::RevisionChanged)
            })
            .transpose()?
            .unwrap_or(0),
        actions,
    };
    if !dry_run {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute("INSERT INTO server_hosting VALUES(1,?1) ON CONFLICT(singleton) DO UPDATE SET content=excluded.content",[serde_json::to_string(&state)?])?;
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'server.rehost','tmux',1,'public',?2,?3)",params![random_hex(16)?,json!({"owner":state.plan.owner,"caller":authorization.principal_key}).to_string(),storage::db(now)?])?;
        transaction.commit()?;
    }
    Ok(
        json!({"socket":state.plan.socket,"running":state.plan.running,"pid":state.plan.pid,"hosted_by":state.plan.hosted_by,"service":state.plan.label,"rehost_pending":state.pending,"desired_owner":state.plan.owner,"files_outside_home":[],"files_pending":state.plan.path.iter().collect::<Vec<_>>(),"dry_run":dry_run}),
    )
}

pub async fn status(
    server: &ManagedServer,
    uid: u32,
    temporary: &Path,
    state: Value,
) -> tmux::Result<Value> {
    let temporary = temporary.to_owned();
    server.on_blocking_pool(move |server| {
        let running = server.read().running()?;
        let pid = if running { server.read().server_pid()? } else { None };
        let observed = match server.hosted_by()? {
            Some(HostedBy::Cli) => Some("cli"),
            Some(HostedBy::Registered(RegisteredOwner::App)) => Some("app"),
            Some(HostedBy::Registered(RegisteredOwner::LaunchAgent)) => Some("launchd"),
            Some(HostedBy::Registered(RegisteredOwner::Systemd)) => Some("systemd"),
            None => None,
        };
        let saved = if !state.is_null() { serde_json::from_value::<HostingState>(state).ok() } else { None };
        let verified_loaded = saved.as_ref().filter(|state|!state.pending).and_then(|state| {
            let definition=desired_definition(&state.plan,uid)?;
            let manager=manager::NativeManager::new(definition);
            let loaded=manager.inspect().ok()?;
            if !loaded.active || !loaded.definition_current {return None;}
            let owner_pid=loaded.pid?;
            let mut process=pid?;
            use crate::host::process::ProcessInspector;
            for _ in 0..32 {
                let inspected=crate::host::process::NativeProcessInspector.inspect(process).ok()?;
                if inspected.identity.uid!=uid {return None;}
                if process==owner_pid {return Some(state.plan.owner.clone());}
                if inspected.parent_pid==process || inspected.parent_pid<=1 {return None;}
                process=inspected.parent_pid;
            }
            None
        });
        let observed = verified_loaded.or_else(||observed.map(String::from)).or_else(||saved.as_ref().filter(|state|state.plan.pid==pid && pid.is_some()).and_then(|state|state.plan.hosted_by.clone()));
        let pending = saved.as_ref().is_some_and(|state|state.pending || running && observed.as_deref()!=Some(&state.plan.owner));
        Ok(json!({"version":server.read().version()?,"server":{"socket":server.socket().path(uid,&temporary),"running":running,"pid":pid,"hosted_by":observed,"service":saved.as_ref().and_then(|state|state.plan.label.clone()),"rehost_pending":pending},"watched":[]}))
    }).await
}

pub async fn ensure(server: &ManagedServer, dry_run: bool) -> tmux::Result<()> {
    if dry_run {
        return Ok(());
    }
    server.on_blocking_pool(|server| server.ensure()).await
}

pub fn desired_definition(plan: &HostPlan, uid: u32) -> Option<manager::OwnedDefinition> {
    Some(manager::OwnedDefinition {
        path: plan.path.clone()?,
        label: plan.label.clone()?,
        digest: manager::digest(plan.content.as_ref()?.as_bytes()),
        uid,
        backend: match plan.owner.as_str() {
            "app" | "launchd" => Backend::Launchd,
            "systemd" => Backend::Systemd,
            _ => return None,
        },
    })
}

pub(crate) fn transition(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    revision: u64,
    change: HostingChange,
    now: u64,
) -> storage::Result<Value> {
    let value = hosting(connection)?;
    let mut state: HostingState = serde_json::from_value(value)?;
    if !state.pending || state.revision != revision {
        return Err(storage::Error::RevisionChanged);
    }
    if matches!(change, HostingChange::Prepare) {
        if !state.actions.is_empty() {
            return Err(storage::Error::RevisionChanged);
        }
        state.actions = prepare_actions(paths, &state.plan, None)?;
    }
    let mut retired_path = None;
    let next = state
        .actions
        .iter_mut()
        .find(|action| action.phase != "applied");
    match (change, next) {
        (HostingChange::Prepare, _) => {}
        (HostingChange::Complete, None) => state.pending = false,
        (HostingChange::Intent, Some(action))
            if action.phase == "pending"
                && matches!(
                    &action.effect,
                    HostingEffect::Manager { .. } | HostingEffect::Retire { .. }
                ) =>
        {
            action.phase = "intent".into()
        }
        (HostingChange::Applied, Some(action))
            if matches!(&action.effect, HostingEffect::Manager { .. }) =>
        {
            action.phase = "applied".into()
        }
        (HostingChange::Publish, Some(action))
            if matches!(&action.effect, HostingEffect::Publish) =>
        {
            if let (Some(path), Some(content), Some(label)) =
                (&state.plan.path, &state.plan.content, &state.plan.label)
            {
                files::publish(
                    connection,
                    paths,
                    owner,
                    files::Publication {
                        path,
                        content: content.as_bytes(),
                        label,
                    },
                    "server-rehost",
                    now,
                    false,
                )?;
            }
            action.phase = "applied".into();
        }
        (HostingChange::Retire, Some(action)) => {
            let HostingEffect::Retire { definition } = &action.effect else {
                return Err(storage::Error::RevisionChanged);
            };
            if action.phase != "intent" {
                return Err(storage::Error::RevisionChanged);
            }
            retire_file(paths, owner, definition)?;
            retired_path = Some(definition.path.clone());
            action.phase = "applied".into();
        }
        _ => return Err(storage::Error::RevisionChanged),
    }
    state.revision = state
        .revision
        .checked_add(1)
        .ok_or(storage::Error::RevisionChanged)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(path) = retired_path {
        let record: Option<String> = transaction
            .query_row(
                "SELECT content FROM installation WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(record) = record {
            let mut installation: crate::install::State = serde_json::from_str(&record)?;
            installation.outside.retain(|record| record.path != path);
            transaction.execute(
                "UPDATE installation SET content=?1 WHERE singleton=1",
                [serde_json::to_string(&installation)?],
            )?;
        }
        transaction.execute(
            "DELETE FROM surface_files WHERE path=?1",
            [path.to_string_lossy().as_ref()],
        )?;
    }
    transaction.execute(
        "UPDATE server_hosting SET content=?1 WHERE singleton=1",
        [serde_json::to_string(&state)?],
    )?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'server.rehost_progress','tmux',?2,'public',?3,?4)",params![random_hex(16)?,storage::db(state.revision)?,json!({"pending":state.pending,"completed":state.actions.iter().filter(|action|action.phase=="applied").count()}).to_string(),storage::db(now)?])?;
    transaction.commit()?;
    serde_json::to_value(state).map_err(Into::into)
}

fn prepare_actions(
    paths: &Paths,
    plan: &HostPlan,
    previous: Option<&HostingState>,
) -> storage::Result<Vec<HostingAction>> {
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata(paths.home())?.uid();
    let mut definitions = crate::install::state(paths.home())?
        .unwrap_or_default()
        .outside
        .into_iter()
        .filter(|record| {
            [
                "party.airship.tmux",
                "party.airship.app.tmux",
                "airship-tmux.service",
            ]
            .contains(&record.label.as_str())
        })
        .map(|record| manager::OwnedDefinition {
            path: record.path,
            digest: record.digest,
            label: record.label,
            uid,
            backend: if cfg!(target_os = "macos") {
                Backend::Launchd
            } else {
                Backend::Systemd
            },
        })
        .collect::<Vec<_>>();
    if let Some(previous) = previous
        && let Some(definition) = desired_definition(&previous.plan, uid)
        && !definitions.iter().any(|old| old.label == definition.label)
    {
        definitions.push(definition);
    }
    let mut actions = Vec::new();
    for definition in definitions {
        for action in [manager::Action::Stop, manager::Action::Unregister] {
            actions.push(HostingAction {
                effect: HostingEffect::Manager {
                    definition: definition.clone(),
                    action,
                },
                phase: "pending".into(),
            });
        }
        if plan.path.as_ref() != Some(&definition.path) {
            actions.push(HostingAction {
                effect: HostingEffect::Retire { definition },
                phase: "pending".into(),
            });
        }
    }
    actions.push(HostingAction {
        effect: HostingEffect::Publish,
        phase: "pending".into(),
    });
    if let Some(definition) = desired_definition(plan, uid) {
        for action in [manager::Action::Register, manager::Action::Start] {
            actions.push(HostingAction {
                effect: HostingEffect::Manager {
                    definition: definition.clone(),
                    action,
                },
                phase: "pending".into(),
            });
        }
    }
    Ok(actions)
}

fn retire_file(
    paths: &Paths,
    owner: &OwnerLock,
    definition: &manager::OwnedDefinition,
) -> storage::Result<()> {
    use std::os::unix::fs::MetadataExt;
    owner.validate()?;
    crate::install::external_parents(&definition.path, false)?;
    let current = crate::install::external_source(&definition.path, definition.uid)?;
    if let Some(bytes) = current {
        if manager::digest(&bytes) != definition.digest {
            return Err(storage::Error::RevisionChanged);
        }
        let before = std::fs::symlink_metadata(&definition.path)?;
        owner.validate()?;
        if manager::digest(
            &crate::install::external_source(&definition.path, definition.uid)?
                .ok_or(storage::Error::RevisionChanged)?,
        ) != definition.digest
        {
            return Err(storage::Error::RevisionChanged);
        }
        let after = std::fs::symlink_metadata(&definition.path)?;
        if before.dev() != after.dev()
            || before.ino() != after.ino()
            || before.len() != after.len()
            || before.mtime() != after.mtime()
            || before.mtime_nsec() != after.mtime_nsec()
            || before.ctime() != after.ctime()
            || before.ctime_nsec() != after.ctime_nsec()
        {
            return Err(storage::Error::RevisionChanged);
        }
        std::fs::remove_file(&definition.path)?;
        std::fs::File::open(
            definition
                .path
                .parent()
                .ok_or(storage::Error::InvalidRequest("hosting_path"))?,
        )?
        .sync_all()?;
    }
    paths.validate()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tmux::{Client, Hosting, HostingManager, Socket};
    use std::{
        collections::BTreeMap,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };
    struct Manager(AtomicUsize);
    impl HostingManager for Manager {
        fn request_start(&self, _: RegisteredOwner, _: &Socket) -> tmux::Result<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(tmux::Error::HostingUnavailable)
        }
    }
    #[test]
    fn dry_ensure_never_invokes_an_injected_manager_or_executable()
    -> Result<(), Box<dyn std::error::Error>> {
        let manager = Arc::new(Manager(AtomicUsize::new(0)));
        let server = Client::new(
            PathBuf::from("/fixture/missing-tmux"),
            Socket::Path(PathBuf::from("/fixture/disposable.sock")),
            BTreeMap::new(),
        )?
        .managed_with_hosting(
            Hosting::Registered(RegisteredOwner::LaunchAgent),
            manager.clone(),
        );
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        runtime.block_on(ensure(&server, true))?;
        assert_eq!(manager.0.load(Ordering::SeqCst), 0);
        Ok(())
    }
}
