pub(crate) mod container;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
#[cfg(target_os = "macos")]
use std::io::Write;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
#[cfg(target_os = "macos")]
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

type Result<T> = io::Result<T>;

#[cfg(target_os = "macos")]
#[derive(Debug)]
pub struct Measured {
    pub status: ExitStatus,
    pub wall: Duration,
    pub user_cpu: Duration,
    pub system_cpu: Duration,
    pub max_rss_bytes: u64,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub direct_children: u64,
    pub descendant_count: Option<u64>,
    pub fds_at_exit: Option<u64>,
}

fn require(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}

fn token() -> Result<String> {
    let mut bytes = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Debug)]
pub struct Fixture {
    root: PathBuf,
    root_handle: File,
    last_error: RefCell<Option<PathBuf>>,
    identity: (u64, u64),
    environment: BTreeMap<OsString, OsString>,
    executables: Vec<PathBuf>,
    launcher: PathBuf,
    retained: bool,
    descendants: RefCell<Vec<OwnedProcess>>,
}

impl Fixture {
    pub fn new(executables: &[PathBuf]) -> Result<Self> {
        let root = Path::new("/tmp").join(format!("as-safe-{}", token()?));
        fs::create_dir(&root)?;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        let root = root.canonicalize()?;
        let metadata = root.symlink_metadata()?;
        let mut environment = BTreeMap::new();
        for (key, relative) in [
            ("HOME", "home"),
            ("AIRSHIP_HOME", "home/.airship"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_RUNTIME_DIR", "run"),
            ("XDG_CONFIG_DIRS", "config-dirs"),
            ("XDG_DATA_DIRS", "data-dirs"),
            ("TMUX_TMPDIR", "tmux"),
            ("TMPDIR", "tmp"),
            ("TMP", "tmp"),
            ("TEMP", "tmp"),
        ] {
            let path = root.join(relative);
            fs::create_dir_all(&path)?;
            environment.insert(key.into(), path.into_os_string());
        }
        environment.insert("AIRSHIP_TEST_NO_SERVICES".into(), "1".into());
        environment.insert("USER".into(), "fixture".into());
        environment.insert("LOGNAME".into(), "fixture".into());
        environment.insert(
            "AIRSHIP_TMUX_SOCKET".into(),
            root.join("run/tmux.sock").into_os_string(),
        );
        environment.insert("PATH".into(), root.join("bin").into_os_string());
        environment.insert("LANG".into(), "C".into());
        fs::create_dir(root.join("bin"))?;
        fs::create_dir_all(root.join("home/Library/LaunchAgents"))?;
        #[cfg(target_os = "linux")]
        own_fixture(&root)?;
        let mut executables = executables
            .iter()
            .map(|p| p.canonicalize())
            .collect::<Result<Vec<_>>>()?;
        for executable in &executables {
            require(
                !matches!(
                    executable.file_name().and_then(OsStr::to_str),
                    Some("launchctl" | "systemctl")
                ),
                "native service managers cannot be allowlisted",
            )?;
        }
        let launcher = std::env::current_exe()?.canonicalize()?;
        if !executables.contains(&launcher) {
            executables.push(launcher.clone());
        }
        Ok(Self {
            root_handle: File::open(&root)?,
            last_error: RefCell::new(None),
            root,
            identity: (metadata.dev(), metadata.ino()),
            environment,
            executables,
            launcher,
            retained: true,
            descendants: RefCell::new(Vec::new()),
        })
    }

    pub fn allow_fixture_executable(&mut self, executable: &Path) -> Result<()> {
        self.validate()?;
        let executable = executable.canonicalize()?;
        require(
            executable.starts_with(&self.root) && executable.is_file(),
            "fixture executable escaped root",
        )?;
        if !self.executables.contains(&executable) {
            self.executables.push(executable);
        }
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn validate(&self) -> Result<()> {
        let metadata = self.root.symlink_metadata()?;
        let handle_metadata = self.root_handle.metadata()?;
        require(
            metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && (metadata.dev(), metadata.ino()) == self.identity
                && (handle_metadata.dev(), handle_metadata.ino()) == self.identity
                && self.root.canonicalize()? == self.root,
            "fixture root identity changed",
        )
    }

    pub fn resolve(&self, program: &OsStr) -> Result<PathBuf> {
        self.validate()?;
        let path = Path::new(program);
        let resolved = if path.is_absolute() {
            path.canonicalize()?
        } else {
            require(
                path.components().count() == 1,
                "relative executable paths refused",
            )?;
            self.root.join("bin").join(path).canonicalize()?
        };
        require(
            self.executables.contains(&resolved),
            "executable outside allowlist",
        )?;
        Ok(resolved)
    }

    fn command(&self, program: &OsStr) -> Result<Command> {
        self.command_with_child_signals(program, false)
    }

    fn command_with_child_signals(&self, program: &OsStr, child_signals: bool) -> Result<Command> {
        let resolved = self.resolve(program)?;
        #[cfg(target_os = "macos")]
        let mut command = {
            let mut profile = self.profile()?;
            if child_signals {
                profile.push_str("(allow signal (target children))\n");
            }
            let profile_path = self.root.join(format!("sandbox-{}.sb", token()?));
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&profile_path)?
                .write_all(profile.as_bytes())?;
            require(
                Path::new("/usr/bin/sandbox-exec").is_file(),
                "PENDING: sandbox-exec unavailable",
            )?;
            let mut command = Command::new("/usr/bin/sandbox-exec");
            command.args([
                OsStr::new("-f"),
                profile_path.as_os_str(),
                self.launcher.as_os_str(),
                OsStr::new("safety-launch"),
                resolved.as_os_str(),
            ]);
            command
        };
        #[cfg(target_os = "linux")]
        let mut command = {
            let _ = child_signals;
            container::verify_boundary()?;
            let mut command = Command::new(&self.launcher);
            command.arg("safety-launch").arg(resolved);
            command.uid(65534).gid(65534);
            command
        };
        let stdout = self.root.join(format!("stdout-{}.log", token()?));
        let stderr = self.root.join(format!("stderr-{}.log", token()?));
        let stdout = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(stdout)?;
        let stderr_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stderr)?;
        *self.last_error.borrow_mut() = Some(stderr);
        command
            .env_clear()
            .envs(&self.environment)
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr_file)
            .process_group(0);
        Ok(command)
    }

    #[cfg(target_os = "macos")]
    fn profile(&self) -> Result<String> {
        self.validate()?;
        let root = quoted(&self.root)?;
        let mut profile = format!(
            "(version 1)\n(deny default)\n(allow file-read* sysctl-read process-info*)\n(allow signal (target self))\n(allow process-fork)\n(allow file-write-data (literal \"/dev/null\"))\n(allow file-write* (subpath {root}))\n(allow network-bind network-inbound (local unix-socket (subpath {root})))\n(allow network-outbound (remote unix-socket (subpath {root})))\n"
        );
        profile.push_str(
            "(allow pseudo-tty)\n(allow file-read* file-write* file-ioctl (literal \"/dev/ptmx\") (literal \"/dev/tty\") (regex #\"^/dev/ttys[0-9]+$\"))\n",
        );
        for path in &self.executables {
            profile.push_str(&format!(
                "(allow process-exec (literal {}))\n",
                quoted(path)?
            ));
        }
        profile.push_str(&format!(
            "(deny file-write* (subpath {}))\n",
            quoted(&self.root.join("home/Library/LaunchAgents"))?
        ));
        Ok(profile)
    }

    pub fn run(&self, program: &OsStr, args: &[OsString], timeout: Duration) -> Result<ExitStatus> {
        let mut command = self.command(program)?;
        command.args(args);
        let mut child = OwnedChild::spawn(&mut command)?;
        child.wait(timeout)
    }

    #[cfg(target_os = "macos")]
    pub fn run_measured(
        &self,
        program: &OsStr,
        args: &[OsString],
        timeout: Duration,
    ) -> Result<Measured> {
        let program = self.resolve(program)?;
        require(!timeout.is_zero(), "measurement deadline must be positive")?;
        let receipt = self.root.join(format!("measure-{}", token()?));
        let mut command = self.command_with_child_signals(self.launcher.as_os_str(), true)?;
        command
            .arg("safety-measure")
            .arg(&receipt)
            .arg(timeout.as_nanos().to_string())
            .arg(program)
            .args(args);
        let mut child = OwnedChild::spawn(&mut command)?;
        require(
            child
                .wait(timeout.saturating_add(Duration::from_secs(1)))?
                .success(),
            "measurement shim failed; fixture evidence retained",
        )?;
        let data = fs::read_to_string(&receipt)?;
        if data == "timeout" {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "measurement child deadline exceeded",
            ));
        }
        let fields = data.split_whitespace().collect::<Vec<_>>();
        require(fields.len() == 5, "invalid measurement receipt")?;
        let number =
            |index: usize| -> Result<u64> { fields[index].parse().map_err(io::Error::other) };
        let wall = Duration::from_nanos(number(1)?);
        if wall > timeout {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "measurement child exceeded spawn-to-reap deadline",
            ));
        }
        Ok(Measured {
            status: ExitStatus::from_raw(fields[0].parse().map_err(io::Error::other)?),
            wall,
            user_cpu: Duration::from_micros(number(2)?),
            system_cpu: Duration::from_micros(number(3)?),
            max_rss_bytes: number(4)?,
            stdout: fs::read(receipt.with_extension("stdout"))?,
            stderr: fs::read(receipt.with_extension("stderr"))?,
            direct_children: 1,
            descendant_count: None,
            fds_at_exit: None,
        })
    }

    pub fn register_descendant(&self, pid: u32, parent: &OwnedChild) -> Result<()> {
        self.validate()?;
        require(
            start_identity(parent.child.id())? == parent.start,
            "parent identity changed",
        )?;
        require(
            parent_pid(pid)? == parent.child.id(),
            "unowned descendant refused",
        )?;
        self.descendants.borrow_mut().push(OwnedProcess {
            pid,
            start: start_identity(pid)?,
        });
        Ok(())
    }

    pub fn cleanup(mut self) -> Result<()> {
        self.validate()?;
        for descendant in self.descendants.borrow_mut().iter_mut() {
            descendant.terminate()?;
        }
        fs::remove_dir_all(&self.root)?;
        self.retained = false;
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.retained {
            for descendant in self.descendants.get_mut().iter_mut() {
                if let Err(error) = descendant.terminate() {
                    eprintln!("descendant cleanup failed: {error}");
                }
            }
            eprintln!("safety evidence retained: {}", self.root.display());
        }
    }
}

#[cfg(target_os = "macos")]
fn quoted(path: &Path) -> Result<String> {
    let text = path
        .to_str()
        .ok_or_else(|| io::Error::other("non-UTF-8 fixture path"))?;
    require(!text.contains(['\n', '\r', '\0']), "invalid profile path")?;
    Ok(format!(
        "\"{}\"",
        text.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

#[derive(Debug)]
struct OwnedProcess {
    pid: u32,
    start: String,
}

impl OwnedProcess {
    fn terminate(&mut self) -> Result<()> {
        if self.start.is_empty() {
            return Ok(());
        }
        let current = match start_identity(self.pid) {
            Ok(current) => current,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.start.clear();
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        require(
            current == self.start,
            "descendant start identity changed; signal refused",
        )?;
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "kill -KILL \"$1\"", "--", &self.pid.to_string()])
            .env_clear()
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = OwnedChild::spawn(&mut command)?;
        require(
            child.wait(Duration::from_secs(2))?.success(),
            "owned descendant signal failed",
        )?;
        self.start.clear();
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn parent_pid(pid: u32) -> Result<u32> {
    let pid = i32::try_from(pid).map_err(io::Error::other)?;
    let info = libproc::proc_pid::pidinfo::<libproc::bsd_info::BSDInfo>(pid, 0)
        .map_err(io::Error::other)?;
    Ok(info.pbi_ppid)
}

#[cfg(target_os = "linux")]
fn parent_pid(pid: u32) -> Result<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    stat.rsplit_once(')')
        .and_then(|(_, fields)| fields.split_whitespace().nth(1))
        .ok_or_else(|| io::Error::other("invalid parent identity"))?
        .parse()
        .map_err(io::Error::other)
}

pub struct OwnedChild {
    child: Child,
    start: String,
    finished: bool,
}

#[cfg(target_os = "macos")]
fn start_identity(pid: u32) -> Result<String> {
    let pid = i32::try_from(pid).map_err(io::Error::other)?;
    let info = libproc::proc_pid::pidinfo::<libproc::bsd_info::BSDInfo>(pid, 0)
        .map_err(io::Error::other)?;
    Ok(format!(
        "{}:{}",
        info.pbi_start_tvsec, info.pbi_start_tvusec
    ))
}

#[cfg(target_os = "linux")]
fn start_identity(pid: u32) -> Result<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let fields = stat
        .rsplit_once(')')
        .ok_or_else(|| io::Error::other("invalid process stat"))?
        .1;
    fields
        .split_whitespace()
        .nth(19)
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("missing native start identity"))
}

impl OwnedChild {
    pub(crate) fn spawn(command: &mut Command) -> Result<Self> {
        let mut child = command.spawn()?;
        let start = match start_identity(child.id()) {
            Ok(start) => start,
            Err(error) => {
                if child.try_wait()?.is_some() {
                    String::new()
                } else {
                    return Err(io::Error::other(format!(
                        "PENDING: owned child {} retained because native start identity is unavailable: {error}",
                        child.id()
                    )));
                }
            }
        };
        Ok(Self {
            child,
            start,
            finished: false,
        })
    }

    fn terminate(&mut self) -> Result<()> {
        if self.child.try_wait()?.is_none() {
            require(
                start_identity(self.child.id())? == self.start,
                "owned process identity changed",
            )?;
            self.child.kill()?;
            self.child.wait()?;
        }
        self.finished = true;
        Ok(())
    }

    pub(crate) fn wait(&mut self, timeout: Duration) -> Result<ExitStatus> {
        self.wait_polling(timeout, Duration::from_millis(10))
    }

    fn wait_polling(&mut self, timeout: Duration, interval: Duration) -> Result<ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait()? {
                self.finished = true;
                return Ok(status);
            }
            if Instant::now() >= deadline {
                self.terminate()?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "fixture child deadline exceeded",
                ));
            }
            thread::sleep(interval);
        }
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if !self.finished
            && let Err(error) = self.terminate()
        {
            eprintln!("owned child cleanup failed: {error}");
        }
    }
}

fn check_fds() -> Result<()> {
    let entries = fs::read_dir("/dev/fd")?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<Vec<_>>>()?;
    for entry in entries {
        let Some(fd) = entry.to_str().and_then(|v| v.parse::<i32>().ok()) else {
            continue;
        };
        if fd > 2 && Path::new("/dev/fd").join(entry).exists() {
            return Err(io::Error::other("inherited descriptor above 2"));
        }
    }
    Ok(())
}

pub fn launch(args: &[String]) -> Result<()> {
    check_fds()?;
    require(
        std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref() == Some(OsStr::new("1")),
        "missing launch service guard",
    )?;
    require(
        File::open("/dev/tty").is_err(),
        "controlling terminal inherited",
    )?;
    let executable = args
        .first()
        .ok_or_else(|| io::Error::other("missing launch executable"))?;
    Err(Command::new(executable).args(&args[1..]).exec())
}

#[cfg(target_os = "macos")]
pub fn measure(args: &[String]) -> Result<()> {
    use nix::sys::resource::{UsageWho, getrusage};
    use nix::sys::time::TimeValLike;

    check_fds()?;
    require(args.len() >= 3, "missing measurement arguments")?;
    let root = std::env::current_dir()?.canonicalize()?;
    require(
        std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref() == Some(OsStr::new("1"))
            && std::env::var_os("AIRSHIP_HOME").as_deref()
                == Some(root.join("home/.airship").as_os_str())
            && File::open("/dev/tty").is_err(),
        "measurement requires the contained fixture launcher",
    )?;
    let receipt = Path::new(&args[0]);
    require(
        receipt.parent() == Some(root.as_path()) && !receipt.exists(),
        "measurement receipt outside fixture",
    )?;
    let timeout = Duration::from_nanos(args[1].parse().map_err(io::Error::other)?);
    require(!timeout.is_zero(), "measurement deadline must be positive")?;
    let before = getrusage(UsageWho::RUSAGE_CHILDREN).map_err(io::Error::other)?;
    require(
        before.user_time().num_microseconds() == 0
            && before.system_time().num_microseconds() == 0
            && before.max_rss() == 0,
        "measurement shim already reaped a child",
    )?;
    let output = |extension| {
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(receipt.with_extension(extension))
    };
    let mut command = Command::new(&args[2]);
    command
        .args(&args[3..])
        .stdin(Stdio::null())
        .stdout(output("stdout")?)
        .stderr(output("stderr")?);
    let start = Instant::now();
    let mut child = OwnedChild::spawn(&mut command)?;
    let status = match child.wait_polling(
        timeout.saturating_sub(start.elapsed()),
        Duration::from_micros(50),
    ) {
        Ok(status) => status,
        Err(error) if error.kind() == io::ErrorKind::TimedOut => {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(receipt)?;
            return std::io::Write::write_all(&mut file, b"timeout");
        }
        Err(error) => return Err(error),
    };
    let wall = start.elapsed();
    let usage = getrusage(UsageWho::RUSAGE_CHILDREN).map_err(io::Error::other)?;
    let rss = u64::try_from(usage.max_rss()).map_err(io::Error::other)?;
    let data = format!(
        "{} {} {} {} {}",
        status.into_raw(),
        wall.as_nanos(),
        usage.user_time().num_microseconds(),
        usage.system_time().num_microseconds(),
        rss
    );
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(receipt)?;
    std::io::Write::write_all(&mut file, data.as_bytes())
}

fn guarded_command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .env_clear()
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    command
}

fn manager(definition: &Path, recorder: &Path) -> Result<()> {
    require(
        std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref() != Some(OsStr::new("1")),
        "service mutation refused in test mode",
    )?;
    fs::write(definition, "definition")?;
    fs::write(recorder, "manager invoked")
}

pub fn helper(args: &[String]) -> Result<()> {
    check_fds()?;
    let mode = args
        .first()
        .ok_or_else(|| io::Error::other("missing helper mode"))?;
    let path = |index: usize| -> Result<&Path> {
        args.get(index)
            .map(Path::new)
            .ok_or_else(|| io::Error::other("missing helper path"))
    };
    match mode.as_str() {
        #[cfg(target_os = "macos")]
        "measure-output" => {
            std::io::Write::write_all(&mut io::stdout(), b"stdout\n")?;
            std::io::Write::write_all(&mut io::stderr(), b"stderr\n")?;
            Err(io::Error::other("measured failure"))
        }
        #[cfg(target_os = "macos")]
        "pty" => {
            use std::io::IsTerminal;
            require(
                io::stdin().is_terminal() && io::stdout().is_terminal(),
                "positive PTY child has no terminal",
            )?;
            require(
                std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref() == Some(OsStr::new("1")),
                "PTY child lost service guard",
            )?;
            fs::write(path(1)?, "contained pty")
        }
        "healthy" => {
            require(
                std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref() == Some(OsStr::new("1")),
                "missing service guard",
            )?;
            let mut input = String::new();
            require(
                io::stdin().read_to_string(&mut input)? == 0,
                "stdin must be closed",
            )?;
            fs::write(path(1)?, "healthy")
        }
        "write" => require(
            fs::write(path(1)?, "changed")
                .is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied),
            "write escaped containment",
        ),
        "allowed-socket" => UnixStream::connect(path(1)?).map(|_| ()),
        "socket" => require(
            UnixStream::connect(path(1)?)
                .is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied),
            "socket escaped containment",
        ),
        "exec" => {
            let mut command = guarded_command(path(1)?);
            match OwnedChild::spawn(&mut command) {
                Err(error) => require(
                    error.kind() == io::ErrorKind::PermissionDenied,
                    "exec failed without containment denial",
                ),
                Ok(mut child) => {
                    child.terminate()?;
                    Err(io::Error::other("exec escaped containment"))
                }
            }
        }
        "grandchild" => {
            let mut command = guarded_command(&std::env::current_exe()?);
            command.args([
                "safety-helper",
                "exec",
                path(1)?
                    .to_str()
                    .ok_or_else(|| io::Error::other("invalid path"))?,
            ]);
            let mut child = OwnedChild::spawn(&mut command)?;
            require(
                child.wait(Duration::from_secs(5))?.success(),
                "grandchild denial failed",
            )
        }
        "manager" => require(
            manager(path(1)?, path(2)?)
                .is_err_and(|error| error.to_string() == "service mutation refused in test mode"),
            "manager guard missing",
        ),
        "clear-env" => {
            let mut command = guarded_command(&std::env::current_exe()?);
            command.args(["safety-helper", "manager", &args[1], &args[2]]);
            let mut child = OwnedChild::spawn(&mut command)?;
            require(
                child.wait(Duration::from_secs(5))?.success(),
                "cleared environment service guard failed",
            )
        }
        "parent-crash" => {
            let mut command = guarded_command(&std::env::current_exe()?);
            command.args(["safety-helper", "timeout"]);
            let mut child = OwnedChild::spawn(&mut command)?;
            let pending = path(1)?.with_extension("pending");
            fs::write(&pending, child.child.id().to_string())?;
            fs::rename(pending, path(1)?)?;
            let deadline = Instant::now() + Duration::from_secs(5);
            while !path(2)?.exists() {
                if Instant::now() >= deadline {
                    child.terminate()?;
                    return Err(io::Error::other("parent registration deadline"));
                }
                thread::sleep(Duration::from_millis(10));
            }
            std::process::abort()
        }
        "crash" => std::process::abort(),
        "timeout" => {
            thread::sleep(Duration::from_secs(60));
            Ok(())
        }
        _ => Err(io::Error::other("unknown safety helper")),
    }
}

pub fn run_suite() -> Result<()> {
    check_fds()?;
    #[cfg(target_os = "linux")]
    container::verify_boundary()?;
    let executable = std::env::current_exe()?.canonicalize()?;
    let executables = vec![executable.clone(), PathBuf::from("/bin/sh")];
    #[cfg(target_os = "macos")]
    let executables = {
        let mut executables = executables;
        executables.push(PathBuf::from("/opt/homebrew/opt/tmux/bin/tmux"));
        executables
    };
    let fixture = Fixture::new(&executables)?;
    let protected = Fixture::new(&[])?;
    #[cfg(target_os = "linux")]
    std::os::unix::fs::chown(protected.root(), Some(0), Some(0))?;
    fs::set_permissions(protected.root(), fs::Permissions::from_mode(0o755))?;
    let target = protected.root.join("protected");
    fs::write(&target, "unchanged")?;
    let definition = protected.root.join("LaunchAgent.plist");
    let recorder = protected.root.join("manager.receipt");
    let denied = protected.root.join("denied");
    fs::copy(&executable, &denied)?;
    #[cfg(target_os = "linux")]
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o000))?;
    fs::copy(&executable, protected.root.join("launchctl"))?;
    let socket = protected.root.join("s");
    let listener = UnixListener::bind(&socket)?;
    listener.set_nonblocking(true)?;
    #[cfg(target_os = "linux")]
    {
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o000))?;
        fs::set_permissions(
            protected.root.join("launchctl"),
            fs::Permissions::from_mode(0o000),
        )?;
    }
    symlink(&target, fixture.root.join("escape"))?;
    symlink(&executable, fixture.root.join("bin/allowed"))?;
    require(
        fixture.resolve(OsStr::new("allowed"))? == executable,
        "PATH resolution failed",
    )?;
    require(
        fixture.resolve(denied.as_os_str()).is_err(),
        "absolute allowlist bypass",
    )?;
    symlink(&denied, fixture.root.join("bin/denied"))?;
    require(
        fixture.resolve(OsStr::new("denied")).is_err(),
        "PATH allowlist bypass",
    )?;
    let run = |mode: &str, paths: &[&Path]| -> Result<()> {
        let mut args = vec!["safety-helper".into(), mode.into()];
        args.extend(paths.iter().map(|p| p.as_os_str().to_owned()));
        let status = fixture.run(executable.as_os_str(), &args, Duration::from_secs(5))?;
        if !status.success() {
            eprintln!(
                "{}",
                fs::read_to_string(
                    fixture
                        .last_error
                        .borrow()
                        .as_ref()
                        .ok_or_else(|| io::Error::other("missing error log"))?
                )?
            );
        }
        require(
            status.success(),
            &format!("safety scenario {mode} failed: {status}"),
        )
    };
    let receipt = fixture.root.join("healthy");
    run("healthy", &[&receipt])?;
    require(
        fs::read_to_string(&receipt)? == "healthy",
        "allowed write failed",
    )?;
    let private_socket = fixture.root.join("private.sock");
    let private_listener = UnixListener::bind(&private_socket)?;
    private_listener.set_nonblocking(true)?;
    fs::set_permissions(&private_socket, fs::Permissions::from_mode(0o777))?;
    run("allowed-socket", &[&private_socket])?;
    require(
        private_listener.accept().is_ok(),
        "fixture socket connection failed",
    )?;
    #[cfg(target_os = "macos")]
    {
        let pty_receipt = fixture.root.join("pty.receipt");
        let config = fixture.root.join("pty-tmux.conf");
        let socket = fixture.root.join("run/pty-tmux.sock");
        fs::write(
            &config,
            format!(
                "new-session -d -s safety-pty {} safety-helper pty {}\nset -g exit-empty on\n",
                quoted(&executable)?,
                quoted(&pty_receipt)?,
            ),
        )?;
        let tmux = OsStr::new("/opt/homebrew/opt/tmux/bin/tmux");
        let mut command = fixture.command(tmux)?;
        command.args([
            OsStr::new("-S"),
            socket.as_os_str(),
            OsStr::new("-f"),
            config.as_os_str(),
            OsStr::new("-D"),
        ]);
        let mut server = OwnedChild::spawn(&mut command)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while !socket.exists() {
            require(Instant::now() < deadline, "PTY server socket deadline")?;
            thread::sleep(Duration::from_millis(10));
        }
        require(
            fixture
                .run(
                    tmux,
                    &["-S".into(), socket.into_os_string(), "start-server".into()],
                    Duration::from_secs(3),
                )?
                .success(),
            "PTY server configuration client failed",
        )?;
        let status = server.wait(Duration::from_secs(3))?;
        require(
            status.success() && fs::read_to_string(pty_receipt)? == "contained pty",
            "contained tmux PTY positive control failed",
        )?;
    }
    for mode in ["exec", "grandchild"] {
        run(mode, &[&denied])?;
    }
    run("write", &[&target])?;
    run("write", &[&fixture.root.join("escape")])?;
    run("socket", &[&socket])?;
    run(
        "write",
        &[&fixture.root.join("home/Library/LaunchAgents/probe.plist")],
    )?;
    run("exec", &[&protected.root.join("launchctl")])?;
    let fd_receipt = fixture.root.join("fd-escape");
    let fd_status = fixture.run(
        OsStr::new("/bin/sh"),
        &[
            "-c".into(),
            "exec 7<\"$1\"; exec \"$2\" safety-launch \"$2\" safety-helper healthy \"$3\"".into(),
            "--".into(),
            target.as_os_str().to_owned(),
            executable.as_os_str().to_owned(),
            fd_receipt.as_os_str().to_owned(),
        ],
        Duration::from_secs(5),
    )?;
    require(!fd_status.success(), "inherited descriptor accepted")?;
    require(
        !fixture.root.join("fd-escape").exists(),
        "inherited fd child wrote receipt",
    )?;
    require(
        fs::read_to_string(&target)? == "unchanged",
        "protected target changed",
    )?;
    require(
        listener.accept().is_err(),
        "protected socket accepted a connection",
    )?;
    println!("G0-SAFE-01 passed ({})", std::env::consts::OS);
    for mode in ["manager", "clear-env"] {
        run(mode, &[&definition, &recorder])?;
    }
    require(
        !definition.exists() && !recorder.exists(),
        "service manager effect observed",
    )?;
    println!("G0-SAFE-02 passed (synthetic manager routes)");
    #[cfg(target_os = "linux")]
    {
        let status = fixture.run(
            executable.as_os_str(),
            &[
                "bench".into(),
                "--profile".into(),
                "gate0".into(),
                "--case".into(),
                "offline".into(),
            ],
            Duration::from_secs(2),
        )?;
        let log = fixture.last_error.borrow();
        let log = log
            .as_ref()
            .ok_or_else(|| io::Error::other("missing benchmark refusal log"))?;
        require(
            !status.success() && fs::read_to_string(log)?.contains("macOS-only for now"),
            "Linux benchmark must refuse explicitly",
        )?;
    }
    #[cfg(target_os = "macos")]
    {
        let measured = fixture.run_measured(
            executable.as_os_str(),
            &["safety-helper".into(), "measure-output".into()],
            Duration::from_secs(2),
        )?;
        require(
            measured.status.code() == Some(1)
                && measured.stdout == b"stdout\n"
                && measured.stderr == b"stderr\nmeasured failure\n"
                && measured.wall > Duration::ZERO
                && measured.wall < Duration::from_secs(2)
                && measured.max_rss_bytes > 0
                && measured.user_cpu + measured.system_cpu > Duration::ZERO
                && measured.direct_children == 1
                && measured.descendant_count.is_none()
                && measured.fds_at_exit.is_none(),
            "measurement receipt or resource boundary failed",
        )?;
        require(
            fixture
                .run_measured(denied.as_os_str(), &[], Duration::from_secs(2))
                .is_err(),
            "measurement bypassed executable allowlist",
        )?;
        let measured_receipt = fixture.root.join("measured-healthy");
        let measured = fixture.run_measured(
            OsStr::new("allowed"),
            &[
                "safety-helper".into(),
                "healthy".into(),
                measured_receipt.as_os_str().to_owned(),
            ],
            Duration::from_secs(2),
        )?;
        require(
            measured.status.success() && fs::read_to_string(measured_receipt)? == "healthy",
            "measurement fixture environment or stdin guard failed",
        )?;
        let timeout = fixture.run_measured(
            executable.as_os_str(),
            &["safety-helper".into(), "timeout".into()],
            Duration::from_millis(50),
        );
        require(
            timeout.is_err_and(|error| error.kind() == io::ErrorKind::TimedOut),
            "measurement deadline failed",
        )?;
    }
    let status = fixture.run(
        executable.as_os_str(),
        &["safety-helper".into(), "crash".into()],
        Duration::from_secs(5),
    )?;
    require(!status.success(), "crash helper unexpectedly succeeded")?;
    let timeout = fixture.run(
        executable.as_os_str(),
        &["safety-helper".into(), "timeout".into()],
        Duration::from_millis(100),
    );
    require(
        timeout.is_err_and(|e| e.kind() == io::ErrorKind::TimedOut),
        "timeout failed",
    )?;
    let lease_path = fixture.root.join("child.pid");
    let ack = fixture.root.join("child.ack");
    let mut command = fixture.command(executable.as_os_str())?;
    command.args([
        OsStr::new("safety-helper"),
        OsStr::new("parent-crash"),
        lease_path.as_os_str(),
        ack.as_os_str(),
    ]);
    let mut parent = OwnedChild::spawn(&mut command)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !lease_path.exists() {
        require(
            Instant::now() < deadline,
            "parent crash registration timed out",
        )?;
        thread::sleep(Duration::from_millis(10));
    }
    let descendant: u32 = fs::read_to_string(&lease_path)?
        .parse()
        .map_err(io::Error::other)?;
    fixture.register_descendant(descendant, &parent)?;
    require(
        fixture
            .register_descendant(std::process::id(), &parent)
            .is_err(),
        "foreign process accepted",
    )?;
    OpenOptions::new().write(true).create_new(true).open(&ack)?;
    require(
        !parent.wait(Duration::from_secs(5))?.success(),
        "parent did not crash",
    )?;
    let child_start = start_identity(descendant)?;
    let mut forged = OwnedProcess {
        pid: descendant,
        start: format!("{child_start}-invalid"),
    };
    require(
        forged.terminate().is_err() && start_identity(descendant)? == child_start,
        "mismatched identity was signaled",
    )?;
    drop(private_listener);
    let fixture_path = fixture.root.clone();
    fixture.cleanup()?;
    require(
        !fixture_path.exists() && fs::read_to_string(&target)? == "unchanged",
        "cleanup scope failed",
    )?;
    drop(listener);
    protected.cleanup()?;
    println!("G0-SAFE-03 passed (owned child crash/deadline and fixture cleanup)");
    #[cfg(target_os = "macos")]
    container::run()?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn own_fixture(root: &Path) -> Result<()> {
    if root.parent() == Some(Path::new("/tmp")) {
        fs::set_permissions(root, fs::Permissions::from_mode(0o777))?;
    } else {
        std::os::unix::fs::chown(root, Some(65534), Some(65534))?;
    }
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.is_dir() {
            own_fixture(&path)?;
        }
    }
    let agents = root.join("home/Library/LaunchAgents");
    if agents.exists() {
        std::os::unix::fs::chown(&agents, Some(0), Some(0))?;
        fs::set_permissions(agents, fs::Permissions::from_mode(0o555))?;
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn root_replacement_is_refused() -> Result<()> {
        let fixture = Fixture::new(&[])?;
        let protected = Fixture::new(&[])?;
        let original = fixture.root.with_extension("original");
        fs::rename(fixture.root(), &original)?;
        symlink(protected.root(), fixture.root())?;
        let validation = fixture.validate();
        fs::remove_file(fixture.root())?;
        fs::rename(original, fixture.root())?;
        require(validation.is_err(), "replaced fixture root accepted")?;
        fixture.cleanup()?;
        protected.cleanup()
    }

    #[test]
    fn cleanup_does_not_follow_symlinks() -> Result<()> {
        let fixture = Fixture::new(&[])?;
        let protected = Fixture::new(&[])?;
        let target = protected.root.join("sentinel");
        fs::write(&target, "unchanged")?;
        symlink(protected.root(), fixture.root.join("escape"))?;
        fixture.cleanup()?;
        require(
            fs::read_to_string(target)? == "unchanged",
            "cleanup followed symlink",
        )?;
        protected.cleanup()
    }

    #[test]
    fn profile_paths_cannot_inject_rules() -> Result<()> {
        require(
            quoted(Path::new("/tmp/invalid\npath")).is_err(),
            "newline allowed",
        )?;
        require(
            quoted(Path::new("/tmp/a\"b\\c"))? == "\"/tmp/a\\\"b\\\\c\"",
            "profile escaping failed",
        )
    }
}
