use super::super::process::{
    NativeProcessInspector, ProcessExited, ProcessIdentity, ProcessInspector, ProcessMetadata,
};
use nix::errno::Errno;
use nix::unistd::{Pid, getpgid, getsid};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt, io,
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
    proven: bool,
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
    fn signal(&self, pass: &Pass, kill: bool) -> io::Result<()>;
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

    fn signal(&self, pass: &Pass, kill: bool) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        for member in pass.members.iter().rev() {
            signal_member(member, kill)?;
        }
        #[cfg(target_os = "macos")]
        signal_members(pass, kill)?;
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
        proven: true,
        identity: record.identity,
        parent: record.parent_pid,
        group,
        session,
    }))
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Number {
    Group(Pid),
    Session(Pid),
}

impl Member {
    fn numbers(&self) -> [Number; 2] {
        [Number::Group(self.group), Number::Session(self.session)]
    }

    fn leads(&self, number: Number) -> bool {
        let (Number::Group(id) | Number::Session(id)) = number;
        id.as_raw() as u32 == self.identity.pid
    }
}

#[derive(Debug, Default)]
struct Unproven(Vec<(u32, Pid, Pid)>);

impl fmt::Display for Unproven {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Stop unconfirmed. Processes with unproven ownership")?;
        for (pid, group, session) in &self.0 {
            write!(f, " [PID {pid}, PGID {group}, SID {session}]")?;
        }
        Ok(())
    }
}
impl std::error::Error for Unproven {}

pub(crate) fn unproven(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|cause| cause.is::<Unproven>())
}

#[derive(Default)]
pub(crate) struct Pass {
    members: Vec<Member>,
    unproven: Unproven,
    protected: HashSet<Pid>,
}

impl Pass {
    fn empty(&self) -> bool {
        self.members.is_empty() && self.unproven.0.is_empty()
    }

    fn failure(self, message: &'static str) -> io::Error {
        if self.unproven.0.is_empty() {
            io::Error::new(io::ErrorKind::TimedOut, message)
        } else {
            io::Error::new(io::ErrorKind::WouldBlock, self.unproven)
        }
    }
}

fn scan(
    table: &impl ProcessTable,
    root: &ProcessIdentity,
    known: &mut Vec<Member>,
    pending: &mut HashMap<u32, ProcessIdentity>,
) -> io::Result<Pass> {
    let root_pid = pid(root.pid)?;
    if let Some(current) = table.read(root.pid)?
        && current.identity != *root
    {
        return Err(changed());
    }
    let mut trusted = HashSet::from([root.pid]);
    let mut legacy = HashSet::new();
    let mut established = HashSet::from([Number::Group(root_pid), Number::Session(root_pid)]);
    let mut tracked = established.clone();
    let mut saved = HashSet::new();
    for entry in known.iter() {
        let id = entry.identity.pid;
        if !entry.proven && id != root.pid {
            legacy.insert(id);
            continue;
        }
        trusted.insert(id);
        saved.insert((id, entry.group, entry.session));
        tracked.extend(entry.numbers());
        established.extend(entry.numbers().into_iter().filter(|n| entry.leads(*n)));
    }

    let mut records = HashMap::new();
    let mut children = HashMap::<u32, Vec<u32>>::new();
    let mut occupants = HashMap::<Number, Vec<u32>>::new();
    let mut queue = VecDeque::new();
    let listed = table.list(root.uid)?;
    for &candidate in &listed {
        if candidate <= 1 {
            continue;
        }
        let Some(record) = member(table, candidate, root.uid)? else {
            continue;
        };
        if candidate == root.pid && (record.identity != *root || record.group != root_pid) {
            return Err(changed());
        }
        if trusted.contains(&candidate) {
            queue.push_back(candidate);
        }
        children.entry(record.parent).or_default().push(candidate);
        for number in record.numbers() {
            occupants.entry(number).or_default().push(candidate);
        }
        records.insert(candidate, record);
    }
    for previous in std::iter::once(root).chain(known.iter().map(|member| &member.identity)) {
        let listed = records.get(&previous.pid);
        if listed.is_some_and(|r| r.identity != *previous)
            || table
                .read(previous.pid)?
                .is_some_and(|current| current.identity != *previous || listed.is_none())
        {
            return Err(changed());
        }
    }

    let mut pass = Pass::default();
    let mut live = HashSet::new();
    let mut declined = HashSet::new();
    while let Some(id) = queue.pop_front() {
        if legacy.contains(&id) || declined.contains(&id) {
            continue;
        }
        let Some(record) = records.remove(&id) else {
            continue;
        };
        if known.len() + pass.members.len() >= 8192 {
            return Err(changed());
        }
        let fresh = member(table, id, root.uid)?;
        if let Some(current) = &fresh
            && current.identity == record.identity
        {
            for number in record.numbers() {
                if current.numbers().contains(&number) {
                    live.insert(number);
                }
            }
        } else if fresh.is_some() && trusted.contains(&id) {
            return Err(changed());
        }
        for number in record.numbers() {
            tracked.insert(number);
            if record.leads(number) {
                established.insert(number);
            }
            if established.contains(&number)
                && live.contains(&number)
                && let Some(others) = occupants.remove(&number)
            {
                queue.extend(others);
            }
        }
        for child in children.remove(&id).into_iter().flatten() {
            if trusted.contains(&child) || legacy.contains(&child) {
                continue;
            }
            let Some(candidate) = records.get(&child) else {
                continue;
            };
            if table
                .read(child)?
                .is_some_and(|r| r.identity == candidate.identity && r.parent_pid == id)
                && table
                    .read(id)?
                    .is_some_and(|r| r.identity == record.identity)
            {
                queue.push_back(child);
            } else {
                declined.insert(child);
            }
        }
        pass.members.push(record);
    }
    let inherited = known
        .iter()
        .chain(&pass.members)
        .find(|m| m.identity == *root && m.session != root_pid);
    if let Some(root) = inherited {
        tracked.remove(&Number::Session(root.session));
    }
    let previous = std::mem::take(pending);
    for id in listed {
        let Some(record) = records.get(&id) else {
            continue;
        };
        if declined.contains(&id) || previous.get(&id) == Some(&record.identity) {
            if pending.len() >= 8192 {
                return Err(changed());
            }
            pending.insert(id, record.identity.clone());
        }
        if legacy.contains(&id)
            || pending.contains_key(&id)
            || record
                .numbers()
                .iter()
                .any(|number| tracked.contains(number))
        {
            pass.protected.insert(record.group);
            if pass.unproven.0.len() < 8 {
                pass.unproven.0.push((id, record.group, record.session));
            }
        }
    }
    for member in &pass.members {
        if !saved.contains(&(member.identity.pid, member.group, member.session)) {
            known.push(member.clone());
        }
    }
    Ok(pass)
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
fn signal_members(pass: &Pass, kill: bool) -> io::Result<()> {
    use nix::sys::signal::{Signal, killpg};
    let leaders: HashMap<_, _> = pass
        .members
        .iter()
        .filter(|m| m.leads(Number::Group(m.group)))
        .map(|m| ((m.group, m.session), m))
        .collect();
    let mut signalled = HashSet::new();
    for member in pass.members.iter().rev() {
        if pass.protected.contains(&member.group) || signalled.contains(&member.group) {
            continue;
        }
        let Some(leader) = leaders.get(&(member.group, member.session)) else {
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
        signalled.insert(member.group);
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
            .any(|member| member.process.uid != root.uid || member.process.boot_id != root.boot_id)
    {
        return Err(changed());
    }
    if previous_boot(table, root)? {
        return Ok(true);
    }
    let mut known = saved
        .iter()
        .map(|member| {
            Ok(Member {
                proven: member.proven,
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
    let mut persist = |known: &[Member]| {
        let evidence: Vec<_> = known
            .iter()
            .map(|member| StopMember {
                proven: member.proven,
                process: member.identity.clone(),
                parent: member.parent,
                group: member.group.as_raw() as u32,
                session: member.session.as_raw() as u32,
            })
            .collect();
        record(&evidence)
    };
    let mut pending = HashMap::new();
    let mut attempts = 0;
    loop {
        attempts += 1;
        let previous = known.len();
        let pass = scan(table, root, &mut known, &mut pending)?;
        if known.len() != previous {
            persist(&known)?;
        }
        if pass.empty() {
            empty_passes += 1;
            if empty_passes == 2 {
                return Ok(true);
            }
        } else {
            empty_passes = 0;
        }
        if Instant::now() >= deadline || attempts == 256 {
            return Err(pass.failure("process tree stop not confirmed"));
        }
        if !pass.members.is_empty() && grace.is_none() && pass.unproven.0.is_empty() {
            return Ok(false);
        }
        if let Some(grace) = grace
            && !pass.members.is_empty()
        {
            let kill = term_started.is_some_and(|started| started.elapsed() >= grace);
            table.signal(&pass, kill)?;
            term_started.get_or_insert_with(Instant::now);
        }
        table.wait();
    }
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
    let mut pending = HashMap::new();
    let mut attempts = 0;
    loop {
        attempts += 1;
        let mut pass = scan(&NativeProcessInspector, root, &mut known, &mut pending)?;
        pass.members
            .retain(|member| member.identity.pid != root.pid);
        if pass
            .members
            .iter()
            .any(|member| member.group.as_raw() as u32 == root.pid)
        {
            return Err(changed());
        }
        if pass.empty() {
            empty += 1;
            if empty == 2 {
                return Ok(());
            }
        } else {
            empty = 0;
        }
        if started.elapsed() > Duration::from_secs(2) || attempts == 256 {
            return Err(pass.failure("helper child stop not confirmed"));
        }
        let kill = started.elapsed() >= Duration::from_millis(500);
        NativeProcessInspector.signal(&pass, kill)?;
        NativeProcessInspector.wait();
    }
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
