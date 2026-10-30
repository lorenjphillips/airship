#[path = "tmux_boundary.rs"]
mod boundary;
pub(super) use boundary::OwnedChild;
use std::{
    ffi::OsString,
    fs,
    io::{self, Read},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

pub(super) fn verify() -> io::Result<()> {
    boundary::verify_boundary()
}
fn require(condition: bool, message: &str) -> io::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}
pub(super) struct Fixture {
    root: PathBuf,
    handle: fs::File,
    identity: (u64, u64),
    executables: Vec<PathBuf>,
}
impl Fixture {
    pub(super) fn new(executables: &[PathBuf]) -> io::Result<Self> {
        verify()?;
        let mut token = [0u8; 16];
        fs::File::open("/dev/urandom")?.read_exact(&mut token)?;
        let root = Path::new("/tmp").join(format!("as-safe-{:032x}", u128::from_le_bytes(token)));
        fs::create_dir(&root)?;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        for path in [
            "home/.airship",
            "home/.claude",
            "home/.codex",
            "run",
            "tmp",
            "config",
            "cache",
            "data",
            "state",
            "bin",
        ] {
            fs::create_dir_all(root.join(path))?;
        }
        let wrapper = root.join("bin/tmux");
        fs::write(
            &wrapper,
            "#!/bin/sh\nexport LD_LIBRARY_PATH=/opt/offline/usr/lib/aarch64-linux-gnu\nexport SHELL=/bin/sh\nexec /opt/offline/usr/bin/tmux \"$@\"\n",
        )?;
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;
        let metadata = root.symlink_metadata()?;
        let mut executables = executables
            .iter()
            .map(fs::canonicalize)
            .collect::<io::Result<Vec<_>>>()?;
        executables.push(std::env::current_exe()?.canonicalize()?);
        Ok(Self {
            handle: fs::File::open(&root)?,
            identity: (metadata.dev(), metadata.ino()),
            root,
            executables,
        })
    }
    pub(super) fn root(&self) -> &Path {
        &self.root
    }
    fn validate(&self) -> io::Result<()> {
        let metadata = self.root.symlink_metadata()?;
        let handle = self.handle.metadata()?;
        require(
            metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && (metadata.dev(), metadata.ino()) == self.identity
                && (handle.dev(), handle.ino()) == self.identity
                && self.root.canonicalize()? == self.root,
            "tmux fixture root identity changed",
        )
    }
    pub(super) fn allow_fixture_executable(&mut self, executable: &Path) -> io::Result<()> {
        self.validate()?;
        let executable = executable.canonicalize()?;
        require(
            executable.starts_with(&self.root) && executable.is_file(),
            "tmux executable outside fixture",
        )?;
        self.executables.push(executable);
        Ok(())
    }
    pub(super) fn run(
        &self,
        executable: &Path,
        args: &[OsString],
        timeout: Duration,
        receipt: &str,
    ) -> io::Result<()> {
        self.validate()?;
        verify()?;
        let executable = executable.canonicalize()?;
        require(
            self.executables.contains(&executable),
            "tmux executable outside allowlist",
        )?;
        let fake = std::env::current_exe()?
            .parent()
            .ok_or_else(|| io::Error::other("missing executable parent"))?
            .join("airship-fake-runtime");
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg("safety-launch")
            .arg(executable)
            .args(args)
            .env_clear()
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .env("HOME", self.root.join("home"))
            .env("AIRSHIP_HOME", self.root.join("home/.airship"))
            .env("CLAUDE_CONFIG_DIR", self.root.join("home/.claude"))
            .env("CODEX_HOME", self.root.join("home/.codex"))
            .env("AIRSHIP_CLAUDE_FIXTURE", &self.root)
            .env("AIRSHIP_CODEX_FIXTURE", &self.root)
            .env("AIRSHIP_FAKE_RUNTIME", fake)
            .env("AIRSHIP_TMUX_SOCKET", self.root.join("run/tmux.sock"))
            .env("AIRSHIP_SERVICE_SOCKET", self.root.join("run/service.sock"))
            .env("TMUX_TMPDIR", self.root.join("run"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env(
                "PATH",
                format!(
                    "{}:/opt/offline/usr/bin:/usr/bin:/bin",
                    self.root.join("bin").display()
                ),
            )
            .env("LD_LIBRARY_PATH", "/opt/offline/usr/lib/aarch64-linux-gnu")
            .env("SHELL", "/bin/sh")
            .env("USER", "fixture")
            .env("LOGNAME", "fixture")
            .env("LANG", "C.UTF-8")
            .env("RUST_TEST_THREADS", "2")
            .current_dir(self.root.join("home"))
            .stdin(Stdio::null())
            .stdout(fs::File::create(self.root.join("stdout.log"))?)
            .stderr(fs::File::create(self.root.join("stderr.log"))?)
            .process_group(0);
        let result = OwnedChild::spawn(&mut command)?.wait(timeout);
        print!("{}", fs::read_to_string(self.root.join("stdout.log"))?);
        eprint!("{}", fs::read_to_string(self.root.join("stderr.log"))?);
        let status = result.map_err(|error| {
            io::Error::other(format!("{error}; tmux evidence {}", self.root.display()))
        })?;
        require(
            status.success(),
            &format!(
                "contained tmux command failed; evidence {}",
                self.root.display()
            ),
        )?;
        require(
            self.root.join(receipt).is_file(),
            "contained tmux case receipt missing",
        )
    }
    pub(super) fn cleanup(self) -> io::Result<()> {
        self.validate()?;
        fs::remove_dir_all(self.root)
    }
}
pub(super) fn runtime_tests() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let debug = exe
        .parent()
        .ok_or_else(|| io::Error::other("missing executable parent"))?;
    for runtime in ["claude", "codex"] {
        let prefix = format!("runtime_{runtime}_contained-");
        let tests = fs::read_dir(debug.join("deps"))?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<io::Result<Vec<_>>>()?;
        let tests: Vec<_> = tests
            .into_iter()
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(&prefix))
                    && path.is_file()
                    && fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
            })
            .collect();
        require(
            tests.len() == 1,
            "build exactly one contained runtime test binary",
        )?;
        let test = &tests[0];
        let fixture = Fixture::new(std::slice::from_ref(test))?;
        fixture.run(
            test,
            &[
                "--ignored".into(),
                "--exact".into(),
                format!("macos::{runtime}_fake_tmux_contained").into(),
                "--nocapture".into(),
            ],
            Duration::from_secs(60),
            &format!("{runtime}-passed"),
        )?;
        fixture.cleanup()?;
    }
    Ok(())
}
