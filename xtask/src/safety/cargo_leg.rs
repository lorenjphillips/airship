#[cfg(target_os = "linux")]
#[path = "container.rs"]
mod boundary;

use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn require(condition: bool, message: &str) -> io::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}

fn wait(command: &mut Command, timeout: Duration) -> io::Result<()> {
    let mut child = command.stdin(Stdio::null()).spawn()?;
    use airship_engine::host::process::{NativeProcessInspector, ProcessInspector};
    let inspector = NativeProcessInspector;
    let identity = match inspector.inspect(child.id()) {
        Ok(snapshot) => snapshot.identity,
        Err(error) => {
            if let Some(status) = child.try_wait()? {
                return require(status.success(), "Linux Cargo leg command failed");
            }
            return Err(io::Error::other(format!(
                "owned Cargo leg child identity unavailable: {error}"
            )));
        }
    };
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return require(status.success(), "Linux Cargo leg command failed");
        }
        if Instant::now() >= deadline {
            require(
                inspector.inspect(child.id())?.identity == identity,
                "owned Cargo leg child identity changed; signal refused",
            )?;
            child.kill()?;
            child.wait()?;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Linux Cargo leg deadline",
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(target_os = "macos")]
fn docker() -> Command {
    let mut command = Command::new("docker");
    command
        .env_clear()
        .env("DOCKER_CONTEXT", "desktop-linux")
        .env("AIRSHIP_TEST_NO_SERVICES", "1");
    for key in ["HOME", "PATH", "DOCKER_CONFIG"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
}

#[cfg(target_os = "macos")]
fn size(root: &Path) -> io::Result<u64> {
    let mut bytes = 0;
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        let metadata = path.symlink_metadata()?;
        bytes += if metadata.is_dir() {
            size(&path)?
        } else {
            metadata.len()
        };
    }
    Ok(bytes)
}

#[cfg(target_os = "macos")]
pub(crate) fn run(scenario: &str, evidence: &Path) -> io::Result<()> {
    if std::env::var_os("AIRSHIP_LINUX_LEGS").as_deref() != Some(std::ffi::OsStr::new("1")) {
        println!("linux leg skipped: {scenario} (set AIRSHIP_LINUX_LEGS=1 to enable)");
        return Ok(());
    }
    let commands = match scenario {
        "test-safety" | "test-identity" => {
            if scenario == "test-safety" {
                "cargo build --offline --frozen -p xtask; exec /tmp/target/debug/xtask test-safety"
            } else {
                "cargo build --offline --frozen -p xtask; exec /tmp/target/debug/xtask identity-process"
            }
        }
        "identity" => {
            "cargo build --offline --frozen -p xtask; cargo test --offline --frozen -p airship-engine --lib --no-run; exec /tmp/target/debug/xtask test-identity"
        }
        "contract" => {
            "cargo build --offline --frozen -p xtask; exec /tmp/target/debug/xtask contract --check"
        }
        "transport" => {
            "export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0; cargo build --offline --frozen -p xtask -p airship; cargo test --offline --frozen -p airship-engine -p airship --lib --no-run; exec /tmp/target/debug/xtask test-transport"
        }
        "service" => {
            "cargo build --offline --frozen -p xtask -p airship; cargo test --offline --frozen -p airship --lib --no-run; exec /tmp/target/debug/xtask test-service-linux"
        }
        "hooks" => {
            "cargo build --offline --frozen -p xtask -p airship; cargo test --offline --frozen -p airship-engine --lib --no-run; cargo test --offline --frozen -p airship --test builtins --no-run; exec /tmp/target/debug/xtask test-hooks-linux"
        }
        "units" => {
            "cargo build --offline --frozen -p xtask -p airship -p airship-fake-runtime; exec /tmp/target/debug/xtask test-units-linux"
        }
        "delivery" => {
            "cargo build --offline --frozen -p xtask -p airship -p airship-fake-runtime; exec /tmp/target/debug/xtask test-delivery-linux"
        }
        "tmux" => {
            "cargo build --offline --frozen -p xtask -p airship-fake-runtime; cargo test --offline --frozen -p airship-engine --test runtime_claude_contained --test runtime_codex_contained --no-run; exec /tmp/target/debug/xtask test-tmux-linux"
        }
        _ => return Err(io::Error::other("unknown Linux Cargo scenario")),
    };
    let offline_tools = if matches!(scenario, "tmux" | "hooks" | "delivery" | "units") {
        let path = std::env::var_os("AIRSHIP_LINUX_OFFLINE_TOOLS").ok_or_else(|| {
            io::Error::other("PENDING: Linux executable leg requires AIRSHIP_LINUX_OFFLINE_TOOLS")
        })?;
        let path = std::path::PathBuf::from(path);
        require(
            path.is_dir()
                && (scenario != "hooks" || path.join("usr/bin/kill").is_file())
                && (!matches!(scenario, "tmux" | "delivery" | "units")
                    || (path.join("usr/bin/tmux").is_file()
                        && path.join("usr/bin/zstd").is_file())),
            "PENDING: AIRSHIP_LINUX_OFFLINE_TOOLS directory missing required scenario tools",
        )?;
        Some(path.canonicalize()?)
    } else {
        None
    };
    let image = "rust@sha256:b8e062b1c3a80183df83d9ba187cadd2b5ab84bc78d453dbfeb2fccd5f982247";
    wait(
        docker()
            .args(["image", "inspect", image])
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
        Duration::from_secs(15),
    )?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| io::Error::other("workspace root missing"))?
        .canonicalize()?;
    let vendor = evidence.join("vendor");
    let mut command = Command::new("cargo");
    command
        .current_dir(&root)
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .args(["vendor", "--locked"])
        .arg(&vendor)
        .stdout(fs::File::create(evidence.join("vendor.config.toml"))?)
        .stderr(fs::File::create(evidence.join("vendor.stderr.log"))?);
    wait(&mut command, Duration::from_secs(300))?;
    println!(
        "Linux Cargo image {image}; vendor {} bytes; evidence {}",
        size(&vendor)?,
        evidence.display()
    );
    let cidfile = evidence.join("container.id");
    let stdout = evidence.join("docker.stdout.log");
    let stderr = evidence.join("docker.stderr.log");
    let bootstrap = format!(
        "mkdir -p /tmp/cargo /tmp/home/.airship /tmp/run; printf '%s\\n' '[source.crates-io]' 'replace-with = \"vendored-sources\"' '[source.vendored-sources]' 'directory = \"/vendor\"' > /tmp/cargo/config.toml; rustc --version; {commands}"
    );
    let mut command = docker();
    command.args(["run", "--pull", "never"]);
    if let Some(path) = offline_tools {
        command
            .arg("--mount")
            .arg(format!("type=bind,source={},target=/opt/offline,readonly", path.display()))
            .args(["--env", "PATH=/opt/offline/usr/bin:/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                "--env", "LD_LIBRARY_PATH=/opt/offline/usr/lib/aarch64-linux-gnu", "--env", "SHELL=/bin/sh"]);
    }
    if matches!(scenario, "test-safety" | "test-identity") {
        command.args(["--user", "0:0"]);
    } else {
        command.args(["--user", "65534:65534", "--cap-drop", "ALL"]);
    }
    command
        .arg("--cidfile")
        .arg(&cidfile)
        .args([
            "--network",
            "none",
            "--read-only",
            "--cpus",
            "2",
            "--memory",
            "2g",
            "--pids-limit",
            "128",
            "--security-opt",
            "no-new-privileges",
            "--mount",
            &format!(
                "type=bind,source={},target=/worktree,readonly",
                root.display()
            ),
            "--mount",
            &format!(
                "type=bind,source={},target=/vendor,readonly",
                vendor.display()
            ),
            "--tmpfs",
            "/tmp:rw,exec,nosuid,nodev,size=1536m,mode=1777",
            "--workdir",
            "/worktree",
            "--env",
            "AIRSHIP_TEST_NO_SERVICES=1",
            "--env",
            "AIRSHIP_LINUX_LEGS=1",
            "--env",
            "CARGO_INCREMENTAL=0",
            "--env",
            "CARGO_PROFILE_DEV_DEBUG=0",
            "--env",
            "CARGO_PROFILE_TEST_DEBUG=0",
            "--env",
            "RUSTUP_TOOLCHAIN=1.99.1",
            "--env",
            "CARGO_BUILD_JOBS=2",
            "--env",
            "RUST_TEST_THREADS=2",
            "--env",
            "CARGO_HOME=/tmp/cargo",
            "--env",
            "CARGO_TARGET_DIR=/tmp/target",
            "--env",
            "HOME=/tmp/home",
            "--env",
            "AIRSHIP_HOME=/tmp/home/.airship",
            "--env",
            "XDG_RUNTIME_DIR=/tmp/run",
            "--env",
            "AIRSHIP_SERVICE_SOCKET=/tmp/run/service.sock",
            image,
            "/bin/sh",
            "-ec",
            &bootstrap,
        ])
        .stdout(fs::File::create(&stdout)?)
        .stderr(fs::File::create(&stderr)?);
    let started = Instant::now();
    let result = wait(&mut command, Duration::from_secs(900));
    println!(
        "Linux Cargo {scenario} elapsed {:.3}s",
        started.elapsed().as_secs_f64()
    );
    let cleanup = (|| {
        if cidfile.exists() {
            let id = fs::read_to_string(&cidfile)?;
            let id = id.trim();
            require(
                id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid owned container ID",
            )?;
            wait(
                docker().args(["rm", "--force", id]).stdout(Stdio::null()),
                Duration::from_secs(15),
            )?;
        } else {
            require(result.is_err(), "owned container ID missing")?;
        }
        Ok(())
    })();
    print!("{}", fs::read_to_string(stdout)?);
    eprint!("{}", fs::read_to_string(stderr)?);
    result.and(cleanup)
}

#[cfg(target_os = "linux")]
pub(crate) fn socket_admission() -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    boundary::verify_boundary()?;
    require(
        std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref() == Some(std::ffi::OsStr::new("1")),
        "socket admission requires service guard",
    )?;
    let status = fs::read_to_string("/proc/self/status")?;
    require(
        status.lines().any(|line| {
            line.strip_prefix("Uid:")
                .is_some_and(|uids| uids.split_whitespace().all(|uid| uid == "65534"))
        }),
        "socket admission requires fixture UID",
    )?;
    require(
        Path::new("/.dockerenv").is_file(),
        "socket admission requires Docker containment",
    )?;
    let mounts = fs::read_to_string("/proc/self/mountinfo")?;
    for point in ["/", "/worktree", "/vendor"] {
        require(
            mounts.lines().any(|line| {
                let fields: Vec<_> = line.split_whitespace().collect();
                fields.get(4) == Some(&point)
                    && fields
                        .get(5)
                        .is_some_and(|flags| flags.split(',').any(|flag| flag == "ro"))
            }),
            "socket admission requires read-only inputs",
        )?;
    }
    let root = Path::new("/tmp/socket-admission");
    fs::create_dir(root)?;
    fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    fs::create_dir(root.join("home"))?;
    fs::create_dir(root.join("run"))?;
    fs::write(root.join("identity-contained"), b"socket admission")?;
    let directory = std::env::current_exe()?
        .parent()
        .ok_or_else(|| io::Error::other("target directory missing"))?
        .join("deps");
    let mut candidates = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("airship_engine-") && !name.contains('.'))
            && path.is_file()
            && path.metadata()?.permissions().mode() & 0o111 != 0
        {
            candidates.push(path);
        }
    }
    require(
        candidates.len() == 1,
        "expected exactly one engine test executable",
    )?;
    let binary = candidates
        .first()
        .ok_or_else(|| io::Error::other("engine test executable missing"))?;
    let mut command = Command::new(binary);
    command
        .env_clear()
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .env("HOME", root.join("home"))
        .env("AIRSHIP_HOME", root)
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("AIRSHIP_SERVICE_SOCKET", root.join("run/service.sock"))
        .env("RUST_TEST_THREADS", "2")
        .current_dir(root)
        .args([
            "--ignored",
            "--exact",
            "identity::tests::native_socket_admission",
            "--nocapture",
        ]);
    wait(&mut command, Duration::from_secs(30))?;
    require(
        fs::read(root.join("peer.receipt"))? == b"kernel peer admission verified",
        "Linux socket admission receipt missing",
    )?;
    println!("Linux socket peer PID/UID/GID/start and managed/external admission PASS");
    fs::remove_dir_all(root)
}
