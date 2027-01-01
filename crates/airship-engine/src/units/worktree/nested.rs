use crate::units::plain::{isolated_git, run_until};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, symlink},
    path::{Path, PathBuf},
    time::Instant,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct CommonDir(PathBuf);

impl Drop for CommonDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl CommonDir {
    fn isolated(layout: &[u8]) -> Result<Self> {
        let layout = std::str::from_utf8(layout)?.lines().collect::<Vec<_>>();
        let [source, format, refs] = layout.as_slice() else {
            return Err("invalid Git directory layout".into());
        };
        let source = Path::new(source);
        if !source.is_absolute() {
            return Err("invalid Git directory path".into());
        }
        let hash = match *format {
            "sha1" => "",
            "sha256" => "objectformat = sha256\n",
            _ => return Err("unsupported Git object format".into()),
        };
        let storage = match *refs {
            "files" | "--show-ref-format" => "",
            "reftable" => "refstorage = reftable\n",
            _ => return Err("unsupported Git reference format".into()),
        };
        let temp =
            std::env::temp_dir().join(format!("airship-git-{}", crate::units::new_launch_id()?));
        fs::DirBuilder::new().mode(0o700).create(&temp)?;
        let dir = Self(temp);
        fs::create_dir(dir.0.join("info"))?;
        for name in [
            "objects",
            "refs",
            "packed-refs",
            "reftable",
            "shallow",
            "info/exclude",
        ] {
            let path = source.join(name);
            if path.try_exists()? {
                symlink(path, dir.0.join(name))?;
            }
        }
        if !hash.is_empty() || !storage.is_empty() {
            fs::write(
                dir.0.join("config"),
                format!("[core]\nrepositoryformatversion = 1\n[extensions]\n{hash}{storage}"),
            )?;
        }
        Ok(dir)
    }
}

pub(super) fn check(git: &Path, path: &Path, deadline: Instant) -> Result<()> {
    let run = |common: Option<&CommonDir>, args: &[&str]| {
        let mut command = isolated_git(git, path);
        command
            .env("GIT_DIR", path.join(".git"))
            .env("GIT_WORK_TREE", path)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_CONFIG_COUNT")
            .args(["--no-pager", "-c", "core.fsmonitor=false"]);
        if let Some(dir) = common {
            command.env("GIT_COMMON_DIR", &dir.0);
        }
        command.args(args);
        run_until(command, deadline)
    };
    let layout = run(
        None,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--show-object-format",
            "--show-ref-format",
        ],
    )?;
    let common = CommonDir::isolated(&layout)?;
    let status = run(
        Some(&common),
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "--no-ahead-behind",
            "-z",
            "-uall",
            "--ignore-submodules=dirty",
        ],
    )?;
    let mut revisions = vec!["rev-list", "-1", "--branches"];
    let mut records = status.split(|byte| *byte == 0);
    match records
        .next()
        .and_then(|row| row.strip_prefix(b"# branch.oid "))
    {
        Some(b"(initial)") => {}
        Some(_) => revisions.push("HEAD"),
        None => return Err("missing Git HEAD status".into()),
    }
    if records.any(|row| !row.is_empty() && !row.starts_with(b"# ")) {
        return Err("uncommitted changes".into());
    }
    revisions.extend(["--not", "--remotes", "--tags", "--"]);
    if !run(Some(&common), &revisions)?.is_empty() {
        return Err("unpushed commits".into());
    }
    if Instant::now() >= deadline {
        return Err("ignored directory scan limit reached".into());
    }
    Ok(())
}
