#[path = "../safety/container.rs"]
mod boundary;

use super::{ChildGuard, io_error, require};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(super) struct Fixture {
    root: PathBuf,
    identity: (u64, u64),
    root_handle: fs::File,
    executables: Vec<PathBuf>,
}

impl Fixture {
    pub(super) fn new(executables: &[PathBuf]) -> io::Result<Self> {
        boundary::verify_boundary()?;
        let status = fs::read_to_string("/proc/self/status")?;
        require(
            status.lines().any(|line| {
                line.strip_prefix("Uid:")
                    .is_some_and(|uids| uids.split_whitespace().all(|uid| uid == "65534"))
            }),
            "service fixture requires unprivileged container UID",
        )?;
        require(
            std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
            "service fixture requires service guard",
        )?;
        let root = Path::new("/tmp").join(format!("service-{}", super::key()?.random));
        fs::create_dir(&root)?;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        for relative in [
            "home/.airship",
            "run",
            "bin",
            "tmp",
            "config",
            "cache",
            "data",
            "state",
        ] {
            fs::create_dir_all(root.join(relative))?;
        }
        let metadata = root.symlink_metadata()?;
        let mut executables = executables
            .iter()
            .map(fs::canonicalize)
            .collect::<io::Result<Vec<_>>>()?;
        executables.push(std::env::current_exe()?.canonicalize()?);
        Ok(Self {
            root_handle: fs::File::open(&root)?,
            root,
            identity: (metadata.dev(), metadata.ino()),
            executables,
        })
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    fn validate(&self) -> io::Result<()> {
        let metadata = self.root.symlink_metadata()?;
        let handle = self.root_handle.metadata()?;
        require(
            metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && (metadata.dev(), metadata.ino()) == self.identity
                && (handle.dev(), handle.ino()) == self.identity
                && self.root.canonicalize()? == self.root,
            "service fixture identity changed",
        )
    }

    pub(super) fn run(
        &self,
        program: &OsStr,
        args: &[OsString],
        timeout: Duration,
    ) -> io::Result<ExitStatus> {
        self.validate()?;
        boundary::verify_boundary()?;
        let program = Path::new(program).canonicalize()?;
        require(
            self.executables.contains(&program),
            "service executable outside allowlist",
        )?;
        let mut command = Command::new(std::env::current_exe()?);
        command.arg("safety-launch").arg(program);
        command
            .env_clear()
            .args(args)
            .current_dir(&self.root)
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .env("HOME", self.root.join("home"))
            .env("AIRSHIP_HOME", self.root.join("home/.airship"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("TMUX_TMPDIR", self.root.join("run"))
            .env("AIRSHIP_TMUX_SOCKET", self.root.join("run/tmux.sock"))
            .env(
                "AIRSHIP_SERVICE_SOCKET",
                self.root.join("home/.airship/run/service.sock"),
            )
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("PATH", self.root.join("bin"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("USER", "fixture")
            .env("LOGNAME", "fixture")
            .env("LANG", "C")
            .env("RUST_TEST_THREADS", "2")
            .stdin(Stdio::null())
            .stdout(fs::File::create(self.root.join("stdout.log"))?)
            .stderr(fs::File::create(self.root.join("stderr.log"))?)
            .process_group(0);
        let mut child = ChildGuard::spawn(&mut command)?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                child.kill()?;
                return Err(io_error("service fixture deadline exceeded"));
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) fn cleanup(self) -> io::Result<()> {
        self.validate()?;
        fs::remove_dir_all(self.root)
    }
}
