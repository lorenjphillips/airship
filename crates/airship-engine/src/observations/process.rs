use crate::host::process::{NativeProcessInspector, ProcessIdentity, ProcessInspector};
use std::{
    io,
    path::PathBuf,
    time::{Duration, Instant},
};

pub fn descendants(root: &ProcessIdentity) -> io::Result<Vec<ProcessIdentity>> {
    descendants_with_budget(root, &mut crate::runtimes::ReadBudget::default())
}
pub fn descendants_with_budget(
    root: &ProcessIdentity,
    budget: &mut crate::runtimes::ReadBudget,
) -> io::Result<Vec<ProcessIdentity>> {
    DescendantDiscovery::default()
        .poll(root, budget)?
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                "process observation budget reached",
            )
        })
}

#[derive(Default)]
pub struct DescendantDiscovery {
    processes: Vec<crate::host::process::ProcessSnapshot>,
    next: usize,
    children: Option<(Vec<u32>, usize)>,
    verified: Vec<ProcessIdentity>,
    verification: usize,
}

impl DescendantDiscovery {
    pub fn poll(
        &mut self,
        root: &ProcessIdentity,
        budget: &mut crate::runtimes::ReadBudget,
    ) -> io::Result<Option<Vec<ProcessIdentity>>> {
        self.poll_with(root, budget, &NativeProcessInspector, children)
    }

    fn poll_with(
        &mut self,
        root: &ProcessIdentity,
        budget: &mut crate::runtimes::ReadBudget,
        inspector: &impl ProcessInspector,
        mut children: impl FnMut(u32) -> io::Result<Vec<u32>>,
    ) -> io::Result<Option<Vec<ProcessIdentity>>> {
        let current = inspector.inspect(root.pid)?;
        if current.identity != *root
            || self
                .processes
                .first()
                .is_some_and(|saved| saved.identity != *root)
        {
            return Err(io::Error::other("launch identity changed"));
        }
        if self.processes.is_empty() {
            self.processes.push(current);
        }
        while self.next < self.processes.len() {
            if !budget.available() {
                return Ok(None);
            }
            let parent = &self.processes[self.next].identity;
            if self.children.is_none() {
                if !inspector
                    .inspect(parent.pid)
                    .is_ok_and(|current| current.identity == *parent)
                {
                    self.next += 1;
                    continue;
                }
                let pids = children(parent.pid)?;
                if pids.len() > 4096 {
                    return Err(io::Error::other("process observation bound reached"));
                }
                self.children = Some((pids, 0));
                budget.consume(1);
            }
            let Some((pids, next)) = self.children.as_mut() else {
                return Err(io::Error::other("process discovery state unavailable"));
            };
            if *next == pids.len() {
                self.children = None;
                self.next += 1;
                continue;
            }
            if !budget.available() {
                return Ok(None);
            }
            let pid = pids[*next];
            *next += 1;
            budget.consume(1);
            let Ok(child) = inspector.inspect(pid) else {
                continue;
            };
            if child.parent_pid == parent.pid
                && child.identity.uid == root.uid
                && !self
                    .processes
                    .iter()
                    .any(|saved| saved.identity == child.identity)
            {
                if self.processes.len() >= 64 {
                    return Err(io::Error::other("process observation bound reached"));
                }
                self.processes.push(child);
            }
        }
        while self.verification < self.processes.len() {
            if !budget.available() {
                return Ok(None);
            }
            let saved = &self.processes[self.verification];
            self.verification += 1;
            budget.consume(1);
            if inspector.inspect(saved.identity.pid).is_ok_and(|current| {
                current.identity == saved.identity
                    && current.parent_pid == saved.parent_pid
                    && (saved.identity == *root
                        || self
                            .verified
                            .iter()
                            .any(|parent| parent.pid == current.parent_pid))
            }) {
                self.verified.push(saved.identity.clone());
            }
        }
        if inspector.inspect(root.pid)?.identity != *root {
            return Err(io::Error::other("launch identity changed"));
        }
        let complete = std::mem::take(&mut self.verified);
        *self = Self::default();
        Ok(Some(complete))
    }
}

#[cfg(target_os = "macos")]
fn children(pid: u32) -> io::Result<Vec<u32>> {
    nix::errno::Errno::clear();
    libproc::processes::pids_by_type(libproc::processes::ProcFilter::ByParentProcess { ppid: pid })
        .map_err(io::Error::other)
}

#[cfg(target_os = "linux")]
fn children(pid: u32) -> io::Result<Vec<u32>> {
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(format!("/proc/{pid}/task/{pid}/children"))?
        .take(4097)
        .read_to_string(&mut text)?;
    if text.len() > 4096 {
        return Err(io::Error::other("process observation bound reached"));
    }
    text.split_whitespace()
        .map(|pid| pid.parse().map_err(io::Error::other))
        .collect()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn children(_pid: u32) -> io::Result<Vec<u32>> {
    Err(io::Error::other("process inspection unavailable"))
}

pub fn open_files(process: &ProcessIdentity) -> io::Result<Vec<crate::runtimes::OpenFile>> {
    open_files_with_budget(process, &mut crate::runtimes::ReadBudget::default())
}
pub fn open_files_with_budget(
    process: &ProcessIdentity,
    budget: &mut crate::runtimes::ReadBudget,
) -> io::Result<Vec<crate::runtimes::OpenFile>> {
    if !budget.available() {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "process discovery budget exhausted",
        ));
    }
    let inspector = NativeProcessInspector;
    if inspector.inspect(process.pid)?.identity != *process {
        return Err(io::Error::other("runtime identity changed"));
    }
    let paths = native_open_files(process.pid, budget)?;
    if inspector.inspect(process.pid)?.identity != *process {
        return Err(io::Error::other("runtime identity changed"));
    }
    Ok(paths
        .into_iter()
        .map(|(path, device, inode)| crate::runtimes::OpenFile {
            process: process.clone(),
            path,
            device,
            inode,
        })
        .collect())
}

#[cfg(target_os = "linux")]
fn native_open_files(
    pid: u32,
    budget: &mut crate::runtimes::ReadBudget,
) -> io::Result<Vec<(PathBuf, u64, u64)>> {
    let mut paths = Vec::new();
    use std::os::unix::fs::MetadataExt;
    for (index, entry) in std::fs::read_dir(format!("/proc/{pid}/fd"))?
        .take(1025)
        .enumerate()
    {
        if index >= 1024 {
            return Err(io::Error::other("open file observation bound reached"));
        }
        if !budget.available() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "open file discovery budget exhausted",
            ));
        }
        let descriptor = entry?.path();
        let Ok(before) = std::fs::metadata(&descriptor) else {
            continue;
        };
        let Ok(path) = std::fs::read_link(&descriptor) else {
            continue;
        };
        if before.is_file()
            && path.metadata().is_ok_and(|metadata| {
                metadata.dev() == before.dev() && metadata.ino() == before.ino()
            })
            && std::fs::metadata(&descriptor).is_ok_and(|metadata| {
                metadata.dev() == before.dev() && metadata.ino() == before.ino()
            })
        {
            budget.consume(path.as_os_str().as_encoded_bytes().len() + 24);
            paths.push((path, before.dev(), before.ino()));
        }
    }
    Ok(paths)
}

#[cfg(target_os = "macos")]
fn native_open_files(
    pid: u32,
    budget: &mut crate::runtimes::ReadBudget,
) -> io::Result<Vec<(PathBuf, u64, u64)>> {
    use std::{
        io::Read,
        process::{Command, Stdio},
        thread,
    };
    let mut command = Command::new("/usr/sbin/lsof");
    command
        .args(["-nP", "-a", "-p", &pid.to_string(), "-F0fnDi"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(value) = std::env::var_os("AIRSHIP_TEST_NO_SERVICES") {
        command.env("AIRSHIP_TEST_NO_SERVICES", value);
    }
    let mut child = command.spawn()?;
    let result = (|| -> io::Result<Vec<u8>> {
        use nix::fcntl::{FcntlArg, OFlag, fcntl};
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing open file output"))?;
        let flags = fcntl(&stdout, FcntlArg::F_GETFL).map_err(io::Error::other)?;
        fcntl(
            &stdout,
            FcntlArg::F_SETFL(OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK),
        )
        .map_err(io::Error::other)?;
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut bytes = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            loop {
                match stdout.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        if bytes.len() + count > 65536 {
                            return Err(io::Error::other("open file observation bound reached"));
                        }
                        bytes.extend_from_slice(&buffer[..count]);
                    }
                    Err(failure) if failure.kind() == io::ErrorKind::WouldBlock => break,
                    Err(failure) => return Err(failure),
                }
            }
            if let Some(status) = child.try_wait()? {
                if status.success() {
                    return Ok(bytes);
                }
                return Err(io::Error::other("open file observation unavailable"));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("open file observation deadline"));
            }
            thread::sleep(Duration::from_millis(5));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let bytes = result?;
    budget.consume(bytes.len());
    parse_open_files(&bytes, pid)
}

#[cfg(any(target_os = "macos", test))]
fn parse_open_files(bytes: &[u8], pid: u32) -> io::Result<Vec<(PathBuf, u64, u64)>> {
    use std::os::unix::fs::MetadataExt;
    let mut paths = Vec::new();
    let mut owner = false;
    let mut fd = false;
    let mut count = 0;
    let mut path = None;
    let mut device = None;
    let mut inode = None;
    let flush = |paths: &mut Vec<_>,
                 owner: bool,
                 fd: bool,
                 path: &Option<PathBuf>,
                 device: Option<u64>,
                 inode: Option<u64>| {
        if owner
            && fd
            && let (Some(path), Some(device), Some(inode)) = (path, device, inode)
            && path.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.dev() == device && metadata.ino() == inode
            })
        {
            paths.push((path.clone(), device, inode));
        }
    };
    for field in bytes.split(|byte| *byte == 0) {
        let field = field.strip_prefix(b"\n").unwrap_or(field);
        let Some((&kind, value)) = field.split_first() else {
            continue;
        };
        let Ok(value) = std::str::from_utf8(value) else {
            continue;
        };
        match kind {
            b'p' | b'f' => {
                flush(&mut paths, owner, fd, &path, device, inode);
                path = None;
                device = None;
                inode = None;
                if kind == b'p' {
                    owner = value.parse::<u32>().ok() == Some(pid);
                    fd = false;
                } else {
                    count += 1;
                    if count > 1024 {
                        return Err(io::Error::other("open file observation bound reached"));
                    }
                    fd = value.parse::<u32>().is_ok();
                }
            }
            b'n' => path = Some(PathBuf::from(value)),
            b'D' => {
                device = u64::from_str_radix(value.strip_prefix("0x").unwrap_or(value), 16).ok()
            }
            b'i' => inode = value.parse().ok(),
            _ => {}
        }
    }
    flush(&mut paths, owner, fd, &path, device, inode);
    Ok(paths)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn native_open_files(
    _pid: u32,
    _budget: &mut crate::runtimes::ReadBudget,
) -> io::Result<Vec<(PathBuf, u64, u64)>> {
    Err(io::Error::other("open file inspection unavailable"))
}

pub fn launch_details(identity: &ProcessIdentity) -> io::Result<(Vec<String>, PathBuf)> {
    let inspector = NativeProcessInspector;
    if inspector.inspect(identity.pid)?.identity != *identity {
        return Err(io::Error::other("runtime identity changed"));
    }
    let details = native_launch_details(identity.pid)?;
    if inspector.inspect(identity.pid)?.identity != *identity {
        return Err(io::Error::other("runtime identity changed"));
    }
    Ok(details)
}

#[cfg(target_os = "macos")]
fn native_launch_details(pid: u32) -> io::Result<(Vec<String>, PathBuf)> {
    use sysinfo::{Pid, ProcessRefreshKind, System, UpdateKind};
    let mut system = System::new();
    let pid = Pid::from_u32(pid);
    system.refresh_process_specifics(
        pid,
        ProcessRefreshKind::new()
            .with_cmd(UpdateKind::Always)
            .with_cwd(UpdateKind::Always),
    );
    let process = system
        .process(pid)
        .ok_or_else(|| io::Error::other("runtime process unavailable"))?;
    let argv = process.cmd().to_vec();
    if argv.is_empty() || argv.len() > 4096 || argv.iter().map(String::len).sum::<usize>() > 65536 {
        return Err(io::Error::other(
            "runtime arguments unavailable or exceed bound",
        ));
    }
    let cwd = process
        .cwd()
        .filter(|cwd| cwd.is_absolute())
        .ok_or_else(|| io::Error::other("runtime working directory unavailable"))?;
    Ok((argv, cwd.to_owned()))
}

#[cfg(target_os = "linux")]
fn native_launch_details(pid: u32) -> io::Result<(Vec<String>, PathBuf)> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(format!("/proc/{pid}/cmdline"))?
        .take(65537)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 65536 {
        return Err(io::Error::other("runtime arguments exceed bound"));
    }
    let argv = bytes
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8(arg.to_vec()).map_err(io::Error::other))
        .collect::<io::Result<Vec<_>>>()?;
    Ok((argv, std::fs::read_link(format!("/proc/{pid}/cwd"))?))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn native_launch_details(_pid: u32) -> io::Result<(Vec<String>, PathBuf)> {
    Err(io::Error::other("runtime launch inspection unavailable"))
}

#[cfg(test)]
mod discovery_tests {
    use super::*;
    use crate::host::process::{BoundaryProcess, NativeStartIdentity, ProcessSnapshot};
    use std::{cell::RefCell, collections::BTreeMap};

    struct Inspector(RefCell<BTreeMap<u32, ProcessSnapshot>>);

    impl ProcessInspector for Inspector {
        fn inspect(&self, pid: u32) -> io::Result<ProcessSnapshot> {
            self.0
                .borrow()
                .get(&pid)
                .cloned()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "fixture process exited"))
        }

        fn inspect_boundary(&self, _pid: u32) -> io::Result<BoundaryProcess> {
            Err(io::Error::other("fixture boundary unavailable"))
        }
    }

    fn snapshot(pid: u32, parent_pid: u32) -> ProcessSnapshot {
        ProcessSnapshot {
            identity: ProcessIdentity {
                boot_id: "fixture".into(),
                pid,
                start: NativeStartIdentity::LinuxTicks(u64::from(pid)),
                uid: 1000,
            },
            parent_pid,
            gid: 1000,
            executable: "/fixture/runtime".into(),
        }
    }

    #[test]
    fn descendant_walk_resumes_across_budgets_and_child_churn() -> io::Result<()> {
        let inspector = Inspector(RefCell::new(BTreeMap::from([
            (1, snapshot(1, 0)),
            (2, snapshot(2, 1)),
            (3, snapshot(3, 1)),
            (4, snapshot(4, 3)),
        ])));
        let root = inspector.inspect(1)?.identity;
        let mut discovery = DescendantDiscovery::default();
        let mut root_walks = 0;
        let mut result = None;
        for pass in 0..32 {
            let mut budget = crate::runtimes::ReadBudget::new(1, Duration::from_secs(1));
            result = discovery.poll_with(&root, &mut budget, &inspector, |pid| {
                if pid == 1 {
                    root_walks += 1;
                }
                Ok(inspector
                    .0
                    .borrow()
                    .values()
                    .filter(|child| child.parent_pid == pid)
                    .map(|child| child.identity.pid)
                    .collect())
            })?;
            if pass == 6 {
                inspector.0.borrow_mut().remove(&3);
                inspector.0.borrow_mut().insert(5, snapshot(5, 1));
            }
            if result.is_some() {
                break;
            }
        }
        let processes = result.ok_or_else(|| io::Error::other("discovery never completed"))?;
        assert_eq!(root_walks, 1);
        assert_eq!(processes, vec![root, inspector.inspect(2)?.identity]);
        Ok(())
    }
}
