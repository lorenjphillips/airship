use std::{io, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeStartIdentity {
    LinuxTicks(u64),
    MacOs { seconds: u64, microseconds: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub boot_id: String,
    pub pid: u32,
    pub start: NativeStartIdentity,
    pub uid: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessSnapshot {
    pub identity: ProcessIdentity,
    pub parent_pid: u32,
    pub gid: u32,
    pub executable: PathBuf,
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
    fn inspect_boundary(&self, pid: u32) -> io::Result<BoundaryProcess>;
}

pub struct NativeProcessInspector;

impl ProcessInspector for NativeProcessInspector {
    fn inspect(&self, pid: u32) -> io::Result<ProcessSnapshot> {
        if pid == 0 || pid > i32::MAX as u32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid process ID",
            ));
        }
        inspect_native(pid)
    }

    fn inspect_boundary(&self, pid: u32) -> io::Result<BoundaryProcess> {
        if pid == 0 || pid > i32::MAX as u32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid process ID",
            ));
        }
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
    let value = sysctl::Ctl::new("kern.bootsessionuuid")
        .and_then(|ctl| ctl.value_string())
        .map_err(io::Error::other)?;
    boot_uuid(&value)
}

#[cfg(target_os = "macos")]
fn inspect_boundary_native(pid: u32) -> io::Result<BoundaryProcess> {
    use psutil::process::os::macos::kinfo_process;
    let info = kinfo_process(pid)
        .map_err(|error| io::Error::other(format!("read boundary kinfo_proc: {error}")))?;
    if info.kp_proc.p_pid != pid as i32 || !matches!(info.kp_proc.p_stat, 2..=4) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "process is not live",
        ));
    }
    let bytes: Vec<u8> = info.kp_proc.p_comm.iter().map(|byte| *byte as u8).collect();
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .filter(|end| *end > 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid boundary command"))?;
    let command =
        std::str::from_utf8(bytes.get(..end).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "truncated boundary command")
        })?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
        .to_owned();
    Ok(BoundaryProcess {
        identity: PublicProcessIdentity {
            boot_id: native_boot_id()?,
            pid,
            uid: info.kp_eproc.e_ucred.cr_uid,
        },
        parent_pid: u32::try_from(info.kp_eproc.e_ppid)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
        command,
        executable: libproc::proc_pid::pidpath(pid as i32)
            .ok()
            .map(PathBuf::from),
    })
}

#[cfg(target_os = "macos")]
fn inspect_native(pid: u32) -> io::Result<ProcessSnapshot> {
    use libproc::libproc::{
        bsd_info::BSDInfo,
        proc_pid::{pidinfo, pidpath},
    };
    let boot_id = native_boot_id()?;
    let info = pidinfo::<BSDInfo>(pid as i32, 0)
        .map_err(|error| io::Error::other(format!("read process metadata: {error}")))?;
    if info.pbi_pid != pid || info.pbi_status == 5 || info.pbi_start_tvusec >= 1_000_000 {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "process is not live",
        ));
    }
    Ok(ProcessSnapshot {
        identity: ProcessIdentity {
            boot_id: boot_uuid(&boot_id)?,
            pid,
            start: NativeStartIdentity::MacOs {
                seconds: info.pbi_start_tvsec,
                microseconds: info.pbi_start_tvusec,
            },
            uid: info.pbi_uid,
        },
        parent_pid: info.pbi_ppid,
        gid: info.pbi_gid,
        executable: PathBuf::from(
            pidpath(pid as i32).map_err(|error| {
                io::Error::other(format!("read process executable path: {error}"))
            })?,
        ),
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
fn inspect_native(pid: u32) -> io::Result<ProcessSnapshot> {
    let metadata = linux_metadata(pid)?;
    Ok(ProcessSnapshot {
        identity: metadata.identity,
        parent_pid: metadata.parent_pid,
        gid: metadata.gid,
        executable: std::fs::read_link(format!("/proc/{pid}/exe"))?,
    })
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
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "process is not live",
        ));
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

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_boundary_matches_readable_libproc() -> io::Result<()> {
        use libproc::{bsd_info::BSDInfo, proc_pid::pidinfo};
        use psutil::process::os::macos::kinfo_proc;
        assert_eq!(std::mem::size_of::<kinfo_proc>(), 648);
        assert_eq!(
            std::mem::offset_of!(kinfo_proc, kp_proc.p_un.p_starttime),
            0
        );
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
        Ok(())
    }

    #[test]
    fn native_self_identity_is_stable() -> io::Result<()> {
        let inspector = NativeProcessInspector;
        let first = inspector.inspect(std::process::id())?;
        assert_eq!(first, inspector.inspect(std::process::id())?);
        assert_eq!(first.identity.pid, std::process::id());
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
