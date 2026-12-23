use super::{super::command, Result, error};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::Output,
    time::{Duration, Instant},
};

pub type Going<'a> = &'a dyn Fn() -> bool;

pub fn words(values: &[&str]) -> Vec<OsString> {
    values.iter().map(Into::into).collect()
}

pub fn git(cwd: &Path, args: &[OsString]) -> Result<Vec<u8>> {
    finished(git_output(cwd, args)?)
}

pub fn git_output(cwd: &Path, args: &[OsString]) -> Result<Output> {
    git_within(cwd, args, Duration::from_secs(30))
}

pub fn git_within(cwd: &Path, args: &[OsString], limit: Duration) -> Result<Output> {
    let until = Instant::now() + limit;
    invoke(cwd, args, &|| Instant::now() < until)
}

pub fn git_while(cwd: &Path, args: &[OsString], going: Going) -> Result<Vec<u8>> {
    finished(invoke(cwd, args, going)?)
}

fn finished(output: Output) -> Result<Vec<u8>> {
    if !output.status.success() {
        return Err(error(format!(
            "workspace git helper failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(output.stdout)
}

fn invoke(cwd: &Path, args: &[OsString], going: Going) -> Result<Output> {
    let mut arguments = words(&[
        "--no-pager",
        "--no-optional-locks",
        "-c",
        "diff.noprefix=false",
        "-c",
        "diff.mnemonicPrefix=false",
        "-c",
        "color.ui=false",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.filemode=true",
    ]);
    arguments.extend_from_slice(args);
    command::run_while(
        Path::new("/usr/bin/git"),
        &arguments,
        Some(cwd),
        going,
        32 * 1024 * 1024,
        &BTreeMap::new(),
    )
    .map_err(error)
}

pub fn staged(workspace: &Path) -> Result<Vec<u8>> {
    let directory = git(workspace, &words(&["rev-parse", "--absolute-git-dir"]))?;
    git(
        Path::new(OsStr::from_bytes(directory.trim_ascii_end())),
        &words(&[
            "diff",
            "--cached",
            "--binary",
            "--full-index",
            "--no-ext-diff",
            "--no-textconv",
            "HEAD",
            "--",
        ]),
    )
}

pub fn idle(workspace: &Path) -> Result<()> {
    let directory = git(workspace, &words(&["rev-parse", "--absolute-git-dir"]))?;
    let directory = Path::new(OsStr::from_bytes(directory.trim_ascii_end()));
    for marker in [
        "index.lock",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "rebase-merge",
        "rebase-apply",
        "BISECT_LOG",
    ] {
        if directory.join(marker).exists() {
            return Err(error("workspace has an active git operation"));
        }
    }
    Ok(())
}
