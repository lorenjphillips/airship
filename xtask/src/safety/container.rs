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
    let evidence = super::Fixture::new(&[])?;
    cargo_leg::run(scenario, evidence.root())?;
    evidence.cleanup()
}
