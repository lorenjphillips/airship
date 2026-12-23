use super::{Arriving, Side, Step};
use crate::moves::workspace::{
    Manifest, Result, git,
    git::git_on,
    git::git_while,
    git_output, history,
    session::{self, error},
    tracking, words,
};
use rustix::fs::{AtFlags, RenameFlags};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

pub(super) const BEFORE: usize = 0;
pub(super) const AFTER: usize = 1;
const ROOM: &str = "git";
const HEAD: &str = "HEAD";
const INDEX: &str = "index";
const REFLOG: &str = "airship: the session returned";

#[derive(Serialize, Deserialize)]
struct Reference {
    name: String,
    left: bool,
    at: [Option<String>; 2],
}

#[derive(Serialize, Deserialize)]
pub(super) struct Repository {
    git: PathBuf,
    references: Vec<Reference>,
    settings: Vec<(String, String)>,
}

fn short(name: &str) -> &str {
    name.trim_start_matches("refs/heads/")
}

fn line(branch: Option<&String>, commit: &str) -> Vec<u8> {
    let target = branch.map(|branch| format!("ref: {branch}\n"));
    target.unwrap_or_else(|| format!("{commit}\n")).into()
}

fn descends(folder: &Path, old: &str, new: &str) -> Result<bool> {
    let args = words(&["merge-base", "--is-ancestor", old, new]);
    Ok(git_output(folder, &args)?.status.success())
}

fn sides(name: &str) -> [PathBuf; 2] {
    ["before", "after"].map(|side| format!("{name}-{side}").into())
}

fn listed(folder: &Path, index: &Path) -> Result<Vec<u8>> {
    git_on(folder, index, &words(&["ls-files", "--stage", "-z"]))
}

fn free(folder: &Path, name: &str, to: &str) -> Result<()> {
    let open = git(folder, &words(&["worktree", "list", "--porcelain"]))?;
    let line = format!("branch {name}");
    if String::from_utf8_lossy(&open).lines().any(|it| it == line) {
        return Err(error(format!(
            "has {} open in another worktree",
            short(name)
        )));
    }
    if tracking::points(folder, name)?.is_some() {
        return Err(error(format!(
            "has {} as a link to another branch",
            short(name)
        )));
    }
    match tracking::commit(folder, name)? {
        Some(now) if !descends(folder, &now, to)? => {
            Err(error(format!("has other commits on {}", short(name))))
        }
        _ => Ok(()),
    }
}

pub(super) fn plan(
    vault: &Path,
    folder: &Path,
    left: &Manifest,
    arriving: &Arriving<'_>,
    arrived: &Manifest,
) -> Result<Option<Repository>> {
    let (from, to) = match (&left.head, &arrived.head) {
        (Some(from), Some(to)) => (from, to),
        (None, None) => return Ok(None),
        _ => return Err(error("is a Git project on only one of the two Macs")),
    };
    let delta = arrived.delta.as_ref();
    let tracking = delta.and_then(|delta| delta.tracking.as_ref());
    let tracking = tracking.ok_or_else(|| error("gets a session without its branch"))?;
    let branch = delta.and_then(|delta| delta.branch.as_ref());
    let mut remotes = Vec::new();
    for remote in &tracking.remotes {
        let key = format!("remote.{}.url", remote.name);
        if tracking::values(folder, &key)? == remote.fetch {
            remotes.push(remote.name.as_str());
        }
    }
    let shared = |name: &str| {
        let owned = |it: &&str| name.starts_with(&format!("refs/remotes/{it}/"));
        remotes.iter().any(owned)
    };
    let followed = || tracking.refs.iter().filter(|it| shared(&it.name));
    let quiet = "--quiet --no-tags --no-auto-maintenance --no-recurse-submodules";
    let mut args = words(&["fetch", "--no-write-fetch-head"]);
    args.extend(quiet.split(' ').map(Into::into));
    args.extend([arriving.prepared.into(), HEAD.into()]);
    args.extend(followed().map(|it| (&it.name).into()));
    let until = Instant::now() + history::LANDING;
    git_while(folder, &args, &|| Instant::now() < until)?;

    let current = tracking::points(folder, HEAD)?;
    let mut references = Vec::new();
    let mut settings = Vec::new();
    if let Some(name) = current.as_ref().filter(|name| Some(*name) != branch) {
        let now = tracking::commit(folder, name)?;
        references.push(Reference {
            name: name.clone(),
            left: true,
            at: [now.clone(), now],
        });
    }
    if let Some(name) = branch {
        if current.as_ref() != Some(name) {
            free(folder, name, to)?;
        }
        references.push(Reference {
            name: name.clone(),
            left: current.as_ref() == Some(name),
            at: [tracking::commit(folder, name)?, Some(to.clone())],
        });
        let upstream = tracking.upstream.as_ref();
        if let Some(upstream) = upstream.filter(|it| remotes.contains(&it.remote.as_str())) {
            for (key, value) in [("remote", &upstream.remote), ("merge", &upstream.branch)] {
                let key = format!("branch.{}.{key}", short(name));
                if tracking::values(folder, &key)?.is_empty() {
                    settings.push((key, value.clone()));
                }
            }
        }
    }
    for entry in followed() {
        let now = tracking::commit(folder, &entry.name)?;
        let newer = match &now {
            Some(now) => now != &entry.commit && descends(folder, now, &entry.commit)?,
            None => true,
        };
        if newer && tracking::points(folder, &entry.name)?.is_none() {
            references.push(Reference {
                name: entry.name.clone(),
                left: false,
                at: [now, Some(entry.commit.clone())],
            });
        }
    }

    let repository = Repository {
        git: git::directory(folder)?.canonicalize().map_err(error)?,
        references,
        settings,
    };
    let room = super::emptied(vault, ROOM)?;
    for name in [HEAD, INDEX] {
        for side in sides(name) {
            fs::copy(repository.git.join(name), room.join(side)).map_err(error)?;
        }
    }
    let [before, after] = sides(HEAD).map(|side| room.join(side));
    if fs::read(before).map_err(error)? != line(current.as_ref(), from) {
        return Err(error("keeps its HEAD in a way that Airship cannot update"));
    }
    fs::write(after, line(branch, to)).map_err(error)?;
    let index = room.join(&sides(INDEX)[AFTER]);
    git_on(folder, &index, &words(&["read-tree", "-i", "-m", to]))?;
    if !session::read(arriving.bundle, Path::new("index.patch"))?.is_empty() {
        let mut args = words(&["apply", "--cached"]);
        args.push(arriving.bundle.join("index.patch").into());
        git_on(folder, &index, &args)?;
    }
    Ok(Some(repository))
}

impl Repository {
    fn open(&self, vault: &Path) -> Result<(Side, Side)> {
        Ok((Side::open(self.git.clone())?, Side::vault(vault, ROOM)?))
    }

    fn is_known(&self, vault: &Path, name: &str, found: &[u8]) -> bool {
        let room = vault.join(ROOM);
        let same = |side| fs::read(room.join(side)).is_ok_and(|it| it == found);
        sides(name).into_iter().any(same)
    }

    fn lock(&self, vault: &Path, name: &str, to: usize) -> Result<()> {
        let (git, room) = self.open(vault)?;
        let lock = PathBuf::from(format!("{name}.lock"));
        let mut flags = RenameFlags::NOREPLACE;
        if git.has(&lock) {
            if !self.is_known(vault, name, &session::read(&git.path, &lock)?) {
                return Err(error("is in use by another Git command"));
            }
            flags = RenameFlags::empty();
        }
        let staged = room.path.join(&lock);
        if room.has(&lock) {
            fs::remove_file(&staged).map_err(error)?;
        }
        fs::copy(room.path.join(&sides(name)[to]), staged).map_err(error)?;
        room.pass(&lock, &git, flags)
    }

    fn finish(&self, vault: &Path, name: &str) -> Result<()> {
        let git = self.open(vault)?.0.root;
        rustix::fs::renameat(&git, format!("{name}.lock"), &git, name).map_err(error)
    }

    pub(super) fn release(&self, vault: &Path) -> Result<()> {
        let (git, _) = self.open(vault)?;
        for name in [HEAD, INDEX] {
            let lock = PathBuf::from(format!("{name}.lock"));
            if git.has(&lock) && self.is_known(vault, name, &session::read(&git.path, &lock)?) {
                rustix::fs::unlinkat(&git.root, &lock, AtFlags::empty()).map_err(error)?;
            }
        }
        Ok(())
    }

    pub(super) fn hold(&self, vault: &Path, folder: &Path, to: usize) -> Result<()> {
        self.lock(vault, INDEX, to)?;
        let known = self.known(vault, folder);
        if known.is_err() {
            self.release(vault)?;
        }
        known
    }

    fn known(&self, vault: &Path, folder: &Path) -> Result<()> {
        let head = session::read(&self.git, Path::new(HEAD))?;
        if !self.is_known(vault, HEAD, &head) {
            return Err(error("was switched to another branch meanwhile"));
        }
        for Reference { name, left, at } in &self.references {
            let matters = *left || head == line(Some(name), "");
            if matters && !at.contains(&tracking::commit(folder, name)?) {
                let name = short(name);
                return Err(error(format!("got other commits on {name} meanwhile")));
            }
        }
        let now = listed(folder, &self.git.join(INDEX))?;
        for side in sides(INDEX) {
            if listed(folder, &vault.join(ROOM).join(side))? == now {
                return Ok(());
            }
        }
        Err(error("got other staged changes meanwhile"))
    }

    fn refer(&self, folder: &Path, to: usize, step: Step) -> Result<()> {
        for Reference { name, left, at } in &self.references {
            step()?;
            let now = tracking::commit(folder, name)?;
            let (old, new) = (&at[1 - to], &at[to]);
            let matters = *left || to == AFTER && name.starts_with("refs/heads/");
            if now == *new || now != *old && !matters {
                continue;
            }
            let old = old.as_deref().unwrap_or_default();
            let mut args = words(&["update-ref", "--no-deref", "-m", REFLOG]);
            args.extend(match new {
                Some(new) => words(&[name, new, old]),
                None => words(&["-d", name, old]),
            });
            git(folder, &args)?;
        }
        Ok(())
    }

    fn point(&self, vault: &Path, to: usize) -> Result<()> {
        self.lock(vault, HEAD, to)?;
        if !self.is_known(vault, HEAD, &session::read(&self.git, Path::new(HEAD))?) {
            return Err(error("was switched to another branch meanwhile"));
        }
        self.finish(vault, HEAD)
    }

    pub(super) fn turn(&self, vault: &Path, folder: &Path, to: usize, step: Step) -> Result<()> {
        if to == AFTER {
            self.refer(folder, to, step)?;
        }
        step()?;
        self.point(vault, to)?;
        if to == BEFORE {
            self.refer(folder, to, step)?;
        }
        for (key, value) in &self.settings {
            step()?;
            let now = tracking::values(folder, key)?;
            if to == AFTER && now.is_empty() {
                git(folder, &words(&["config", "--add", key, value]))?;
            } else if to == BEFORE && now == [value.clone()] {
                git(folder, &words(&["config", "--unset-all", key]))?;
            }
        }
        step()?;
        self.finish(vault, INDEX)
    }
}
