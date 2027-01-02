use super::super::process::{
    NativeProcessInspector, ProcessExited, ProcessIdentity, ProcessInspector, ProcessMetadata,
};
use nix::errno::Errno;
use nix::unistd::{Pid, getpgid, getsid};
use std::{
    collections::HashSet,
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

fn lookup(
    result: io::Result<ProcessMetadata>,
    probe: impl FnOnce() -> nix::Result<Pid>,
) -> io::Result<Option<ProcessMetadata>> {
    let error = match result {
        Ok(record) => return Ok(Some(record)),
        Err(error) => error,
    };
    if error.get_ref().is_some_and(|e| e.is::<ProcessExited>()) {
        return Ok(None);
    }
    if error.raw_os_error() != Some(Errno::ESRCH as i32)
        && error.raw_os_error() != Some(Errno::ENOENT as i32)
    {
        return Err(error);
    }
    match probe() {
        Err(Errno::ESRCH) => Ok(None),
        Err(cause) => Err(cause.into()),
        Ok(_) => Err(changed()),
    }
}

fn inspect(value: u32) -> io::Result<Option<ProcessMetadata>> {
    let target = pid(value)?;
    let until = Instant::now() + Duration::from_millis(100);
    loop {
        match lookup(NativeProcessInspector.inspect_metadata(value), || {
            getsid(Some(target))
        }) {
            Err(error) => {
                #[cfg(target_os = "macos")]
                if error.kind() == io::ErrorKind::Other && zombie(value) {
                    return Ok(None);
                }
                if error.kind() == io::ErrorKind::PermissionDenied || Instant::now() >= until {
                    return Err(error);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            result => return result,
        }
    }
}

fn previous_boot(table: &impl ProcessTable, identity: &ProcessIdentity) -> io::Result<bool> {
    let owner = table.owner()?;
    if owner.uid != identity.uid || owner.boot_id.is_empty() || identity.boot_id.is_empty() {
        return Err(changed());
    }
    Ok(owner.boot_id != identity.boot_id)
}

pub(crate) fn process_absent(identity: &ProcessIdentity) -> io::Result<bool> {
    Ok(previous_boot(&NativeProcessInspector, identity)? || inspect(identity.pid)?.is_none())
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
    pub proven: bool,
    pub process: ProcessIdentity,
    pub parent: u32,
    pub group: u32,
    pub session: u32,
}

#[derive(Clone)]
pub(crate) struct Member {
    identity: ProcessIdentity,
    parent: u32,
    group: Pid,
    session: Pid,
}

pub(crate) trait ProcessTable {
    fn owner(&self) -> io::Result<ProcessIdentity>;
    fn list(&self, uid: u32) -> io::Result<Vec<u32>>;
    fn read(&self, value: u32) -> io::Result<Option<ProcessMetadata>>;
    fn location(&self, target: Pid) -> nix::Result<(Pid, Pid)>;
    fn signal(&self, members: &[Member], known: &[Member], kill: bool) -> io::Result<()>;
    fn wait(&self);
}

impl ProcessTable for NativeProcessInspector {
    fn owner(&self) -> io::Result<ProcessIdentity> {
        Ok(self.inspect_metadata(std::process::id())?.identity)
    }
    fn list(&self, uid: u32) -> io::Result<Vec<u32>> {
        let listed = candidates(uid)?;
        if !listed.contains(&std::process::id()) {
            return Err(changed());
        }
        Ok(listed)
    }

    fn read(&self, value: u32) -> io::Result<Option<ProcessMetadata>> {
        inspect(value)
    }

    fn location(&self, target: Pid) -> nix::Result<(Pid, Pid)> {
        Ok((getpgid(Some(target))?, getsid(Some(target))?))
    }

    fn signal(&self, members: &[Member], _known: &[Member], kill: bool) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        for member in members.iter().rev() {
            signal_member(member, kill)?;
        }
        #[cfg(target_os = "macos")]
        signal_groups(self, members, _known, kill, nix::sys::signal::killpg)?;
        Ok(())
    }

    fn wait(&self) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn member(table: &impl ProcessTable, value: u32, uid: u32) -> io::Result<Option<Member>> {
    let Some(record) = table.read(value)?.filter(|r| r.identity.uid == uid) else {
        return Ok(None);
    };
    let (group, session) = match table.location(pid(value)?) {
        Ok(location) => location,
        Err(Errno::ESRCH) if table.read(value)?.is_none() => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(Some(Member {
        identity: record.identity,
        parent: record.parent_pid,
        group,
        session,
    }))
}

fn scan(
    table: &impl ProcessTable,
    root: &ProcessIdentity,
    known: &mut Vec<Member>,
) -> io::Result<Vec<Member>> {
    let root_pid = pid(root.pid)?;
    if let Some(current) = table.read(root.pid)?
        && current.identity != *root
    {
        return Err(changed());
    }
    let mut records = Vec::new();
    for candidate in table.list(root.uid)? {
        if candidate <= 1 {
            continue;
        }
        let Some(record) = member(table, candidate, root.uid)? else {
            continue;
        };
        if candidate == root.pid && (record.identity != *root || record.group != root_pid)
            || record.group == root_pid && record.session != root_pid
        {
            return Err(changed());
        }
        if known.iter().any(|previous| {
            previous.identity.pid == candidate && previous.identity != record.identity
                || previous.group == record.group && previous.session != record.session
        }) {
            return Err(changed());
        }
        if known
            .iter()
            .any(|saved| saved.session.as_raw() as u32 == candidate)
            && candidate != root.pid
            && !known.iter().any(|leader| {
                leader.identity == record.identity && leader.session == record.session
            })
        {
            return Err(changed());
        }
        records.push(record);
    }
    for previous in std::iter::once(root).chain(known.iter().map(|member| &member.identity)) {
        if let Some(current) = table.read(previous.pid)?
            && (current.identity != *previous
                || !records.iter().any(|record| record.identity == *previous))
        {
            return Err(changed());
        }
    }
    let mut members = Vec::<Member>::new();
    let mut live_sessions = HashSet::new();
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
            let session_owned = live_sessions.contains(&record.session)
                && (record.session == root_pid
                    || known.iter().chain(&members).any(|leader| {
                        leader.session == record.session
                            && leader.identity.pid == record.session.as_raw() as u32
                    }));
            if record.identity == *root
                || known.iter().any(|saved| saved.identity == record.identity)
                || parent_owned
                || session_owned
            {
                if !live_sessions.contains(&record.session)
                    && member(table, record.identity.pid, root.uid)?.is_some_and(|current| {
                        current.identity == record.identity && current.session == record.session
                    })
                {
                    live_sessions.insert(record.session);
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
fn signal_groups(
    table: &impl ProcessTable,
    members: &[Member],
    known: &[Member],
    kill: bool,
    mut send: impl FnMut(Pid, nix::sys::signal::Signal) -> nix::Result<()>,
) -> io::Result<()> {
    use nix::sys::signal::Signal;
    let live = |identity: &ProcessIdentity| -> io::Result<bool> {
        Ok(table
            .read(identity.pid)?
            .is_some_and(|record| record.identity == *identity))
    };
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
        if table.location(pid(member.identity.pid)?).ok() != Some((member.group, member.session))
            || !live(&member.identity)?
            || table.location(pid(leader.identity.pid)?).ok()
                != Some((leader.group, leader.session))
            || !live(&leader.identity)?
        {
            continue;
        }
        match send(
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
    record: impl FnMut(&[StopMember]) -> io::Result<()>,
) -> io::Result<()> {
    if confirm_tree(&NativeProcessInspector, root, Some(grace), saved, record)? {
        Ok(())
    } else {
        Err(changed())
    }
}

pub(crate) fn tree_absent(
    table: &impl ProcessTable,
    root: &ProcessIdentity,
    saved: &[StopMember],
    record: impl FnMut(&[StopMember]) -> io::Result<()>,
) -> io::Result<bool> {
    confirm_tree(table, root, None, saved, record)
}

fn confirm_tree(
    table: &impl ProcessTable,
    root: &ProcessIdentity,
    grace: Option<Duration>,
    saved: &[StopMember],
    mut record: impl FnMut(&[StopMember]) -> io::Result<()>,
) -> io::Result<bool> {
    if grace.is_some_and(|time| time > Duration::from_secs(5)) || root.pid == std::process::id() {
        return Err(changed());
    }
    if saved.len() > 8192
        || saved
            .iter()
            .filter(|member| member.proven)
            .any(|member| member.process.uid != root.uid || member.process.boot_id != root.boot_id)
    {
        return Err(changed());
    }
    if previous_boot(table, root)? {
        return Ok(true);
    }
    let mut known = saved
        .iter()
        .filter(|member| member.proven)
        .map(|member| {
            Ok(Member {
                identity: member.process.clone(),
                parent: member.parent,
                group: pid(member.group)?,
                session: pid(member.session)?,
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let started = Instant::now();
    let deadline = started + grace.unwrap_or_default() + Duration::from_secs(2);
    let mut empty_passes = 0;
    let mut term_started = None::<Instant>;
    let mut evidence = saved.to_vec();
    let mut persist = |added: &[Member]| {
        let additions = added.iter().map(|member| StopMember {
            proven: true,
            process: member.identity.clone(),
            parent: member.parent,
            group: member.group.as_raw() as u32,
            session: member.session.as_raw() as u32,
        });
        for member in additions {
            let mut found = false;
            for entry in &mut evidence[..saved.len()] {
                if entry.process == member.process
                    && entry.group == member.group
                    && entry.session == member.session
                {
                    entry.proven = true;
                    found = true;
                }
            }
            if !found {
                if evidence.len() == 8192 {
                    return Err(changed());
                }
                evidence.push(member);
            }
        }
        record(&evidence)
    };
    for _ in 0..256 {
        let previous = known.len();
        let members = scan(table, root, &mut known)?;
        if known.len() != previous {
            persist(&known[previous..])?;
        }
        if members.is_empty() {
            empty_passes += 1;
            if empty_passes == 2 {
                return Ok(true);
            }
        } else {
            empty_passes = 0;
        }
        if Instant::now() >= deadline {
            break;
        }
        if !members.is_empty() {
            let Some(grace) = grace else {
                return Ok(false);
            };
            let kill = term_started.is_some_and(|started| started.elapsed() >= grace);
            table.signal(&members, &known, kill)?;
            term_started.get_or_insert_with(Instant::now);
        }
        table.wait();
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
    let started = Instant::now();
    let mut empty = 0;
    for _ in 0..256 {
        let members = scan(&NativeProcessInspector, root, &mut known)?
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
        NativeProcessInspector.signal(&members, &known, kill)?;
        NativeProcessInspector.wait();
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "helper child stop not confirmed",
    ))
}

#[cfg(test)]
#[path = "stop_tests.rs"]
mod stop_tests;

#[cfg(test)]
mod boot_tests {
    use super::*;

    #[test]
    fn tree_from_an_earlier_boot_is_already_stopped() -> io::Result<()> {
        let mut root = NativeProcessInspector
            .inspect_metadata(std::process::id())?
            .identity;
        assert!(!process_absent(&root)?);
        root.boot_id = "fixture-earlier-boot".into();
        assert!(process_absent(&root)?);
        root.pid = u32::MAX;
        stop_tree(&root, Duration::from_millis(500))?;
        root.boot_id.clear();
        assert!(process_absent(&root).is_err());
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
