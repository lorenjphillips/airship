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
    if let (Some(path), Some(content), Some(label)) = (&plan.path, &plan.content, &plan.label) {
        files::publish(
            connection,
            paths,
            owner,
            path,
            content.as_bytes(),
            label,
            &authorization.principal_key,
            now,
            dry_run,
        )?;
    }
    let state = HostingState {
        pending: true,
        plan,
    };
    if !dry_run {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute("INSERT INTO server_hosting VALUES(1,?1) ON CONFLICT(singleton) DO UPDATE SET content=excluded.content",[serde_json::to_string(&state)?])?;
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'server.rehost','tmux',1,'public',?2,?3)",params![random_hex(16)?,json!({"owner":state.plan.owner,"caller":authorization.principal_key}).to_string(),storage::db(now)?])?;
        transaction.commit()?;
    }
    Ok(
        json!({"socket":state.plan.socket,"running":state.plan.running,"pid":state.plan.pid,"hosted_by":state.plan.hosted_by,"service":state.plan.label,"rehost_pending":state.pending,"desired_owner":state.plan.owner,"files_outside_home":state.plan.path.iter().collect::<Vec<_>>(),"dry_run":dry_run}),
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
        let observed = observed.map(String::from).or_else(||saved.as_ref().filter(|state|state.plan.pid==pid && pid.is_some()).and_then(|state|state.plan.hosted_by.clone()));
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
