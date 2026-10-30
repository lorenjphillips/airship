#[cfg(target_os = "macos")]
#[path = "cargo_leg.rs"]
mod cargo_leg;

#[cfg(target_os = "linux")]
pub(crate) fn verify_boundary() -> std::io::Result<()> {
    let mounts = std::fs::read_to_string("/proc/self/mountinfo")?;
    let root_readonly = mounts.lines().any(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        fields.get(4) == Some(&"/")
            && fields
                .get(5)
                .is_some_and(|flags| flags.split(',').any(|f| f == "ro"))
    });
    let worktree_readonly = mounts.lines().any(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        fields.get(4) == Some(&"/worktree")
            && fields
                .get(5)
                .is_some_and(|flags| flags.split(',').any(|f| f == "ro"))
    });
    let allowed_mounts = [
        "/",
        "/worktree",
        "/tmp",
        "/proc",
        "/dev",
        "/dev/pts",
        "/sys",
        "/sys/fs/cgroup",
        "/dev/mqueue",
        "/dev/shm",
        "/etc/resolv.conf",
        "/etc/hostname",
        "/etc/hosts",
        "/proc/bus",
        "/proc/fs",
        "/proc/irq",
        "/proc/sys",
        "/proc/sysrq-trigger",
        "/proc/acpi",
        "/proc/interrupts",
        "/proc/kcore",
        "/proc/keys",
        "/proc/latency_stats",
        "/proc/timer_list",
        "/proc/scsi",
        "/sys/firmware",
        "/sys/devices/virtual/powercap",
    ];
    for line in mounts.lines() {
        let point = line
            .split_whitespace()
            .nth(4)
            .ok_or_else(|| std::io::Error::other("invalid mount record"))?;
        super::require(
            allowed_mounts.contains(&point)
                || (point == "/vendor"
                    && line
                        .split_whitespace()
                        .nth(5)
                        .is_some_and(|flags| flags.split(',').any(|flag| flag == "ro"))),
            "PENDING: unexpected container mount",
        )?;
    }
    let interfaces = std::fs::read_dir("/sys/class/net")?;
    let mut isolated_network = true;
    for interface in interfaces {
        let interface = interface?;
        if interface.path().is_dir() && interface.file_name() != "lo" {
            let flags = std::fs::read_to_string(interface.path().join("flags"))?;
            let flags = u32::from_str_radix(flags.trim().trim_start_matches("0x"), 16)
                .map_err(std::io::Error::other)?;
            isolated_network &= flags & 1 == 0;
        }
    }
    let memory: u64 = std::fs::read_to_string("/sys/fs/cgroup/memory.max")?
        .trim()
        .parse()
        .map_err(std::io::Error::other)?;
    let cpu = std::fs::read_to_string("/sys/fs/cgroup/cpu.max")?;
    let cpu = cpu
        .split_whitespace()
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(std::io::Error::other)?;
    let bounded_cpu = cpu.len() == 2 && cpu[0] <= cpu[1].saturating_mul(2);
    for (condition, message) in [
        (root_readonly, "PENDING: container root must be read-only"),
        (
            worktree_readonly,
            "PENDING: worktree must be mounted read-only",
        ),
        (isolated_network, "PENDING: container network must be none"),
        (
            memory <= 2 * 1024 * 1024 * 1024,
            "PENDING: memory exceeds 2 GiB",
        ),
        (bounded_cpu, "PENDING: CPU quota exceeds two CPUs"),
        (
            std::path::Path::new("/.dockerenv").is_file(),
            "PENDING: Docker container required",
        ),
    ] {
        super::require(condition, message)?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn run() -> std::io::Result<()> {
    run_case("test-safety")
}

#[cfg(target_os = "macos")]
pub(crate) fn run_identity() -> std::io::Result<()> {
    run_case("test-identity")?;
    let evidence = super::Fixture::new(&[])?;
    cargo_leg::run("identity", evidence.root())?;
    evidence.cleanup()
}

#[cfg(target_os = "macos")]
fn run_case(scenario: &str) -> std::io::Result<()> {
    use super::{Fixture, OwnedChild, Result, require, token};
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    fn docker() -> Command {
        let mut command = Command::new("docker");
        command
            .env_clear()
            .env("DOCKER_CONTEXT", "desktop-linux")
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .stdin(Stdio::null());
        for key in ["HOME", "PATH", "DOCKER_CONFIG"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command
    }

    let image = "rust@sha256:b8e062b1c3a80183df83d9ba187cadd2b5ab84bc78d453dbfeb2fccd5f982247";
    let mut inspect = docker();
    inspect
        .args(["image", "inspect", image])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut inspected = OwnedChild::spawn(&mut inspect)
        .map_err(|error| std::io::Error::other(format!("PENDING: Docker unavailable: {error}")))?;
    require(
        inspected.wait(Duration::from_secs(15))?.success(),
        "PENDING: Docker engine or pinned safety image unavailable",
    )?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| std::io::Error::other("workspace root missing"))?
        .canonicalize()?;
    let mount = format!(
        "type=bind,source={},target=/worktree,readonly",
        root.display()
    );
    let name = format!("airship-rust-safety-{}", token()?);
    let evidence = Fixture::new(&[])?;
    let cidfile = evidence.root().join("container.id");
    let stdout_log = evidence.root().join("docker.stdout.log");
    let stderr_log = evidence.root().join("docker.stderr.log");
    let mut command = docker();
    command
        .stdout(std::fs::File::create(&stdout_log)?)
        .stderr(std::fs::File::create(&stderr_log)?);
    command.arg("run").arg("--cidfile").arg(&cidfile);
    let bootstrap = format!(
        r#"rustc --version
mkdir /tmp/build
rustc --edition=2024 --crate-name xtask --crate-type lib xtask/src/lib.rs -o /tmp/build/libxtask.rlib
cat > /tmp/build/main.rs <<'RUST'
#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {{
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {{
        Some("test-safety") => xtask::safety::run_suite(),
        Some("test-identity") => xtask::identity::run_suite(),
        Some("identity-parent") if args.len() == 2 => xtask::identity::parent(&args[1]),
        Some("identity-probe") => xtask::identity::probe(&args[1..]),
        Some("safety-launch") => xtask::safety::launch(&args[1..]),
        Some("safety-helper") => xtask::safety::helper(&args[1..]),
        Some("bench") => Err(std::io::Error::other("bench is macOS-only for now")),
        _ => Err(std::io::Error::other("unknown safety bootstrap command")),
    }};
    match result {{
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {{ eprintln!("{{error}}"); std::process::ExitCode::FAILURE }}
    }}
}}
RUST
rustc --edition=2024 /tmp/build/main.rs --extern xtask=/tmp/build/libxtask.rlib -o /tmp/build/xtask
exec /tmp/build/xtask {scenario}"#
    );
    command.args([
        "--rm",
        "--pull",
        "never",
        "--name",
        &name,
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
        &mount,
        "--tmpfs",
        "/tmp:rw,exec,nosuid,nodev,size=512m,mode=1777",
        "--workdir",
        "/worktree",
        "--env",
        "AIRSHIP_TEST_NO_SERVICES=1",
        "--env",
        "RUSTUP_TOOLCHAIN=1.99.1",
        image,
        "/bin/sh",
        "-ec",
        &bootstrap,
    ]);
    let result: Result<_> = (|| {
        let mut child = OwnedChild::spawn(&mut command)?;
        child.wait(Duration::from_secs(180))
    })();
    print!("{}", std::fs::read_to_string(&stdout_log)?);
    eprint!("{}", std::fs::read_to_string(&stderr_log)?);
    if result.is_err() && cidfile.exists() {
        let id = std::fs::read_to_string(&cidfile)?;
        let id = id.trim();
        require(
            id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid owned container ID",
        )?;
        let mut cleanup = docker();
        cleanup.args(["rm", "--force", id]);
        let mut child = OwnedChild::spawn(&mut cleanup)?;
        let status = child.wait(Duration::from_secs(15))?;
        require(status.success(), "owned safety container cleanup failed")?;
    }
    require(result?.success(), "Linux safety container failed")?;
    evidence.cleanup()
}
