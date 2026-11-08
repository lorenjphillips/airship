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
fn live(identity: &ProcessIdentity) -> io::Result<bool> {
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    #[ignore = "requires disposable Linux containment"]
    fn linux_stop_includes_term_birth_and_dead_root_members() -> io::Result<()> {
        if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1")
            || !std::path::Path::new("/tmp/pidfd-contained").is_file()
        {
            return Err(io::Error::other("contained process fixture required"));
        }
        let mut child=Command::new("/usr/bin/setsid").args(["/bin/sh","-c","trap 'trap \"\" TERM; /bin/sleep 6 & printf %s \"$!\" > /tmp/term-child; wait' TERM; printf ready > /tmp/term-root; while :; do /bin/sleep 0.05; done"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        let until = Instant::now() + Duration::from_secs(3);
        while !std::path::Path::new("/tmp/term-root").exists() {
            if Instant::now() >= until {
                child.kill()?;
                child.wait()?;
                return Err(changed());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let identity = NativeProcessInspector
            .inspect_metadata(child.id())?
            .identity;
        stop_tree(&identity, Duration::from_millis(100))?;
        child.wait()?;
        let born: u32 = std::fs::read_to_string("/tmp/term-child")?
            .parse()
            .map_err(io::Error::other)?;
        assert!(inspect(born)?.is_none());
        let mut child=Command::new("/usr/bin/setsid").args(["/bin/sh","-c","/bin/sleep 6 & printf %s \"$!\" > /tmp/orphan-child; while [ ! -f /tmp/exit-root ]; do /bin/sleep 0.02; done"])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        let until = Instant::now() + Duration::from_secs(3);
        while !std::path::Path::new("/tmp/orphan-child").exists() {
            if Instant::now() >= until {
                child.kill()?;
                child.wait()?;
                return Err(changed());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let identity = NativeProcessInspector
            .inspect_metadata(child.id())?
            .identity;
        let orphan: u32 = std::fs::read_to_string("/tmp/orphan-child")?
            .parse()
            .map_err(io::Error::other)?;
        std::fs::write("/tmp/exit-root", "exit")?;
        child.wait()?;
        assert!(inspect(orphan)?.is_some());
        stop_tree(&identity, Duration::from_millis(100))?;
        assert!(inspect(orphan)?.is_none());
        std::fs::write(
            "/tmp/group-parent.sh",
            "/bin/sh /tmp/group-before.sh & printf %s \"$!\" > /tmp/group-child; wait",
        )?;
        std::fs::write(
            "/tmp/group-before.sh",
            "while [ ! -f /tmp/change-session ]; do /bin/sleep 0.02; done; exec /usr/bin/setsid /bin/sh /tmp/group-after.sh",
        )?;
        std::fs::write(
            "/tmp/group-after.sh",
            "printf ready > /tmp/new-session; while [ ! -f /tmp/birth-detached ]; do /bin/sleep 0.02; done; /bin/sleep 6 & printf %s \"$!\" > /tmp/detached-child",
        )?;
        let mut child = Command::new("/usr/bin/setsid")
            .args(["/bin/sh", "/tmp/group-parent.sh"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let until = Instant::now() + Duration::from_secs(3);
        while !std::path::Path::new("/tmp/group-child").exists() {
            if Instant::now() >= until {
                child.kill()?;
                child.wait()?;
                return Err(changed());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let identity = NativeProcessInspector
            .inspect_metadata(child.id())?
            .identity;
        let group_child: u32 = std::fs::read_to_string("/tmp/group-child")?
            .parse()
            .map_err(io::Error::other)?;
        let mut saved = Vec::new();
        assert!(
            stop_tree_recorded(&identity, Duration::from_millis(100), &[], |members| {
                saved = members.to_vec();
                Err(io::Error::other("fixture cut before signalling"))
            })
            .is_err()
        );
        std::fs::write("/tmp/change-session", "change")?;
        let until = Instant::now() + Duration::from_secs(3);
        while !std::path::Path::new("/tmp/new-session").exists() {
            if Instant::now() >= until {
                child.kill()?;
                child.wait()?;
                return Err(changed());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let old = saved.clone();
        assert!(
            stop_tree_recorded(&identity, Duration::from_millis(100), &old, |members| {
                saved = members.to_vec();
                Err(io::Error::other("fixture cut after group change"))
            })
            .is_err()
        );
        assert!(saved.iter().any(|member| member.process.pid == group_child
            && member.group == group_child
            && member.session == group_child));
        std::fs::write("/tmp/birth-detached", "birth")?;
        child.wait()?;
        let detached: u32 = std::fs::read_to_string("/tmp/detached-child")?
            .parse()
            .map_err(io::Error::other)?;
        stop_tree_recorded(&identity, Duration::from_millis(100), &saved, |_| Ok(()))?;
        assert!(inspect(detached)?.is_none());
        Ok(())
    }

    #[test]
    #[ignore = "requires disposable Linux containment"]
    fn pidfd_exit_between_verification_and_dispatch() -> io::Result<()> {
        if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1")
            || !std::path::Path::new("/tmp/pidfd-contained").is_file()
        {
            return Err(io::Error::other("contained pidfd fixture required"));
        }
        let mut original = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let identity = NativeProcessInspector
            .inspect_metadata(original.id())?
            .identity;
        let member = Member {
            identity: identity.clone(),
            parent: std::process::id(),
            group: getpgid(Some(pid(original.id())?)).map_err(io::Error::from)?,
            session: getsid(Some(pid(original.id())?)).map_err(io::Error::from)?,
        };
        let fd = bind_member(&member)?.ok_or_else(changed)?;
        let mut stale = member.clone();
        stale.identity.boot_id.clear();
        assert!(bind_member(&stale)?.is_none());
        original.kill()?;
        original.wait()?;
        let mut replacement = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let replacement_identity = NativeProcessInspector
            .inspect_metadata(replacement.id())?
            .identity;
        let outcome = (|| {
            assert_eq!(bound_pid(&fd)?, None);
            send_bound(&fd, false)?;
            send_bound(&fd, true)?;
            assert!(replacement.try_wait()?.is_none());
            assert_eq!(
                NativeProcessInspector
                    .inspect_metadata(replacement.id())?
                    .identity,
                replacement_identity
            );
            Ok(())
        })();
        replacement.kill()?;
        replacement.wait()?;
        outcome
    }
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
}
