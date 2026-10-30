use super::super::process::{NativeProcessInspector, ProcessIdentity, ProcessInspector};
use std::io;

#[cfg(target_os = "macos")]
fn children(pid: u32) -> io::Result<Vec<u32>> {
    nix::errno::Errno::clear();
    libproc::processes::pids_by_type(libproc::processes::ProcFilter::ByParentProcess { ppid: pid })
}

#[cfg(target_os = "linux")]
fn children(pid: u32) -> io::Result<Vec<u32>> {
    let mut result = Vec::new();
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(candidate) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        match NativeProcessInspector.inspect_boundary(candidate) {
            Ok(record) if record.parent_pid == pid => result.push(candidate),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(result)
}

fn changed() -> io::Error {
    io::Error::other("process tree identity changed")
}

fn live(identity: &ProcessIdentity) -> io::Result<bool> {
    let until = std::time::Instant::now() + std::time::Duration::from_millis(100);
    loop {
        match NativeProcessInspector.inspect(identity.pid) {
            Ok(record) => return Ok(record.identity == *identity),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                #[cfg(target_os = "macos")]
                {
                    if libproc::libproc::proc_pid::pidinfo::<libproc::libproc::bsd_info::BSDInfo>(
                        identity.pid as i32,
                        0,
                    )
                    .is_ok_and(|record| record.pbi_pid == identity.pid && record.pbi_status == 5)
                    {
                        return Ok(false);
                    }
                    if !libproc::processes::pids_by_type(libproc::processes::ProcFilter::All)?
                        .contains(&identity.pid)
                    {
                        return Ok(false);
                    }
                }
                if std::time::Instant::now() >= until {
                    return Err(error);
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
    }
}

pub fn stop_tree(root: &ProcessIdentity, grace: std::time::Duration) -> io::Result<()> {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::{Pid, getpgid};
    use std::time::{Duration, Instant};
    if grace > Duration::from_secs(5) || root.pid == std::process::id() || !live(root)? {
        return Err(changed());
    }
    let pid = |value: u32| -> io::Result<Pid> {
        i32::try_from(value)
            .ok()
            .filter(|pid| *pid > 1)
            .map(Pid::from_raw)
            .ok_or_else(changed)
    };
    let group = getpgid(Some(pid(root.pid)?)).map_err(io::Error::from)?;
    if group != pid(root.pid)? {
        return Err(changed());
    }
    let mut tree = vec![(root.clone(), group)];
    let mut index = 0;
    while index < tree.len() {
        if tree.len() > 4096 {
            return Err(io::Error::other("process tree exceeds bound"));
        }
        let parent = tree[index].0.clone();
        if !live(&parent)? {
            return Err(changed());
        }
        for child in children(parent.pid)? {
            let record = match NativeProcessInspector.inspect(child) {
                Ok(record) => record,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if record.parent_pid != parent.pid || record.identity.uid != root.uid || !live(&parent)?
            {
                return Err(changed());
            }
            let child_group = getpgid(Some(pid(child)?)).map_err(io::Error::from)?;
            if !live(&record.identity)? || tree.iter().any(|(known, _)| known.pid == child) {
                return Err(changed());
            }
            tree.push((record.identity, child_group));
        }
        index += 1;
    }
    for signal in [Signal::SIGTERM, Signal::SIGKILL] {
        for (identity, group) in tree.iter().rev() {
            if live(identity)? {
                if getpgid(Some(pid(identity.pid)?)).map_err(io::Error::from)? != *group
                    || !live(identity)?
                {
                    return Err(changed());
                }
                match kill(pid(identity.pid)?, signal) {
                    Ok(()) | Err(nix::errno::Errno::ESRCH) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        let until = Instant::now()
            + if signal == Signal::SIGTERM {
                grace
            } else {
                Duration::from_secs(1)
            };
        loop {
            let mut remaining = false;
            for (identity, _) in &tree {
                remaining |= live(identity)?;
            }
            if !remaining {
                return Ok(());
            }
            if Instant::now() >= until {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Err(io::Error::other("process tree stop not confirmed"))
}
