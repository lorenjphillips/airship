use crate::host::tmux::{self, HostingManager, RegisteredOwner, Socket};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Backend {
    Launchd,
    Systemd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Register,
    Start,
    Stop,
    Unregister,
    Quiesce,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OwnedDefinition {
    pub path: PathBuf,
    pub digest: String,
    pub label: String,
    pub uid: u32,
    pub backend: Backend,
}

impl OwnedDefinition {
    pub(crate) fn validate(&self) -> io::Result<()> {
        self.content().map(|_| ())
    }
    fn content(&self) -> io::Result<Vec<u8>> {
        let metadata = fs::symlink_metadata(&self.path)?;
        let label_valid = match self.backend {
            Backend::Launchd => {
                self.label.starts_with("party.airship.")
                    && self
                        .label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-')
            }
            Backend::Systemd => {
                ["airship.service", "airship-tmux.service"].contains(&self.label.as_str())
            }
        };
        if !self.path.is_absolute()
            || !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.uid() != self.uid
            || metadata.nlink() != 1
            || metadata.mode() & 0o022 != 0
            || !label_valid
            || metadata.len() > 1024 * 1024
        {
            return Err(io::Error::other("service definition ownership changed"));
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(&self.path)?;
        let opened = file.metadata()?;
        if opened.dev() != metadata.dev() || opened.ino() != metadata.ino() {
            return Err(io::Error::other("service definition identity changed"));
        }
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 1024 * 1024 || digest(&bytes) != self.digest {
            return Err(io::Error::other("service definition ownership changed"));
        }
        Ok(bytes)
    }
}

pub fn digest(bytes: &[u8]) -> String {
    format!(
        "sha256:{}",
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inspection {
    pub loaded: bool,
    pub enabled: bool,
    pub active: bool,
    pub pid: Option<u32>,
    pub definition_current: bool,
    pub loaded_path: Option<PathBuf>,
    pub owner_uid: Option<u32>,
}

pub struct CommandOutput {
    pub success: bool,
    pub text: String,
}

pub trait CommandRunner: Send + Sync {
    fn run(&self, executable: &Path, arguments: &[OsString]) -> io::Result<()>;
    fn inspect(&self, _: &Path, _: &[OsString]) -> io::Result<CommandOutput> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "manager inspection unavailable",
        ))
    }
}

pub struct NativeRunner;

impl CommandRunner for NativeRunner {
    fn inspect(&self, executable: &Path, arguments: &[OsString]) -> io::Result<CommandOutput> {
        use std::os::unix::fs::DirBuilderExt;
        refuse_test_services()?;
        let directory = std::env::temp_dir().join(format!(
            "airship-manager-{}",
            crate::operations::random_hex(16).map_err(io::Error::other)?
        ));
        fs::DirBuilder::new().mode(0o700).create(&directory)?;
        let result = (|| {
            let path = directory.join("output");
            let file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)?;
            let mut child = Command::new(executable)
                .args(arguments)
                .env("LC_ALL", "C")
                .stdin(Stdio::null())
                .stdout(file.try_clone()?)
                .stderr(file)
                .spawn()?;
            let deadline = Instant::now() + Duration::from_secs(10);
            let status = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status,
                    Ok(None)
                        if Instant::now() < deadline
                            && fs::metadata(&path)
                                .is_ok_and(|metadata| metadata.len() <= 65536) =>
                    {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    result => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(result.err().unwrap_or_else(|| {
                            io::Error::other("manager inspection exceeded bounds")
                        }));
                    }
                }
            };
            let mut bytes = Vec::new();
            fs::File::open(path)?.take(65537).read_to_end(&mut bytes)?;
            if bytes.len() > 65536 {
                return Err(io::Error::other("manager inspection exceeded bounds"));
            }
            Ok(CommandOutput {
                success: status.success(),
                text: String::from_utf8(bytes).map_err(io::Error::other)?,
            })
        })();
        let cleanup = fs::remove_dir_all(&directory);
        match result {
            Ok(value) => {
                cleanup?;
                Ok(value)
            }
            Err(error) => Err(error),
        }
    }
    fn run(&self, executable: &Path, arguments: &[OsString]) -> io::Result<()> {
        refuse_test_services()?;
        let mut child = Command::new(executable)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return if status.success() {
                        Ok(())
                    } else {
                        Err(io::Error::other("native service manager failed"))
                    };
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(result.err().unwrap_or_else(|| {
                        io::Error::new(io::ErrorKind::TimedOut, "native service manager deadline")
                    }));
                }
            }
        }
    }
}

pub fn refuse_test_services() -> io::Result<()> {
    if std::env::var("AIRSHIP_TEST_NO_SERVICES").is_ok_and(|value| value == "1")
        || std::env::var("AIRSHIP_TEST").is_ok_and(|value| value == "1")
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "native service mutations are disabled in test mode",
        ));
    }
    Ok(())
}

pub struct NativeManager {
    pub definition: OwnedDefinition,
    runner: Arc<dyn CommandRunner>,
}

impl NativeManager {
    pub fn new(definition: OwnedDefinition) -> Self {
        Self {
            definition,
            runner: Arc::new(NativeRunner),
        }
    }

    pub fn with_runner(definition: OwnedDefinition, runner: Arc<dyn CommandRunner>) -> Self {
        Self { definition, runner }
    }

    pub fn inspect(&self) -> io::Result<Inspection> {
        refuse_test_services()?;
        let content = self.definition.content()?;
        let definition = &self.definition;
        let (executable, arguments): (PathBuf, Vec<OsString>) = match definition.backend {
            Backend::Launchd => ("/bin/launchctl".into(), vec!["print".into(), format!("gui/{}/{}",definition.uid,definition.label).into()]),
            Backend::Systemd => ("/usr/bin/systemctl".into(), vec!["--user".into(),"show".into(),"--property=LoadState,FragmentPath,ActiveState,MainPID,UnitFileState,NeedDaemonReload,DropInPaths,Transient".into(),definition.label.clone().into()]),
        };
        let output = self.runner.inspect(&executable, &arguments)?;
        if definition.backend == Backend::Launchd && output.success {
            verify_launchd_arguments(&content, &output.text)?;
        }
        parse_inspection(definition, output)
    }

    pub fn apply(&self, action: Action) -> io::Result<()> {
        refuse_test_services()?;
        self.definition.validate()?;
        if action == Action::Register && self.definition.backend == Backend::Launchd {
            self.runner.run(
                Path::new("/bin/launchctl"),
                &[
                    "enable".into(),
                    format!("gui/{}/{}", self.definition.uid, self.definition.label).into(),
                ],
            )?;
        }
        let (executable, arguments) = self.command(action);
        self.runner.run(&executable, &arguments)
    }

    fn command(&self, action: Action) -> (PathBuf, Vec<OsString>) {
        let definition = &self.definition;
        match definition.backend {
            Backend::Launchd => {
                let domain = format!("gui/{}", definition.uid);
                let service = format!("{domain}/{}", definition.label);
                let args = match action {
                    Action::Register => vec![
                        "bootstrap".into(),
                        domain.into(),
                        definition.path.as_os_str().into(),
                    ],
                    Action::Start => vec!["kickstart".into(), service.into()],
                    Action::Quiesce => vec!["disable".into(), service.into()],
                    Action::Stop | Action::Unregister => vec!["bootout".into(), service.into()],
                };
                ("/bin/launchctl".into(), args)
            }
            Backend::Systemd => {
                let operation = match action {
                    Action::Register => "enable",
                    Action::Start => "start",
                    Action::Stop => "stop",
                    Action::Unregister | Action::Quiesce => "disable",
                };
                (
                    "/usr/bin/systemctl".into(),
                    vec![
                        "--user".into(),
                        operation.into(),
                        definition.label.clone().into(),
                    ],
                )
            }
        }
    }
}

pub struct NativeHostingManager {
    pub manager: NativeManager,
    pub socket: Socket,
    pub owner: RegisteredOwner,
}

impl HostingManager for NativeHostingManager {
    fn current_pid(&self, owner: RegisteredOwner, socket: &Socket) -> tmux::Result<Option<u32>> {
        if owner != self.owner || socket != &self.socket {
            return Err(tmux::Error::HostingUnavailable);
        }
        let observed = self.manager.inspect().map_err(tmux::Error::Io)?;
        if !observed.loaded
            || !observed.active
            || !observed.definition_current
            || observed.loaded_path.as_ref() != Some(&self.manager.definition.path)
            || observed.owner_uid != Some(self.manager.definition.uid)
        {
            return Err(tmux::Error::HostingUnavailable);
        }
        Ok(observed.pid)
    }

    fn request_start(&self, owner: RegisteredOwner, socket: &Socket) -> tmux::Result<()> {
        refuse_test_services().map_err(tmux::Error::Io)?;
        let expected_backend = match owner {
            RegisteredOwner::App | RegisteredOwner::LaunchAgent => Backend::Launchd,
            RegisteredOwner::Systemd => Backend::Systemd,
        };
        let expected_label = match owner {
            RegisteredOwner::App => "party.airship.app.tmux",
            RegisteredOwner::LaunchAgent => "party.airship.tmux",
            RegisteredOwner::Systemd => "airship-tmux.service",
        };
        if self.owner != owner
            || socket != &self.socket
            || self.manager.definition.backend != expected_backend
            || self.manager.definition.label != expected_label
        {
            return Err(tmux::Error::HostingUnavailable);
        }
        self.manager.apply(Action::Start).map_err(tmux::Error::Io)
    }
}

pub fn definition(
    backend: Backend,
    label: &str,
    argv: &[String],
    home: &Path,
) -> io::Result<String> {
    if argv.is_empty()
        || !Path::new(&argv[0]).is_absolute()
        || !home.is_absolute()
        || argv.iter().any(|value| value.chars().any(char::is_control))
        || home
            .to_str()
            .is_none_or(|home| home.chars().any(char::is_control))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid service arguments",
        ));
    }
    match backend {
        Backend::Launchd => {
            if ![
                "party.airship.service",
                "party.airship.tmux",
                "party.airship.app.tmux",
            ]
            .contains(&label)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid service label",
                ));
            }
            let arguments: String = argv
                .iter()
                .map(|value| format!("<string>{}</string>", xml(value)))
                .collect();
            Ok(format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>Label</key><string>{label}</string><key>ProgramArguments</key><array>{arguments}</array><key>EnvironmentVariables</key><dict><key>AIRSHIP_HOME</key><string>{}</string><key>PATH</key><string>{}</string></dict><key>RunAtLoad</key><true/><key>KeepAlive</key><true/><key>AbandonProcessGroup</key><true/></dict></plist>\n",
                xml(&home.to_string_lossy()),
                xml(&service_path())
            ))
        }
        Backend::Systemd => {
            if !["airship.service", "airship-tmux.service"].contains(&label) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid service label",
                ));
            }
            let arguments = argv
                .iter()
                .map(|value| systemd(value))
                .collect::<Vec<_>>()
                .join(" ");
            Ok(format!(
                "[Unit]\nDescription=Airship service\n\n[Service]\nType=simple\nExecStart={arguments}\nEnvironment={}\nEnvironment={}\nKillMode=process\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
                systemd_environment(&format!("AIRSHIP_HOME={}", home.display())),
                systemd_environment(&format!("PATH={}", service_path()))
            ))
        }
    }
}

/// Service managers start jobs with a bare PATH, which would hide tmux and the runtimes.
/// Fixed for a given user so that a definition's digest stays reproducible.
fn service_path() -> String {
    let mut entries = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        entries.push(Path::new(&home).join(".local/bin").display().to_string());
    }
    entries.extend(
        [
            "/opt/homebrew/bin",
            "/opt/homebrew/sbin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
        ]
        .map(String::from),
    );
    entries.join(":")
}

fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
fn systemd(value: &str) -> String {
    systemd_environment(value).replace('$', "$$")
}

fn systemd_environment(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counter(AtomicUsize);
    impl CommandRunner for Counter {
        fn run(&self, _: &Path, _: &[OsString]) -> io::Result<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn service_definitions_preserve_units_and_escape_arguments() -> io::Result<()> {
        let argv = vec![
            "/fixture/bin/airship".into(),
            "service".into(),
            "run".into(),
            "space <quote> %x $value".into(),
        ];
        let launchd = definition(
            Backend::Launchd,
            "party.airship.service",
            &argv,
            Path::new("/fixture/state"),
        )?;
        assert!(launchd.contains("<key>AbandonProcessGroup</key><true/>"));
        assert!(launchd.contains("space &lt;quote&gt;"));
        let systemd = definition(
            Backend::Systemd,
            "airship.service",
            &argv,
            Path::new("/fixture/state"),
        )?;
        assert!(launchd.contains("<key>PATH</key>") && launchd.contains("/opt/homebrew/bin"));
        assert!(systemd.contains("KillMode=process"));
        assert!(systemd.contains("Environment=\"PATH="));
        assert!(systemd.contains("%%x $$value"));
        assert!(!systemd.contains("ExecStop="));
        Ok(())
    }

    #[test]
    fn test_mode_refuses_all_native_mutations_before_runner_or_file_access() {
        assert_eq!(
            std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref(),
            Ok("1")
        );
        let runner = Arc::new(Counter(AtomicUsize::new(0)));
        let definition = OwnedDefinition {
            path: "/fixture/missing.service".into(),
            digest: String::new(),
            label: "airship.service".into(),
            uid: 0,
            backend: Backend::Systemd,
        };
        let manager = NativeManager::with_runner(definition, runner.clone());
        for action in [
            Action::Register,
            Action::Start,
            Action::Stop,
            Action::Unregister,
            Action::Quiesce,
        ] {
            assert_eq!(
                manager.apply(action).err().map(|e| e.kind()),
                Some(io::ErrorKind::PermissionDenied)
            );
        }
        let hosting = NativeHostingManager {
            manager,
            socket: Socket::Name("fixture".into()),
            owner: RegisteredOwner::Systemd,
        };
        assert!(
            hosting
                .request_start(RegisteredOwner::Systemd, &Socket::Name("fixture".into()))
                .is_err()
        );
        assert_eq!(runner.0.load(Ordering::SeqCst), 0);
    }
}

pub trait ServiceManager: Send + Sync {
    fn inspect(&self, _: &OwnedDefinition) -> io::Result<Inspection> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "manager inspection unavailable",
        ))
    }
    fn preflight(&self) -> io::Result<()>;
    fn request(&self, definition: OwnedDefinition, action: Action) -> io::Result<()>;
}
pub struct NativeServiceManager;
impl ServiceManager for NativeServiceManager {
    fn inspect(&self, definition: &OwnedDefinition) -> io::Result<Inspection> {
        NativeManager::new(definition.clone()).inspect()
    }
    fn preflight(&self) -> io::Result<()> {
        refuse_test_services()
    }
    fn request(&self, definition: OwnedDefinition, action: Action) -> io::Result<()> {
        NativeManager::new(definition).apply(action)
    }
}

pub fn activate(
    state: &super::State,
    uid: u32,
    manager: &dyn ServiceManager,
    tmux_running: bool,
) -> io::Result<bool> {
    if !state.scheduler {
        return Ok(false);
    }
    manager.preflight()?;
    let mut deferred = false;
    let mut registrations = state
        .outside
        .iter()
        .filter(|r| {
            [
                "party.airship.tmux",
                "party.airship.app.tmux",
                "party.airship.service",
                "airship-tmux.service",
                "airship.service",
            ]
            .contains(&r.label.as_str())
        })
        .collect::<Vec<_>>();
    registrations.sort_by_key(|r| !r.label.contains("tmux"));
    for registration in registrations {
        if registration.label.contains("tmux") && tmux_running {
            deferred = true;
            continue;
        }
        let definition = OwnedDefinition {
            path: registration.path.clone(),
            digest: registration.digest.clone(),
            label: registration.label.clone(),
            uid,
            backend: if cfg!(target_os = "macos") {
                Backend::Launchd
            } else {
                Backend::Systemd
            },
        };
        definition.validate()?;
        manager.request(definition.clone(), Action::Register)?;
        if registration.label == "party.airship.service" || registration.label == "airship.service"
        {
            manager.request(definition, Action::Start)?;
        }
    }
    Ok(deferred)
}

fn parse_inspection(definition: &OwnedDefinition, output: CommandOutput) -> io::Result<Inspection> {
    let invalid = || io::Error::other("loaded service ownership cannot be verified");
    match definition.backend {
        Backend::Launchd => {
            if !output.success {
                if output.text.lines().any(|line| {
                    line.contains("Could not find service")
                        && line.contains(&format!("\"{}\"", definition.label))
                }) {
                    return Ok(Inspection::default());
                }
                return Err(invalid());
            }
            let property = |key: &str| {
                output
                    .text
                    .lines()
                    .filter_map(|line| line.trim().split_once(" = "))
                    .find_map(|(name, value)| (name == key).then_some(value))
            };
            if property("path") != definition.path.to_str() {
                return Err(invalid());
            }
            let pid = property("pid")
                .map(str::parse::<u32>)
                .transpose()
                .map_err(|_| invalid())?
                .filter(|pid| *pid > 0);
            let active = property("state") == Some("running");
            if active && pid.is_none() {
                return Err(invalid());
            }
            Ok(Inspection {
                loaded: true,
                enabled: true,
                active,
                pid,
                definition_current: true,
                loaded_path: Some(definition.path.clone()),
                owner_uid: Some(definition.uid),
            })
        }
        Backend::Systemd => {
            if !output.success {
                return Err(invalid());
            }
            let mut properties = std::collections::BTreeMap::new();
            for line in output.text.lines() {
                let (key, value) = line.split_once('=').ok_or_else(invalid)?;
                if properties.insert(key, value).is_some() {
                    return Err(invalid());
                }
            }
            if properties.get("LoadState") == Some(&"not-found") {
                return Ok(Inspection::default());
            }
            if properties.get("LoadState") != Some(&"loaded")
                || properties.get("FragmentPath").copied() != definition.path.to_str()
                || properties.get("DropInPaths") != Some(&"")
                || properties.get("Transient") != Some(&"no")
            {
                return Err(invalid());
            }
            let enabled = match properties.get("UnitFileState").copied() {
                Some("enabled" | "enabled-runtime") => true,
                Some("disabled" | "static") => false,
                _ => return Err(invalid()),
            };
            let active = match properties.get("ActiveState").copied() {
                Some("active" | "activating" | "reloading") => true,
                Some("inactive" | "failed") => false,
                _ => return Err(invalid()),
            };
            let pid = properties
                .get("MainPID")
                .ok_or_else(invalid)?
                .parse::<u32>()
                .map_err(|_| invalid())?;
            if active && pid == 0 {
                return Err(invalid());
            }
            Ok(Inspection {
                loaded: true,
                enabled,
                active,
                pid: (pid > 0).then_some(pid),
                definition_current: properties.get("NeedDaemonReload") == Some(&"no"),
                loaded_path: Some(definition.path.clone()),
                owner_uid: Some(definition.uid),
            })
        }
    }
}

#[cfg(test)]
mod inspection_tests {
    use super::*;
    #[test]
    fn loaded_definition_must_match_owned_path_and_known_manager_state() -> io::Result<()> {
        let definition = OwnedDefinition {
            path: "/fixture/airship-tmux.service".into(),
            label: "airship-tmux.service".into(),
            digest: String::new(),
            uid: 1000,
            backend: Backend::Systemd,
        };
        let text = "LoadState=loaded\nFragmentPath=/fixture/airship-tmux.service\nActiveState=active\nMainPID=1234\nUnitFileState=enabled\nNeedDaemonReload=no\nDropInPaths=\nTransient=no\n";
        let inspect = |value: &str| {
            parse_inspection(
                &definition,
                CommandOutput {
                    success: true,
                    text: value.into(),
                },
            )
        };
        let loaded = inspect(text)?;
        assert_eq!(loaded.pid, Some(1234));
        assert_eq!(loaded.owner_uid, Some(1000));
        assert!(loaded.definition_current);
        assert!(
            inspect(&text.replace("/fixture/airship-tmux.service", "/fixture/unowned.service"))
                .is_err()
        );
        assert!(inspect(&text.replace("MainPID=1234", "MainPID=0")).is_err());
        assert!(inspect(&format!("{text}MainPID=4321\n")).is_err());
        assert!(
            !inspect(&text.replace("NeedDaemonReload=no", "NeedDaemonReload=yes"))?
                .definition_current
        );
        assert!(!inspect("LoadState=not-found\n")?.loaded);
        Ok(())
    }
    #[test]
    fn launchd_absence_requires_exact_label_evidence() -> io::Result<()> {
        let definition = OwnedDefinition {
            path: "/fixture/tmux.plist".into(),
            label: "party.airship.tmux".into(),
            digest: String::new(),
            uid: 1000,
            backend: Backend::Launchd,
        };
        assert!(
            !parse_inspection(
                &definition,
                CommandOutput {
                    success: false,
                    text: "Could not find service \"party.airship.tmux\" in domain".into()
                }
            )?
            .loaded
        );
        assert!(
            parse_inspection(
                &definition,
                CommandOutput {
                    success: false,
                    text: "permission denied".into()
                }
            )
            .is_err()
        );
        assert!(
            parse_inspection(
                &definition,
                CommandOutput {
                    success: false,
                    text: "Could not find service \"party.airship.other\" in domain".into()
                }
            )
            .is_err()
        );
        Ok(())
    }
}

fn verify_launchd_arguments(content: &[u8], loaded: &str) -> io::Result<()> {
    let invalid = || io::Error::other("loaded service arguments do not match the owned definition");
    let content = std::str::from_utf8(content).map_err(|_| invalid())?;
    let mut expected = content
        .split_once("<key>ProgramArguments</key><array>")
        .and_then(|(_, rest)| rest.split_once("</array>").map(|(args, _)| args))
        .ok_or_else(invalid)?;
    let mut arguments = Vec::new();
    while !expected.trim().is_empty() {
        let rest = expected
            .trim_start()
            .strip_prefix("<string>")
            .ok_or_else(invalid)?;
        let (argument, rest) = rest.split_once("</string>").ok_or_else(invalid)?;
        arguments.push(
            argument
                .replace("&quot;", "\"")
                .replace("&apos;", "'")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&amp;", "&"),
        );
        expected = rest;
    }
    let mut observed = Vec::new();
    let mut inside = false;
    let mut closed = false;
    for line in loaded.lines().map(str::trim) {
        if line == "arguments = {" {
            if inside || closed {
                return Err(invalid());
            }
            inside = true;
        } else if inside && line == "}" {
            inside = false;
            closed = true;
        } else if inside {
            observed.push(line.to_owned());
        }
    }
    if !closed || inside || arguments != observed {
        return Err(invalid());
    }
    let program = loaded
        .lines()
        .filter_map(|line| line.trim().split_once(" = "))
        .find_map(|(name, value)| (name == "program").then_some(value));
    if program.is_some_and(|program| arguments.first().is_none_or(|argument| argument != program)) {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
mod loaded_argument_tests {
    use super::*;
    #[test]
    fn loaded_launchd_arguments_cannot_change_the_executable_or_socket() -> io::Result<()> {
        let body = definition(
            Backend::Launchd,
            "party.airship.tmux",
            &[
                "/fixture/tmux".into(),
                "-S".into(),
                "/fixture/private.sock".into(),
                "-D".into(),
            ],
            Path::new("/fixture/home"),
        )?;
        let loaded = "program = /fixture/tmux\narguments = {\n /fixture/tmux\n -S\n /fixture/private.sock\n -D\n}\n";
        verify_launchd_arguments(body.as_bytes(), loaded)?;
        assert!(
            verify_launchd_arguments(
                body.as_bytes(),
                &loaded.replace("private.sock", "other.sock")
            )
            .is_err()
        );
        assert!(
            verify_launchd_arguments(
                body.as_bytes(),
                &loaded.replace("program = /fixture/tmux", "program = /fixture/other")
            )
            .is_err()
        );
        assert!(
            verify_launchd_arguments(body.as_bytes(), "arguments = {\n /fixture/tmux\n}\n")
                .is_err()
        );
        Ok(())
    }
}
