use std::{
    io,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NativeStartIdentity {
    LinuxTicks(u64),
    MacOs { seconds: u64, microseconds: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProcessIdentity {
    pub boot_id: String,
    pub pid: u32,
    pub start: NativeStartIdentity,
    pub uid: u32,
}

const CLOCK_TOLERANCE: Duration = Duration::from_secs(60);

impl ProcessIdentity {
    fn started(&self) -> Option<SystemTime> {
        let since_epoch = match self.start {
            NativeStartIdentity::MacOs {
                seconds,
                microseconds,
            } => Duration::from_secs(seconds) + Duration::from_micros(microseconds),
            NativeStartIdentity::LinuxTicks(ticks) => {
                boot_time()? + Duration::from_millis(ticks * 10)
            }
        };
        UNIX_EPOCH.checked_add(since_epoch)
    }

    pub fn could_have_written(&self, modified: SystemTime) -> bool {
        self.started()
            .is_none_or(|started| modified + CLOCK_TOLERANCE >= started)
    }
}

#[cfg(target_os = "linux")]
fn boot_time() -> Option<Duration> {
    std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime ")?.trim().parse().ok())
        .map(Duration::from_secs)
}

#[cfg(not(target_os = "linux"))]
fn boot_time() -> Option<Duration> {
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessSnapshot {
    pub identity: ProcessIdentity,
    pub parent_pid: u32,
    pub gid: u32,
    pub executable: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessMetadata {
    pub identity: ProcessIdentity,
    pub parent_pid: u32,
    pub gid: u32,
}

impl From<ProcessSnapshot> for ProcessMetadata {
    fn from(snapshot: ProcessSnapshot) -> Self {
        Self {
            identity: snapshot.identity,
            parent_pid: snapshot.parent_pid,
            gid: snapshot.gid,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicProcessIdentity {
    pub boot_id: String,
    pub pid: u32,
    pub uid: u32,
}

impl From<&ProcessIdentity> for PublicProcessIdentity {
    fn from(value: &ProcessIdentity) -> Self {
        Self {
            boot_id: value.boot_id.clone(),
            pid: value.pid,
            uid: value.uid,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundaryProcess {
    pub identity: PublicProcessIdentity,
    pub parent_pid: u32,
    pub command: String,
    pub executable: Option<PathBuf>,
}

pub trait ProcessInspector {
    fn inspect(&self, pid: u32) -> io::Result<ProcessSnapshot>;
    fn inspect_metadata(&self, pid: u32) -> io::Result<ProcessMetadata> {
        self.inspect(pid).map(ProcessMetadata::from)
    }
    fn inspect_boundary(&self, pid: u32) -> io::Result<BoundaryProcess>;
}

pub struct NativeProcessInspector;

#[derive(Debug)]
pub(super) struct ProcessExited;

impl std::fmt::Display for ProcessExited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("process is not live")
    }
}

impl std::error::Error for ProcessExited {}

fn validate_pid(pid: u32) -> io::Result<()> {
    if pid == 0 || pid > i32::MAX as u32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid process ID",
        ));
    }
    Ok(())
}

impl ProcessInspector for NativeProcessInspector {
    fn inspect(&self, pid: u32) -> io::Result<ProcessSnapshot> {
        validate_pid(pid)?;
        inspect_native(pid)
    }

    fn inspect_metadata(&self, pid: u32) -> io::Result<ProcessMetadata> {
        validate_pid(pid)?;
        inspect_metadata_native(pid)
    }

    fn inspect_boundary(&self, pid: u32) -> io::Result<BoundaryProcess> {
        validate_pid(pid)?;
        inspect_boundary_native(pid)
    }
}

fn boot_uuid(value: &str) -> io::Result<String> {
    let value = value.trim();
    if value.len() != 36
        || !value.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid boot identity",
        ));
    }
    Ok(value.to_ascii_lowercase())
}

#[cfg(target_os = "macos")]
fn native_boot_id() -> io::Result<String> {
    use sysctl::Sysctl;
    static BOOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    if let Some(boot) = BOOT.get() {
        return Ok(boot.clone());
    }
    let value = sysctl::Ctl::new("kern.bootsessionuuid")
        .and_then(|ctl| ctl.value_string())
        .map_err(io::Error::other)?;
    let boot = boot_uuid(&value)?;
    let _ = BOOT.set(boot.clone());
    Ok(boot)
}

#[cfg(target_os = "macos")]
fn inspect_boundary_native(pid: u32) -> io::Result<BoundaryProcess> {
    use libproc::{bsd_info::BSDInfo, proc_pid::pidinfo};
    let readable = pidinfo::<BSDInfo>(pid as i32, 0).ok();
    let (uid, parent_pid, command) = if let Some(info) = &readable {
        validate_macos_start(info.pbi_start_tvsec, info.pbi_start_tvusec)?;
        let command: Vec<u8> = info.pbi_comm.iter().map(|byte| *byte as u8).collect();
        validate_macos_record(
            pid,
            info.pbi_pid,
            info.pbi_ppid,
            info.pbi_uid,
            info.pbi_status,
            &command,
        )?
    } else {
        macos_public_record(pid)?
    };
    let executable = libproc::proc_pid::pidpath(pid as i32)
        .ok()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    if let Ok(current) = pidinfo::<BSDInfo>(pid as i32, 0) {
        validate_macos_start(current.pbi_start_tvsec, current.pbi_start_tvusec)?;
        if current.pbi_pid != pid
            || current.pbi_ppid != parent_pid
            || current.pbi_uid != uid
            || readable.as_ref().is_some_and(|before| {
                before.pbi_start_tvsec != current.pbi_start_tvsec
                    || before.pbi_start_tvusec != current.pbi_start_tvusec
                    || before.pbi_gid != current.pbi_gid
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "process record changed",
            ));
        }
    } else if readable.is_some() {
        return Err(io::Error::other("process boundary became unavailable"));
    }
    Ok(BoundaryProcess {
        identity: PublicProcessIdentity {
            boot_id: native_boot_id()?,
            pid,
            uid,
        },
        parent_pid,
        command,
        executable,
    })
}

#[cfg(target_os = "macos")]
fn macos_public_record(pid: u32) -> io::Result<(u32, u32, String)> {
    if !cfg!(any(target_arch = "aarch64", target_arch = "x86_64")) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported process ABI",
        ));
    }
    let info = psutil::process::os::macos::kinfo_process(pid).map_err(io::Error::other)?;
    let command: Vec<u8> = info.kp_proc.p_comm.iter().map(|byte| *byte as u8).collect();
    validate_macos_record(
        pid,
        u32::try_from(info.kp_proc.p_pid).map_err(io::Error::other)?,
        u32::try_from(info.kp_eproc.e_ppid).map_err(io::Error::other)?,
        info.kp_eproc.e_ucred.cr_uid,
        u32::try_from(info.kp_proc.p_stat).map_err(io::Error::other)?,
        &command,
    )
}

#[cfg(any(target_os = "macos", test))]
fn validate_macos_record(
    pid: u32,
    actual_pid: u32,
    parent_pid: u32,
    uid: u32,
    status: u32,
    command: &[u8],
) -> io::Result<(u32, u32, String)> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid process record");
    if actual_pid != pid || !matches!(status, 2..=4) || parent_pid > i32::MAX as u32 {
        return Err(invalid());
    }
    let end = command
        .iter()
        .position(|byte| *byte == 0)
        .filter(|end| *end > 0)
        .ok_or_else(invalid)?;
    let command = std::str::from_utf8(command.get(..end).ok_or_else(invalid)?)
        .map_err(|_| invalid())?
        .to_owned();
    Ok((uid, parent_pid, command))
}

#[cfg(any(target_os = "macos", test))]
fn validate_macos_start(seconds: u64, microseconds: u64) -> io::Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?;
    if microseconds >= 1_000_000
        || (seconds, microseconds) > (now.as_secs(), u64::from(now.subsec_micros()))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid process start time",
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn inspect_metadata_native(pid: u32) -> io::Result<ProcessMetadata> {
    use libproc::libproc::{bsd_info::BSDInfo, proc_pid::pidinfo};
    let boot_id = native_boot_id()?;
    let info = pidinfo::<BSDInfo>(pid as i32, 0).map_err(|error| {
        match nix::unistd::getpgid(Some(nix::unistd::Pid::from_raw(pid as i32))) {
            Err(cause) => io::Error::from(cause),
            Ok(_) => io::Error::other(format!("read process metadata: {error}")),
        }
    })?;
    if info.pbi_pid != pid || !matches!(info.pbi_status, 2..=5) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid process record",
        ));
    }
    if info.pbi_status == 5 {
        return Err(io::Error::new(io::ErrorKind::NotFound, ProcessExited));
    }
    validate_macos_start(info.pbi_start_tvsec, info.pbi_start_tvusec)?;
    Ok(ProcessMetadata {
        identity: ProcessIdentity {
            boot_id,
            pid,
            start: NativeStartIdentity::MacOs {
                seconds: info.pbi_start_tvsec,
                microseconds: info.pbi_start_tvusec,
            },
            uid: info.pbi_uid,
        },
        parent_pid: info.pbi_ppid,
        gid: info.pbi_gid,
    })
}

#[cfg(target_os = "macos")]
fn inspect_native(pid: u32) -> io::Result<ProcessSnapshot> {
    let metadata = inspect_metadata_native(pid)?;
    let executable = libproc::proc_pid::pidpath(pid as i32)
        .ok()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    verified_snapshot(metadata, inspect_metadata_native(pid)?, executable)
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn verified_snapshot(
    metadata: ProcessMetadata,
    current: ProcessMetadata,
    executable: Option<PathBuf>,
) -> io::Result<ProcessSnapshot> {
    if metadata != current || executable.as_ref().is_some_and(|path| !path.is_absolute()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "process identity or executable evidence changed",
        ));
    }
    Ok(ProcessSnapshot {
        identity: metadata.identity,
        parent_pid: metadata.parent_pid,
        gid: metadata.gid,
        executable,
    })
}

#[cfg(target_os = "linux")]
fn read_linux(path: &str, limit: u64) -> io::Result<String> {
    use std::{fs::File, io::Read};
    let mut value = String::new();
    File::open(path)?
        .take(limit + 1)
        .read_to_string(&mut value)?;
    if value.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "process metadata too large",
        ));
    }
    Ok(value)
}

#[cfg(any(target_os = "linux", test))]
struct LinuxMetadata {
    identity: ProcessIdentity,
    parent_pid: u32,
    gid: u32,
}

#[cfg(target_os = "linux")]
fn linux_metadata(pid: u32) -> io::Result<LinuxMetadata> {
    let base = format!("/proc/{pid}");
    let stat = read_linux(&format!("{base}/stat"), 8192)?;
    let status = read_linux(&format!("{base}/status"), 65536)?;
    let boot = read_linux("/proc/sys/kernel/random/boot_id", 128)?;
    parse_linux(pid, &stat, &status, &boot)
}

#[cfg(target_os = "linux")]
fn inspect_metadata_native(pid: u32) -> io::Result<ProcessMetadata> {
    let metadata = linux_metadata(pid)?;
    Ok(ProcessMetadata {
        identity: metadata.identity,
        parent_pid: metadata.parent_pid,
        gid: metadata.gid,
    })
}

#[cfg(target_os = "linux")]
fn inspect_native(pid: u32) -> io::Result<ProcessSnapshot> {
    let metadata = inspect_metadata_native(pid)?;
    let executable = std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .filter(|path| path.is_absolute());
    verified_snapshot(metadata, inspect_metadata_native(pid)?, executable)
}

#[cfg(target_os = "linux")]
fn inspect_boundary_native(pid: u32) -> io::Result<BoundaryProcess> {
    let metadata = linux_metadata(pid)?;
    let command = read_linux(&format!("/proc/{pid}/comm"), 256)?;
    let command = command
        .strip_suffix('\n')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid process command"))?;
    if command.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing process command",
        ));
    }
    Ok(BoundaryProcess {
        identity: PublicProcessIdentity::from(&metadata.identity),
        parent_pid: metadata.parent_pid,
        executable: None,
        command: command.to_owned(),
    })
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux(pid: u32, stat: &str, status: &str, boot: &str) -> io::Result<LinuxMetadata> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid process metadata");
    let (head, tail) = stat.rsplit_once(')').ok_or_else(invalid)?;
    let (stat_pid, _) = head.split_once(" (").ok_or_else(invalid)?;
    if stat_pid.parse::<u32>().map_err(|_| invalid())? != pid {
        return Err(invalid());
    }
    let fields: Vec<_> = tail.split_whitespace().collect();
    if matches!(fields.first().copied(), Some("Z" | "X" | "x")) {
        return Err(io::Error::new(io::ErrorKind::NotFound, ProcessExited));
    }
    let number = |index: usize| -> io::Result<u64> {
        fields
            .get(index)
            .ok_or_else(invalid)?
            .parse()
            .map_err(|_| invalid())
    };
    let effective = |key: &str| -> io::Result<u32> {
        let line = status
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .ok_or_else(invalid)?;
        line.split_whitespace()
            .nth(1)
            .ok_or_else(invalid)?
            .parse()
            .map_err(|_| invalid())
    };
    Ok(LinuxMetadata {
        identity: ProcessIdentity {
            boot_id: boot_uuid(boot)?,
            pid,
            start: NativeStartIdentity::LinuxTicks(number(19)?),
            uid: effective("Uid:")?,
        },
        parent_pid: u32::try_from(number(1)?).map_err(|_| invalid())?,
        gid: effective("Gid:")?,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn inspect_metadata_native(_pid: u32) -> io::Result<ProcessMetadata> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "native process identity unavailable",
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn inspect_native(_pid: u32) -> io::Result<ProcessSnapshot> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "native process identity unavailable",
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn inspect_boundary_native(_pid: u32) -> io::Result<BoundaryProcess> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "native process boundary unavailable",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executable_resolution_requires_unchanged_native_identity_and_metadata() -> io::Result<()> {
        let before = ProcessMetadata {
            identity: ProcessIdentity {
                boot_id: "fixture-boot".into(),
                pid: 42,
                start: NativeStartIdentity::LinuxTicks(10),
                uid: 501,
            },
            parent_pid: 20,
            gid: 20,
        };
        for path in ["/fixture/runtime", "/fixture/runtime (deleted)"] {
            assert_eq!(
                verified_snapshot(before.clone(), before.clone(), Some(path.into()))?.identity,
                before.identity
            );
        }
        for field in ["pid", "start", "uid", "boot", "parent", "gid"] {
            let mut changed = before.clone();
            match field {
                "pid" => changed.identity.pid += 1,
                "start" => changed.identity.start = NativeStartIdentity::LinuxTicks(11),
                "uid" => changed.identity.uid += 1,
                "boot" => changed.identity.boot_id = "next-boot".into(),
                "parent" => changed.parent_pid += 1,
                "gid" => changed.gid += 1,
                _ => unreachable!(),
            }
            assert!(
                verified_snapshot(
                    before.clone(),
                    changed.clone(),
                    Some("/fixture/runtime".into())
                )
                .is_err()
            );
            assert!(verified_snapshot(before.clone(), changed, None).is_err());
        }
        for path in ["", "runtime", "runtime (deleted)"] {
            assert!(verified_snapshot(before.clone(), before.clone(), Some(path.into())).is_err());
        }
        assert_eq!(
            verified_snapshot(before.clone(), before, None)?.executable,
            None
        );
        Ok(())
    }

    #[test]
    fn records_older_than_the_process_belong_to_an_earlier_owner_of_its_id() {
        let process = ProcessIdentity {
            boot_id: "fixture-boot".into(),
            pid: 42,
            start: NativeStartIdentity::MacOs {
                seconds: 10_000,
                microseconds: 500_000,
            },
            uid: 501,
        };
        let at = |seconds| UNIX_EPOCH + Duration::from_secs(seconds);
        assert!(process.could_have_written(at(10_001)));
        assert!(process.could_have_written(at(9_950)));
        assert!(!process.could_have_written(at(9_900)));
    }

    #[test]
    fn linux_stat_command_delimiters_and_precision() -> io::Result<()> {
        let stat = "42 (a ) ( command) S 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 987654321 0";
        let value = parse_linux(
            42,
            stat,
            "Uid:\t99\t12\t99\t99\nGid:\t99\t13\t99\t99\n",
            "12345678-1234-1234-1234-123456789abc",
        )?;
        assert_eq!(
            value.identity.start,
            NativeStartIdentity::LinuxTicks(987654321)
        );
        assert_eq!(value.identity.uid, 12);
        assert_eq!(value.gid, 13);
        assert_eq!(value.parent_pid, 1);
        assert!(parse_linux(43, stat, "", "").is_err());
        assert!(parse_linux(42, &stat.replace(" S ", " Z "), "", "").is_err());
        Ok(())
    }

    #[test]
    fn macos_record_rejects_invalid_fields() -> io::Result<()> {
        assert_eq!(
            validate_macos_record(42, 42, 10, 501, 2, b"login\0")?,
            (501, 10, "login".into())
        );
        for (actual, parent, status, command) in [
            (43, 10, 2, b"login\0".as_slice()),
            (42, u32::MAX, 2, b"login\0".as_slice()),
            (42, 10, 5, b"login\0".as_slice()),
            (42, 10, 2, b"login".as_slice()),
            (42, 10, 2, b"\0".as_slice()),
            (42, 10, 2, b"\xff\0".as_slice()),
        ] {
            assert!(validate_macos_record(42, actual, parent, 501, status, command).is_err());
        }
        assert!(validate_macos_start(u64::MAX, 0).is_err());
        assert!(validate_macos_start(0, 1_000_000).is_err());
        validate_macos_start(1, 0)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_boundary_matches_readable_libproc() -> io::Result<()> {
        use libproc::{bsd_info::BSDInfo, proc_pid::pidinfo};
        use psutil::process::os::macos::kinfo_proc;
        assert_eq!(std::mem::size_of::<kinfo_proc>(), 648);
        assert_eq!(std::mem::offset_of!(kinfo_proc, kp_proc.p_un), 0);
        assert_eq!(std::mem::offset_of!(kinfo_proc, kp_proc.p_pid), 40);
        assert_eq!(std::mem::offset_of!(kinfo_proc, kp_proc.p_comm), 243);
        assert_eq!(
            std::mem::offset_of!(kinfo_proc, kp_eproc.e_ucred.cr_uid),
            420
        );
        assert_eq!(std::mem::offset_of!(kinfo_proc, kp_eproc.e_ppid), 560);
        let pid = std::process::id();
        let full = NativeProcessInspector.inspect(pid)?;
        let boundary = NativeProcessInspector.inspect_boundary(pid)?;
        assert_eq!(
            boundary.identity,
            PublicProcessIdentity::from(&full.identity)
        );
        assert_eq!(boundary.parent_pid, full.parent_pid);
        let info = pidinfo::<BSDInfo>(pid as i32, 0).map_err(io::Error::other)?;
        let command: Vec<u8> = info
            .pbi_comm
            .iter()
            .map(|byte| *byte as u8)
            .take_while(|byte| *byte != 0)
            .collect();
        assert_eq!(
            boundary.command.as_bytes().get(..command.len()),
            Some(command.as_slice())
        );
        assert!(command.len() == 15 || command.len() == boundary.command.len());
        assert!(boundary.command.len() <= 16);
        for pid in [pid, full.parent_pid] {
            let info = pidinfo::<BSDInfo>(pid as i32, 0).map_err(io::Error::other)?;
            let (uid, parent, command) = macos_public_record(pid)?;
            assert_eq!(uid, info.pbi_uid);
            assert_eq!(parent, info.pbi_ppid);
            let bytes: Vec<u8> = info
                .pbi_comm
                .iter()
                .map(|byte| *byte as u8)
                .take_while(|byte| *byte != 0)
                .collect();
            assert_eq!(
                command.as_bytes().get(..bytes.len()),
                Some(bytes.as_slice())
            );
        }
        Ok(())
    }

    #[test]
    fn native_self_identity_is_stable() -> io::Result<()> {
        let inspector = NativeProcessInspector;
        let first = inspector.inspect(std::process::id())?;
        assert_eq!(first, inspector.inspect(std::process::id())?);
        assert_eq!(first.identity.pid, std::process::id());
        assert_eq!(
            inspector.inspect_metadata(std::process::id())?,
            ProcessMetadata::from(first.clone())
        );
        for pid in [0, u32::MAX] {
            assert_eq!(
                inspector
                    .inspect_metadata(pid)
                    .err()
                    .map(|error| error.kind()),
                Some(io::ErrorKind::InvalidInput)
            );
        }
        #[cfg(target_os = "macos")]
        {
            use libproc::libproc::{bsd_info::BSDInfo, proc_pid::pidinfo};
            let native =
                pidinfo::<BSDInfo>(std::process::id() as i32, 0).map_err(io::Error::other)?;
            assert_eq!(first.parent_pid, native.pbi_ppid);
            assert_eq!(first.identity.uid, native.pbi_uid);
            assert_eq!(
                first.identity.start,
                NativeStartIdentity::MacOs {
                    seconds: native.pbi_start_tvsec,
                    microseconds: native.pbi_start_tvusec
                }
            );
        }
        Ok(())
    }
}
