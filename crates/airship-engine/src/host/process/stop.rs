use super::super::process::{NativeProcessInspector, ProcessIdentity, ProcessInspector};
use nix::unistd::{Pid, getpgid, getsid};
use std::{
    io,
    time::{Duration, Instant},
};

fn changed() -> io::Error {
    io::Error::other("process tree identity changed")
}
fn pid(value: u32) -> io::Result<Pid> {
    i32::try_from(value)
        .ok()
        .filter(|pid| *pid > 1)
        .map(Pid::from_raw)
        .ok_or_else(changed)
}

#[cfg(target_os = "macos")]
fn candidates(uid: u32) -> io::Result<Vec<u32>> {
    nix::errno::Errno::clear();
    libproc::processes::pids_by_type(libproc::processes::ProcFilter::ByUID { uid })
}
#[cfg(target_os = "linux")]
fn candidates(_uid: u32) -> io::Result<Vec<u32>> {
    std::fs::read_dir("/proc")?
        .filter_map(|entry| match entry {
            Ok(entry) => entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse().ok())
                .map(Ok),
            Err(error) => Some(Err(error)),
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn zombie(candidate: u32) -> bool {
    psutil::process::os::macos::kinfo_process(candidate)
        .is_ok_and(|info| info.kp_proc.p_pid == candidate as i32 && info.kp_proc.p_stat == 5)
}

fn inspect(value: u32) -> io::Result<Option<super::super::process::ProcessMetadata>> {
    let until = Instant::now() + Duration::from_millis(100);
    loop {
        match NativeProcessInspector.inspect_metadata(value) {
            Ok(record) => return Ok(Some(record)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                #[cfg(target_os = "macos")]
                {
                    if libproc::libproc::proc_pid::pidinfo::<libproc::libproc::bsd_info::BSDInfo>(
                        value as i32,
                        0,
                    )
                    .is_ok_and(|record| record.pbi_pid == value && record.pbi_status == 5)
                        || zombie(value)
                        || !libproc::processes::pids_by_type(libproc::processes::ProcFilter::All)?
                            .contains(&value)
                    {
                        return Ok(None);
                    }
                }
                if Instant::now() >= until {
                    return Err(error);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}
pub(super) fn live(identity: &ProcessIdentity) -> io::Result<bool> {
    Ok(inspect(identity.pid)?.is_some_and(|record| record.identity == *identity))
}

pub(super) fn matching_or_absent(identity: &ProcessIdentity) -> io::Result<()> {
    match inspect(identity.pid)? {
        Some(current) if current.identity != *identity => Err(changed()),
        _ => Ok(()),
    }
}

#[derive(Clone)]
pub struct StopMember {
    pub process: ProcessIdentity,
    pub parent: u32,
    pub group: u32,
    pub session: u32,
}

#[derive(Clone)]
struct Member {
    identity: ProcessIdentity,
    parent: u32,
    group: Pid,
    session: Pid,
}
#[cfg(target_os = "macos")]
fn macos_record(
    candidate: u32,
    root: &ProcessIdentity,
) -> io::Result<Option<(ProcessIdentity, u32)>> {
    use super::super::process::NativeStartIdentity;
    let until = Instant::now() + Duration::from_millis(100);
    loop {
        nix::errno::Errno::clear();
        let result = libproc::libproc::proc_pid::pidinfo::<libproc::libproc::bsd_info::BSDInfo>(
            candidate as i32,
            0,
        );
        match result {
            Ok(info) if info.pbi_status == 5 || info.pbi_uid != root.uid => return Ok(None),
            Ok(info)
                if info.pbi_pid == candidate
                    && matches!(info.pbi_status, 2..=4)
                    && info.pbi_start_tvusec < 1_000_000 =>
            {
                return Ok(Some((
                    ProcessIdentity {
                        boot_id: root.boot_id.clone(),
                        pid: candidate,
                        uid: info.pbi_uid,
                        start: NativeStartIdentity::MacOs {
                            seconds: info.pbi_start_tvsec,
                            microseconds: info.pbi_start_tvusec,
                        },
                    },
                    info.pbi_ppid,
                )));
            }
            result => {
                if zombie(candidate)
                    || !libproc::processes::pids_by_type(libproc::processes::ProcFilter::All)?
                        .contains(&candidate)
                {
                    return Ok(None);
                }
                if Instant::now() >= until {
                    return Err(io::Error::other(
                        result
                            .err()
                            .unwrap_or_else(|| "process metadata changed".into()),
                    ));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

fn scan(
    root: &ProcessIdentity,
    known: &mut Vec<Member>,
    groups: &mut Vec<Pid>,
) -> io::Result<Vec<Member>> {
    let root_pid = pid(root.pid)?;
    if let Some(current) = inspect(root.pid)? {
        if current.identity != *root {
            return Err(changed());
        }
        match (getpgid(Some(root_pid)), getsid(Some(root_pid))) {
            (Ok(group), Ok(session)) if group == root_pid && session == root_pid => {}
            (Err(nix::errno::Errno::ESRCH), _) | (_, Err(nix::errno::Errno::ESRCH))
                if inspect(root.pid)?.is_none() => {}
            _ => return Err(changed()),
        }
    }
    let mut records = Vec::new();
    for candidate in candidates(root.uid)? {
        if candidate <= 1 {
            continue;
        }
        #[cfg(target_os = "macos")]
        let record = match macos_record(candidate, root)? {
            Some(record) => record,
            None => continue,
        };
        #[cfg(target_os = "linux")]
        let record = {
            let boundary = match NativeProcessInspector.inspect_boundary(candidate) {
                Ok(record) => record,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if boundary.identity.uid != root.uid {
                continue;
            }
            let Some(record) = inspect(candidate)? else {
                continue;
            };
            (record.identity, record.parent_pid)
        };
        let current = pid(candidate)?;
        let (group, session) = match (getpgid(Some(current)), getsid(Some(current))) {
            (Ok(group), Ok(session)) => (group, session),
            (Err(nix::errno::Errno::ESRCH), _) | (_, Err(nix::errno::Errno::ESRCH)) => continue,
            _ => return Err(changed()),
        };
        records.push(Member {
            identity: record.0,
            parent: record.1,
            group,
            session,
        });
    }
    for leader in known
        .iter()
        .filter(|member| member.identity.pid == member.group.as_raw() as u32)
    {
        if let Some(current) = inspect(leader.identity.pid)?
            && current.identity != leader.identity
        {
            return Err(changed());
        }
    }
    let mut members = Vec::<Member>::new();
    loop {
        let before = members.len();
        for record in &records {
            if members
                .iter()
                .any(|member| member.identity == record.identity)
            {
                continue;
            }
            let parent_owned = known.iter().chain(members.iter()).any(|parent| {
                parent.identity.pid == record.parent
                    && records
                        .iter()
                        .any(|current| current.identity == parent.identity)
            });
            if record.identity == *root
                || record.session == root_pid
                || groups.contains(&record.group)
                || known.iter().any(|known| known.identity == record.identity)
                || parent_owned
            {
                if !groups.contains(&record.group) {
                    groups.push(record.group);
                }
                members.push(record.clone());
                if known.len() + members.len() > 8192 {
                    return Err(changed());
                }
            }
        }
        if before == members.len() {
            break;
        }
    }
    for previous in known.iter() {
        if !records
            .iter()
            .any(|record| record.identity == previous.identity)
            && let Some(current) = inspect(previous.identity.pid)?
            && (current.identity == previous.identity
                || (current.identity.start == previous.identity.start
                    && current.identity.boot_id == previous.identity.boot_id))
        {
            return Err(changed());
        }
    }
    for member in &members {
        if !known.iter().any(|known| {
            known.identity == member.identity
                && known.group == member.group
                && known.session == member.session
        }) {
            known.push(member.clone());
        }
    }
    Ok(members)
}

#[cfg(target_os = "linux")]
fn bound_pid(fd: &std::os::fd::OwnedFd) -> io::Result<Option<u32>> {
    use std::os::fd::AsRawFd;
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.as_raw_fd()))?;
    Ok(info.lines().find_map(|line| {
        line.strip_prefix("Pid:")
            .and_then(|pid| pid.trim().parse::<u32>().ok())
    }))
}
#[cfg(target_os = "linux")]
fn bind_member(member: &Member) -> io::Result<Option<std::os::fd::OwnedFd>> {
    use rustix::process::{PidfdFlags, pidfd_open};
    let target = rustix::process::Pid::from_raw(member.identity.pid as i32).ok_or_else(changed)?;
    let fd = match pidfd_open(target, PidfdFlags::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::SRCH) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if bound_pid(&fd)? != Some(member.identity.pid) || !live(&member.identity)? {
        return Ok(None);
    }
    if bound_pid(&fd)? != Some(member.identity.pid) {
        return Ok(None);
    }
    Ok(Some(fd))
}
#[cfg(target_os = "linux")]
fn send_bound(fd: &std::os::fd::OwnedFd, kill: bool) -> io::Result<()> {
    use rustix::process::{Signal, pidfd_send_signal};
    match pidfd_send_signal(fd, if kill { Signal::KILL } else { Signal::TERM }) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}
#[cfg(target_os = "linux")]
fn signal_member(member: &Member, kill: bool) -> io::Result<()> {
    if let Some(fd) = bind_member(member)? {
        send_bound(&fd, kill)?;
    }
    Ok(())
}
#[cfg(target_os = "macos")]
fn signal_members(members: &[Member], known: &[Member], kill: bool) -> io::Result<()> {
    use nix::sys::signal::{Signal, killpg};
    let mut signalled = Vec::new();
    for member in members.iter().rev() {
        if signalled.contains(&member.group) {
            continue;
        }
        let Some(leader) = known.iter().find(|leader| {
            leader.identity.pid == member.group.as_raw() as u32
                && leader.group == member.group
                && leader.session == member.session
        }) else {
            continue;
        };
        if !live(&leader.identity)? {
            continue;
        }
        if getpgid(Some(pid(member.identity.pid)?)).ok() != Some(member.group)
            || getsid(Some(pid(member.identity.pid)?)).ok() != Some(member.session)
            || !live(&member.identity)?
            || getpgid(Some(pid(leader.identity.pid)?)).ok() != Some(member.group)
            || getsid(Some(pid(leader.identity.pid)?)).ok() != Some(leader.session)
            || !live(&leader.identity)?
        {
            continue;
        }
        match killpg(
            member.group,
            if kill {
                Signal::SIGKILL
            } else {
                Signal::SIGTERM
            },
        ) {
            Ok(()) | Err(nix::errno::Errno::ESRCH) => {}
            Err(error) => return Err(error.into()),
        }
        signalled.push(member.group);
    }
    Ok(())
}

pub fn stop_tree(root: &ProcessIdentity, grace: Duration) -> io::Result<()> {
    stop_tree_recorded(root, grace, &[], |_| Ok(()))
}

pub fn stop_tree_recorded(
    root: &ProcessIdentity,
    grace: Duration,
    saved: &[StopMember],
    mut record: impl FnMut(&[StopMember]) -> io::Result<()>,
) -> io::Result<()> {
    if grace > Duration::from_secs(5) || root.pid == std::process::id() {
        return Err(changed());
    }
    let owner = NativeProcessInspector
        .inspect_metadata(std::process::id())?
        .identity;
    if owner.uid != root.uid {
        return Err(changed());
    }
    if owner.boot_id != root.boot_id {
        return if owner.boot_id.is_empty() || root.boot_id.is_empty() {
            Err(changed())
        } else {
            Ok(())
        };
    }
    if saved.len() > 8192
        || saved
            .iter()
            .any(|member| member.process.uid != root.uid || member.process.boot_id != root.boot_id)
    {
        return Err(changed());
    }
    let mut known = saved
        .iter()
        .map(|member| {
            Ok(Member {
                identity: member.process.clone(),
                parent: member.parent,
                group: pid(member.group)?,
                session: pid(member.session)?,
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let mut groups = vec![pid(root.pid)?];
    for member in &known {
        if !groups.contains(&member.group) {
            groups.push(member.group);
        }
    }
    let started = Instant::now();
    let deadline = started + grace + Duration::from_secs(2);
    let mut empty_passes = 0;
    let mut term_started = None::<Instant>;
    for _ in 0..256 {
        let members = scan(root, &mut known, &mut groups)?;
        let evidence: Vec<_> = known
            .iter()
            .map(|member| StopMember {
                process: member.identity.clone(),
                parent: member.parent,
                group: member.group.as_raw() as u32,
                session: member.session.as_raw() as u32,
            })
            .collect();
        record(&evidence)?;
        if members.is_empty() {
            empty_passes += 1;
            if empty_passes == 2 {
                return Ok(());
            }
        } else {
            empty_passes = 0;
        }
        if Instant::now() >= deadline {
            break;
        }
        let kill = term_started.is_some_and(|started| started.elapsed() >= grace);
        #[cfg(target_os = "linux")]
        for member in members.iter().rev() {
            signal_member(member, kill)?;
        }
        #[cfg(target_os = "macos")]
        signal_members(&members, &known, kill)?;
        term_started.get_or_insert_with(Instant::now);
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "process tree stop not confirmed",
    ))
}

pub(crate) fn helper_children(root: &ProcessIdentity) -> io::Result<()> {
    if root.pid != std::process::id()
        || NativeProcessInspector.inspect_metadata(root.pid)?.identity != *root
    {
        return Err(changed());
    }
    let mut known = Vec::new();
    let mut groups = vec![pid(root.pid)?];
    let started = Instant::now();
    let mut empty = 0;
    for _ in 0..256 {
        let members = scan(root, &mut known, &mut groups)?
            .into_iter()
            .filter(|member| member.identity.pid != root.pid)
            .collect::<Vec<_>>();
        if members
            .iter()
            .any(|member| member.group.as_raw() as u32 == root.pid)
        {
            return Err(changed());
        }
        if members.is_empty() {
            empty += 1;
            if empty == 2 {
                return Ok(());
            }
        } else {
            empty = 0;
        }
        if started.elapsed() > Duration::from_secs(2) {
            break;
        }
        let kill = started.elapsed() >= Duration::from_millis(500);
        #[cfg(target_os = "linux")]
        for member in members.iter().rev() {
            signal_member(member, kill)?;
        }
        #[cfg(target_os = "macos")]
        signal_members(&members, &known, kill)?;
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "helper child stop not confirmed",
    ))
}

#[cfg(test)]
mod boot_tests {
    use super::*;

    #[test]
    fn tree_from_an_earlier_boot_is_already_stopped() -> io::Result<()> {
        let mut root = NativeProcessInspector
            .inspect_metadata(std::process::id())?
            .identity;
        root.pid = u32::MAX;
        root.boot_id = "fixture-earlier-boot".into();
        stop_tree(&root, Duration::from_millis(500))?;
        root.boot_id.clear();
        assert!(stop_tree(&root, Duration::from_millis(500)).is_err());
        Ok(())
    }

    #[test]
    fn a_reused_process_id_is_never_signalled() -> io::Result<()> {
        use crate::host::process::NativeStartIdentity;
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()?;
        let result = (|| {
            let mut original = NativeProcessInspector
                .inspect_metadata(child.id())?
                .identity;
            match &mut original.start {
                NativeStartIdentity::LinuxTicks(ticks) => *ticks -= 1,
                NativeStartIdentity::MacOs { seconds, .. } => *seconds -= 1,
            }
            assert!(stop_tree(&original, Duration::ZERO).is_err());
            std::thread::sleep(Duration::from_millis(50));
            child.try_wait()
        })();
        child.kill()?;
        child.wait()?;
        assert!(result?.is_none());
        Ok(())
    }
}
