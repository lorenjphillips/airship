use airship_engine::host::process::{NativeProcessInspector, ProcessIdentity, ProcessInspector};
use std::{
    io,
    process::{Child, Command, ExitStatus},
    time::{Duration, Instant},
};

fn require(condition: bool, message: &str) -> io::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}

#[cfg(target_os = "linux")]
pub fn verify_boundary() -> std::io::Result<()> {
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
        require(
            allowed_mounts.contains(&point)
                || (["/vendor", "/opt/offline"].contains(&point)
                    && line
                        .split_whitespace()
                        .nth(5)
                        .is_some_and(|flags| flags.split(',').any(|flag| flag == "ro"))),
            "PENDING: unexpected container mount",
        )?;
    }
    require(
        mounts.lines().any(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            fields.get(4) == Some(&"/opt/offline")
                && fields
                    .get(5)
                    .is_some_and(|flags| flags.split(',').any(|flag| flag == "ro"))
        }),
        "PENDING: offline tools must be mounted read-only",
    )?;
    require(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "missing service guard",
    )?;
    let status = std::fs::read_to_string("/proc/self/status")?;
    for key in ["Uid:", "Gid:"] {
        require(
            status.lines().any(|line| {
                line.strip_prefix(key)
                    .is_some_and(|ids| ids.split_whitespace().all(|id| id == "65534"))
            }),
            "tmux fixture requires UID/GID 65534",
        )?;
    }
    require(
        status.lines().any(|line| line == "NoNewPrivs:\t1"),
        "tmux fixture requires no-new-privileges",
    )?;
    require(
        status
            .lines()
            .any(|line| line == "CapEff:\t0000000000000000"),
        "tmux fixture requires no capabilities",
    )?;
    let pids: u64 = std::fs::read_to_string("/sys/fs/cgroup/pids.max")?
        .trim()
        .parse()
        .map_err(std::io::Error::other)?;
    require(pids <= 128, "tmux fixture PID limit exceeds 128")?;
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
        require(condition, message)?;
    }
    Ok(())
}

pub struct OwnedChild {
    pub child: Child,
    identity: Option<ProcessIdentity>,
}
impl OwnedChild {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        let mut child = command.spawn()?;
        let identity = match NativeProcessInspector.inspect(child.id()) {
            Ok(snapshot) => Some(snapshot.identity),
            Err(error) => {
                require(
                    child.try_wait()?.is_some(),
                    &format!("owned child identity unavailable: {error}"),
                )?;
                None
            }
        };
        Ok(Self { child, identity })
    }
    fn terminate(&mut self) -> io::Result<()> {
        if self.child.try_wait()?.is_none() {
            let current = NativeProcessInspector.inspect(self.child.id())?.identity;
            require(
                self.identity.as_ref() == Some(&current),
                "owned child identity changed; signal refused",
            )?;
            self.child.kill()?;
            self.child.wait()?;
        }
        Ok(())
    }
    pub fn wait(&mut self, timeout: Duration) -> io::Result<ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                self.terminate()?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "tmux fixture deadline",
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Err(error) = self.terminate() {
            eprintln!("owned tmux child cleanup failed: {error}");
        }
    }
}
