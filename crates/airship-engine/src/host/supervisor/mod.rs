use super::process::{NativeProcessInspector, ProcessIdentity, ProcessInspector};
use crate::paths::Paths;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

mod server;
mod state;
pub use server::serve;

const MAX_FRAME: usize = 80 * 1024 * 1024;
pub const REPLAY_BYTES: usize = 1024 * 1024;
const SCROLLBACK_LINES: usize = 2000;

fn invalid(message: impl std::fmt::Display) -> io::Error {
    io::Error::other(message.to_string())
}

pub fn launch_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn pane_unit(pane: &str) -> Option<&str> {
    pane.strip_prefix("pty-")
        .filter(|value| crate::units::valid_name(value))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Receipt {
    pub unit: String,
    pub launch: String,
    pub owner: ProcessIdentity,
    pub child: ProcessIdentity,
    token: String,
    #[serde(default)]
    registration: Registration,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Registration {
    parent: Option<String>,
    window: Option<String>,
    pane: Option<String>,
}

impl Receipt {
    pub fn primary(&self) -> bool {
        self.registration.parent.is_none()
    }

    pub fn pane(&self) -> String {
        self.registration
            .pane
            .clone()
            .unwrap_or_else(|| format!("pty-{}", self.unit))
    }

    fn unit_launch(&self) -> &str {
        self.registration.parent.as_deref().unwrap_or(&self.launch)
    }
}

#[derive(Clone)]
pub struct Registry {
    paths: Paths,
    executable: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
pub enum Request {
    Capture {
        lines: usize,
        escapes: bool,
        #[serde(default)]
        screen_only: bool,
    },
    Read {
        offset: Option<u64>,
    },
    Screen {
        offset: Option<u64>,
        #[serde(default)]
        history: Option<u64>,
    },
    Input {
        bytes: Vec<u8>,
        paste: bool,
    },
    Resize {
        rows: u16,
        cols: u16,
    },
    Status,
    Rename {
        unit: String,
        name: String,
    },
    Close,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Reply {
    pub error: Option<String>,
    pub bytes: Vec<u8>,
    pub offset: u64,
    pub reset: bool,
    #[serde(default)]
    pub history: u64,
    pub dead: bool,
    pub exit_status: Option<i32>,
    #[serde(default)]
    pub following: bool,
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    version: u32,
    token: String,
    request: Request,
    #[serde(default)]
    follow: bool,
}

pub struct ScreenStream(UnixStream);

impl ScreenStream {
    pub fn read(&mut self) -> io::Result<Reply> {
        let reply: Reply = receive(&mut self.0)?;
        if let Some(error) = &reply.error {
            return Err(invalid(error));
        }
        Ok(reply)
    }
}

impl Registry {
    pub fn new(paths: Paths) -> Self {
        Self {
            paths,
            executable: None,
        }
    }

    pub fn with_executable(mut self, executable: PathBuf) -> io::Result<Self> {
        if !executable.is_absolute() {
            return Err(invalid("supervisor executable must be absolute"));
        }
        self.executable = Some(executable);
        Ok(self)
    }

    fn path(&self, launch: &str, extension: &str) -> io::Result<PathBuf> {
        self.paths.validate().map_err(invalid)?;
        if !launch_id(launch) {
            return Err(invalid("invalid supervisor launch"));
        }
        Ok(self
            .paths
            .home()
            .join("run")
            .join(format!("pty-{launch}.{extension}")))
    }

    pub fn selected(&self, unit: &str) -> io::Result<bool> {
        let document = crate::config::document::Document::load(self.paths.home())
            .map_err(|error| invalid(error.message))?;
        let raw = &document.raw;
        let host = raw["self"].as_str().unwrap_or("");
        let host_config = &raw["hosts"][host]["terminal"];
        let global = &raw["terminal"];
        let value = host_config["units"][unit]
            .as_str()
            .or_else(|| global["units"][unit].as_str())
            .or_else(|| host_config["backend"].as_str())
            .or_else(|| global["backend"].as_str())
            .unwrap_or("tmux");
        match value {
            "tmux" => Ok(false),
            "supervisor" => Ok(true),
            _ => Err(invalid("terminal backend must be tmux or supervisor")),
        }
    }

    pub fn receipt(&self, launch: &str) -> io::Result<Receipt> {
        let path = self.path(launch, "json")?;
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.uid() != fs::metadata(self.paths.home())?.uid()
            || metadata.mode() & 0o077 != 0
            || metadata.len() > 16 * 1024
        {
            return Err(invalid("invalid supervisor receipt"));
        }
        let receipt: Receipt = serde_json::from_slice(&fs::read(path)?)?;
        if receipt.launch != launch
            || !crate::units::valid_name(&receipt.unit)
            || NativeProcessInspector
                .inspect_metadata(receipt.owner.pid)?
                .identity
                != receipt.owner
        {
            return Err(invalid("supervisor identity changed"));
        }
        Ok(receipt)
    }

    pub fn receipts(&self) -> io::Result<Vec<Receipt>> {
        self.paths.validate().map_err(invalid)?;
        let mut receipts = Vec::new();
        for entry in fs::read_dir(self.paths.home().join("run"))? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(launch) = name
                .to_str()
                .and_then(|name| name.strip_prefix("pty-"))
                .and_then(|name| name.strip_suffix(".json"))
                .filter(|launch| launch_id(launch))
            else {
                continue;
            };
            if let Ok(receipt) = self.receipt(launch) {
                receipts.push(receipt);
            }
        }
        Ok(receipts)
    }

    pub fn start(
        &self,
        unit: &str,
        launch: &str,
        argv: &[String],
        record: impl FnOnce(ProcessIdentity) -> io::Result<()>,
    ) -> io::Result<()> {
        self.start_in_pane(unit, launch, &format!("pty-{launch}"), argv, record)
    }

    pub fn start_in_pane(
        &self,
        unit: &str,
        launch: &str,
        pane: &str,
        argv: &[String],
        record: impl FnOnce(ProcessIdentity) -> io::Result<()>,
    ) -> io::Result<()> {
        if pane_unit(pane).is_none() {
            return Err(invalid("invalid supervisor pane"));
        }
        self.start_registered(
            unit,
            launch,
            argv,
            Registration {
                pane: Some(pane.into()),
                ..Registration::default()
            },
            record,
        )
    }

    pub fn start_step(
        &self,
        unit: &str,
        parent: &str,
        window: &str,
        argv: &[String],
        record: impl FnOnce(ProcessIdentity) -> io::Result<()>,
    ) -> io::Result<()> {
        let launch = window
            .strip_prefix("step-")
            .filter(|value| launch_id(value))
            .ok_or_else(|| invalid("invalid supervisor step window"))?;
        let owner = self
            .for_unit(unit)?
            .ok_or_else(|| invalid("missing supervisor parent"))?;
        if owner.launch != parent
            || self.receipts()?.iter().any(|receipt| {
                receipt.unit == unit && receipt.registration.window.as_deref() == Some(window)
            })
        {
            return Err(invalid("supervisor step ownership changed"));
        }
        self.start_registered(
            unit,
            launch,
            argv,
            Registration {
                parent: Some(parent.into()),
                window: Some(window.into()),
                pane: Some(format!("pty-{launch}")),
            },
            record,
        )
    }

    fn start_registered(
        &self,
        unit: &str,
        launch: &str,
        argv: &[String],
        registration: Registration,
        record: impl FnOnce(ProcessIdentity) -> io::Result<()>,
    ) -> io::Result<()> {
        if !crate::units::valid_name(unit) || argv.is_empty() {
            return Err(invalid("invalid supervisor command"));
        }
        let mut lock = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.path(launch, "intent")?)?;
        lock.write_all(&serde_json::to_vec(&registration)?)?;
        lock.sync_all()?;
        fs::File::open(self.paths.home().join("run"))?.sync_all()?;
        let executable = match &self.executable {
            Some(executable) => executable.clone(),
            None => std::env::current_exe()?,
        };
        let mut child = Command::new(executable)
            .args(["_terminal-supervisor", unit, launch, "--"])
            .args(argv)
            .env("AIRSHIP_HOME", self.paths.home())
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let identity = NativeProcessInspector
            .inspect_metadata(child.id())?
            .identity;
        if let Err(error) = record(identity) {
            drop(child.stdin.take());
            child.wait()?;
            return Err(error);
        }
        child
            .stdin
            .take()
            .ok_or_else(|| invalid("missing supervisor gate"))?
            .write_all(b"start\n")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if self.receipt(launch).is_ok() {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(());
            }
            if child.try_wait()?.is_some() {
                return Err(invalid("supervisor failed before receipt"));
            }
            if Instant::now() >= deadline {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "supervisor launch unknown",
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn request(&self, launch: &str, request: Request) -> io::Result<Reply> {
        self.open(launch, request, false)?.read()
    }

    pub fn screens(
        &self,
        launch: &str,
        history: Option<u64>,
    ) -> io::Result<(Reply, Option<ScreenStream>)> {
        let mut stream = self.open(
            launch,
            Request::Screen {
                offset: None,
                history,
            },
            true,
        )?;
        let reply = stream.read()?;
        let follow = reply.following && !reply.dead;
        Ok((reply, follow.then_some(stream)))
    }

    fn open(&self, launch: &str, request: Request, follow: bool) -> io::Result<ScreenStream> {
        let receipt = self.receipt(launch)?;
        let mut stream = UnixStream::connect(self.path(launch, "sock")?)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        send(
            &mut stream,
            &Envelope {
                version: 1,
                token: receipt.token,
                request,
                follow,
            },
        )?;
        Ok(ScreenStream(stream))
    }

    pub fn for_unit(&self, unit: &str) -> io::Result<Option<Receipt>> {
        let receipts: Vec<_> = self
            .receipts()?
            .into_iter()
            .filter(|receipt| receipt.unit == unit && receipt.primary())
            .collect();
        if receipts.len() > 1 {
            return Err(invalid("ambiguous supervisor unit"));
        }
        Ok(receipts.into_iter().next())
    }

    pub fn for_pane(&self, pane: &str) -> io::Result<Option<Receipt>> {
        if pane_unit(pane).is_none() {
            return Err(invalid("invalid supervisor pane"));
        }
        let mut receipts = self
            .receipts()?
            .into_iter()
            .filter(|receipt| receipt.pane() == pane);
        let receipt = receipts.next();
        if receipts.next().is_some() {
            return Err(invalid("ambiguous supervisor pane"));
        }
        Ok(receipt)
    }

    pub fn rename(&self, unit: &str, launch: &str, name: &str) -> io::Result<()> {
        if !crate::units::valid_name(name) {
            return Err(invalid("invalid supervisor unit name"));
        }
        let receipt = self.receipt(launch)?;
        if receipt.unit != unit || !receipt.primary() {
            return Err(invalid("supervisor rename ownership changed"));
        }
        let receipts = self.receipts()?;
        if unit != name && receipts.iter().any(|receipt| receipt.unit == name) {
            return Err(invalid("supervisor unit name is in use"));
        }
        for receipt in receipts
            .into_iter()
            .filter(|receipt| {
                receipt.unit == unit && receipt.registration.parent.as_deref() == Some(launch)
            })
            .chain(std::iter::once(receipt))
        {
            self.request(
                &receipt.launch,
                Request::Rename {
                    unit: unit.into(),
                    name: name.into(),
                },
            )?;
        }
        Ok(())
    }

    fn save_receipt(&self, receipt: &Receipt) -> io::Result<()> {
        let path = self.path(&receipt.launch, "json")?;
        let temporary = self.path(&receipt.launch, "rename")?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec(receipt)?)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        fs::File::open(self.paths.home().join("run"))?.sync_all()
    }

    pub fn panes(&self) -> io::Result<Vec<super::tmux::Pane>> {
        self.receipts()?
            .into_iter()
            .map(|receipt| {
                let status = self.request(&receipt.launch, Request::Status)?;
                Ok(super::tmux::Pane {
                    id: receipt.pane(),
                    pid: receipt.child.pid,
                    command: String::new(),
                    dead: status.dead,
                    exit_status: status.exit_status,
                    session: receipt.unit.clone(),
                    window: receipt
                        .registration
                        .window
                        .clone()
                        .unwrap_or_else(|| receipt.unit.clone()),
                    launch: receipt.unit_launch().into(),
                    unit: receipt.unit,
                    activity_at: None,
                    width: 0,
                    height: 0,
                })
            })
            .collect()
    }
}

fn send(writer: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_FRAME {
        return Err(invalid("supervisor frame too large"));
    }
    writer.write_all(&(bytes.len() as u32).to_be_bytes())?;
    writer.write_all(&bytes)
}

fn receive<T: serde::de::DeserializeOwned>(reader: &mut impl Read) -> io::Result<T> {
    let mut prefix = [0; 4];
    reader.read_exact(&mut prefix)?;
    let length = u32::from_be_bytes(prefix) as usize;
    if length > MAX_FRAME {
        return Err(invalid("supervisor frame too large"));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn legacy_panes_and_step_parent_launch_survive_rename() -> io::Result<()> {
        let identity = ProcessIdentity {
            boot_id: "fixture-boot".into(),
            pid: 41,
            start: super::super::process::NativeStartIdentity::LinuxTicks(1),
            uid: 1000,
        };
        let legacy = serde_json::json!({
            "unit":"runner", "launch":"1".repeat(32),
            "owner":identity, "child":identity, "token":"fixture"
        });
        let mut receipt: Receipt = serde_json::from_value(legacy)?;
        assert!(receipt.primary());
        assert_eq!(receipt.pane(), "pty-runner");
        receipt.registration.pane = Some(receipt.pane());
        receipt.unit = "renamed".into();
        assert_eq!(receipt.pane(), "pty-runner");
        let parent = receipt.launch.clone();
        receipt.launch = "2".repeat(32);
        receipt.registration.parent = Some(parent.clone());
        receipt.registration.window = Some(format!("step-{}", receipt.launch));
        receipt.registration.pane = Some(format!("pty-{}", receipt.launch));
        assert!(!receipt.primary());
        assert_eq!(receipt.unit_launch(), parent);
        let reloaded: Receipt = serde_json::from_slice(&serde_json::to_vec(&receipt)?)?;
        assert_eq!(reloaded.unit_launch(), parent);
        assert_eq!(reloaded.pane(), receipt.pane());
        Ok(())
    }

    #[test]
    fn backend_selection_is_opt_in_and_host_unit_overrides_are_validated() -> io::Result<()> {
        let home = std::env::temp_dir().join(format!(
            "as-supervisor-config-{}-{}",
            std::process::id(),
            crate::operations::random_hex(6).map_err(invalid)?
        ));
        fs::create_dir(&home)?;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
        let uid = fs::metadata(&home)?.uid();
        let registry = Registry::new(Paths::resolve(&home, uid).map_err(invalid)?);
        let mut config = serde_json::json!({"version":1,"self":"fixture","hosts":{"fixture":{}}});
        let save = |config: &serde_json::Value| {
            fs::write(
                home.join("config.json"),
                serde_json::to_vec(config).map_err(invalid)?,
            )
        };
        save(&config)?;
        assert!(!registry.selected("unit")?);
        config["terminal"] = serde_json::json!({"backend":"supervisor","units":{"unit":"tmux"}});
        save(&config)?;
        assert!(!registry.selected("unit")?);
        assert!(registry.selected("other")?);
        config["hosts"]["fixture"]["terminal"] =
            serde_json::json!({"backend":"tmux","units":{"unit":"supervisor"}});
        save(&config)?;
        assert!(registry.selected("unit")?);
        assert!(!registry.selected("other")?);
        config["terminal"]["backend"] = serde_json::json!("invalid");
        save(&config)?;
        assert!(registry.selected("unit").is_err());
        fs::remove_dir_all(home)?;
        Ok(())
    }
}
