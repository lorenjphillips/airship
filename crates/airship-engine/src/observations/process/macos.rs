use libproc::{
    file_info::{ListFDs, PIDFDInfo, PIDFDInfoFlavor, pidfdinfo},
    net_info::ProcFileInfo,
    proc_pid::listpidinfo,
};
use std::{
    ffi::OsStr,
    io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::PathBuf,
};

#[repr(C)]
struct VnodePath {
    file: ProcFileInfo,
    device: u32,
    mode: u16,
    links: u16,
    inode: u64,
    stat: [u64; 15],
    vnode: [u64; 2],
    path: [u8; 1024],
}

impl Default for VnodePath {
    fn default() -> Self {
        Self {
            file: ProcFileInfo::default(),
            device: 0,
            mode: 0,
            links: 0,
            inode: 0,
            stat: [0; 15],
            vnode: [0; 2],
            path: [0; 1024],
        }
    }
}

impl PIDFDInfo for VnodePath {
    fn flavor() -> PIDFDInfoFlavor {
        PIDFDInfoFlavor::VNodePathInfo
    }
}

pub(super) fn native_open_files(
    pid: u32,
    budget: &mut crate::runtimes::ReadBudget,
) -> io::Result<Vec<(PathBuf, u64, u64)>> {
    let pid = i32::try_from(pid).map_err(io::Error::other)?;
    let descriptors = listpidinfo::<ListFDs>(pid, 1025).map_err(io::Error::other)?;
    if descriptors.len() > 1024 {
        return Err(io::Error::other("open file observation bound reached"));
    }
    let mut paths = Vec::new();
    for descriptor in descriptors
        .iter()
        .filter(|descriptor| descriptor.proc_fdtype == 1)
    {
        if !budget.available() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "open file discovery budget exhausted",
            ));
        }
        budget.consume(1);
        let before = pidfdinfo::<VnodePath>(pid, descriptor.proc_fd).map_err(io::Error::other)?;
        if before.mode & 0o170000 != 0o100000 || before.file.fi_openflags & 2 == 0 {
            continue;
        }
        let Some(end) = before.path.iter().position(|byte| *byte == 0) else {
            return Err(io::Error::other("open file path exceeded native bound"));
        };
        let path = PathBuf::from(OsStr::from_bytes(&before.path[..end]));
        if !path.is_absolute() {
            continue;
        }
        let device = u64::from(before.device);
        let inode = before.inode;
        let Ok(metadata) = path.metadata() else {
            continue;
        };
        let after = pidfdinfo::<VnodePath>(pid, descriptor.proc_fd).map_err(io::Error::other)?;
        if metadata.is_file()
            && metadata.dev() == device
            && metadata.ino() == inode
            && after.device == before.device
            && after.inode == inode
            && after.path == before.path
            && after.file.fi_openflags & 2 != 0
        {
            budget.consume(end + 24);
            paths.push((path, device, inode));
        }
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_descriptors_do_not_prove_native_writer_ownership()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-writer-files-{}",
            crate::operations::random_hex(16)?
        ));
        std::fs::create_dir(&root)?;
        let path = root.canonicalize()?.join("neighbor.jsonl");
        std::fs::write(&path, b"neighbor")?;
        let reader = std::fs::File::open(&path)?;
        let paths = native_open_files(
            std::process::id(),
            &mut crate::runtimes::ReadBudget::default(),
        )?;
        assert!(!paths.iter().any(|(found, _, _)| found == &path));
        let writer = std::fs::OpenOptions::new().append(true).open(&path)?;
        let paths = native_open_files(
            std::process::id(),
            &mut crate::runtimes::ReadBudget::default(),
        )?;
        assert!(paths.iter().any(|(found, _, _)| found == &path));
        drop(writer);
        let paths = native_open_files(
            std::process::id(),
            &mut crate::runtimes::ReadBudget::default(),
        )?;
        assert!(!paths.iter().any(|(found, _, _)| found == &path));
        drop(reader);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn native_descriptors_preserve_inode_identity_after_path_replacement()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(std::mem::size_of::<VnodePath>(), 1200);
        let root = std::env::temp_dir().join(format!(
            "airship-open-files-{}",
            crate::operations::random_hex(16)?
        ));
        std::fs::create_dir(&root)?;
        let path = root.canonicalize()?.join("session.jsonl");
        let file = std::fs::File::create(&path)?;
        let expected = file.metadata()?;
        let paths = native_open_files(
            std::process::id(),
            &mut crate::runtimes::ReadBudget::default(),
        )?;
        assert!(paths.iter().any(|(found, device, inode)| found == &path
            && *device == expected.dev()
            && *inode == expected.ino()));
        std::fs::rename(&path, root.join("retained.jsonl"))?;
        std::fs::write(&path, b"replacement")?;
        let paths = native_open_files(
            std::process::id(),
            &mut crate::runtimes::ReadBudget::default(),
        )?;
        assert!(!paths.iter().any(|(found, _, inode)| found == &path
            && *inode == path.metadata().map(|metadata| metadata.ino()).unwrap_or(0)));
        drop(file);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
