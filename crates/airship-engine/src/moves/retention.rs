use super::{Outcome, Record, Role, State, View, arrival, command, rollback, session, workspace};
use crate::{runtimes::AdapterError, units::Unit};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    io::ErrorKind,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::Duration,
};

type Result<T> = std::result::Result<T, AdapterError>;

#[derive(Serialize, Deserialize)]
struct Receipt {
    move_id: String,
    digest: String,
    retained_at: u64,
}

fn location(home: &Path, id: &str) -> Result<PathBuf> {
    if !id.starts_with("mv-")
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(session::error("invalid retained move identity"));
    }
    Ok(home.join("moves/retained").join(id))
}

pub fn retain(home: &Path, record: &Record, now: u64) -> Result<()> {
    let target = location(home, &record.binding.id)?;
    session::directory(home, target.strip_prefix(home).map_err(session::error)?)?;
    let source = home.join("moves").join(&record.binding.id).join("bundle");
    let bundle = target.join("bundle");
    let digest = record
        .manifest_sha256
        .as_deref()
        .ok_or_else(|| session::error("retention manifest missing"))?;
    if source.exists() {
        if super::workspace::bundle_digest(&source)? != digest {
            return Err(session::error("retained bundle digest differs"));
        }
        if bundle.exists() {
            return Err(session::error(
                "retention destination already contains a bundle",
            ));
        }
        fs::rename(&source, &bundle).map_err(session::error)?;
        fs::File::open(&target)
            .and_then(|file| file.sync_all())
            .map_err(session::error)?;
    }
    if super::workspace::bundle_digest(&bundle)? != digest {
        return Err(session::error("retained bundle is incomplete"));
    }
    let receipt = Receipt {
        move_id: record.binding.id.clone(),
        digest: digest.into(),
        retained_at: now,
    };
    if !target.join("receipt.json").exists() {
        session::put(
            &target,
            Path::new("receipt.json"),
            &serde_json::to_vec(&receipt).map_err(session::error)?,
        )?;
    }
    Ok(())
}

pub fn gc(home: &Path, record: &Record, now: u64, days: u64) -> Result<bool> {
    if !record.state.terminal() {
        return Ok(false);
    }
    let target = location(home, &record.binding.id)?;
    if !target.exists() {
        return Ok(false);
    }
    let receipt: Receipt =
        serde_json::from_slice(&session::read(&target, Path::new("receipt.json"))?)
            .map_err(session::error)?;
    if receipt.move_id != record.binding.id
        || Some(&receipt.digest) != record.manifest_sha256.as_ref()
        || now.saturating_sub(receipt.retained_at) < days.saturating_mul(86400)
    {
        return Ok(false);
    }
    let bundle = target.join("bundle");
    if super::workspace::bundle_digest(&bundle)? != receipt.digest {
        return Err(session::error(
            "retained bundle changed; refusing garbage collection",
        ));
    }
    let files = super::transfer::files(&bundle)?;
    for file in files {
        fs::remove_file(bundle.join(file)).map_err(session::error)?;
    }
    fn empty(path: &Path) -> Result<()> {
        for entry in fs::read_dir(path).map_err(session::error)? {
            let entry = entry.map_err(session::error)?;
            if !fs::symlink_metadata(entry.path())
                .map_err(session::error)?
                .is_dir()
            {
                return Err(session::error("unexpected retained artifact"));
            }
            empty(&entry.path())?;
        }
        fs::remove_dir(path).map_err(session::error)
    }
    empty(&bundle)?;
    fs::remove_file(target.join("receipt.json")).map_err(session::error)?;
    fs::remove_dir(target).map_err(session::error)?;
    Ok(true)
}

const ASIDE: &str = ".removing-";
const COPIES: [&str; 4] = ["bundle", "precopy", "precopy-destination", "arrival"];
const VERDICT: &str = "workspace-kept";
const CHANGED: &str = "has changes that are not in the moved copy";
const DAY: u64 = 86400;

#[derive(Clone)]
pub struct Cleanup {
    pub home: PathBuf,
    pub host: String,
    pub days: u64,
}

#[derive(Serialize)]
pub struct Kept {
    pub name: String,
    pub path: PathBuf,
    pub reason: &'static str,
    pub until: Option<u64>,
}

fn copies(state: State) -> &'static [&'static str] {
    match state {
        State::Committed | State::Aborted | State::Expired => &["bundle", "precopy-destination"],
        State::Released => &["precopy"],
        State::RolledBack | State::Cancelled => &["bundle", "precopy"],
        _ => &[],
    }
}

fn finished(records: &[&Record]) -> u64 {
    let updated = records.iter().map(|record| record.updated);
    updated.max().unwrap_or(u64::MAX)
}

fn called_off(record: &Record) -> bool {
    matches!(record.state, State::Aborted | State::Expired)
}

fn landed(records: &[&Record]) -> Option<bool> {
    let last = records.last()?;
    (last.role == Role::Destination).then(|| called_off(last))
}

fn plain(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(failure) if failure.kind() == ErrorKind::NotFound => Ok(false),
        Err(failure) => Err(session::error(failure)),
    }
}

fn folder(home: &Path, id: &str) -> Result<Option<PathBuf>> {
    location(home, id)?;
    let moves = home.join("moves");
    let folder = moves.join(id);
    for path in [&moves, &folder] {
        if !plain(path)? {
            return match fs::symlink_metadata(path) {
                Ok(_) => Err(session::error("move folder is not a plain folder")),
                Err(_) => Ok(None),
            };
        }
    }
    Ok(Some(folder))
}

fn finish(folder: &Path, name: &str) -> Result<bool> {
    let aside = folder.join(format!("{ASIDE}{name}"));
    let found = plain(&aside)?;
    if found {
        fs::remove_dir_all(&aside).map_err(session::error)?;
    }
    Ok(found)
}

fn remove(folder: &Path, name: &str) -> Result<bool> {
    let finished = finish(folder, name)?;
    let path = folder.join(name);
    if !plain(&path)? {
        return Ok(finished);
    }
    fs::rename(path, folder.join(format!("{ASIDE}{name}")))
        .and_then(|()| fs::File::open(folder)?.sync_all())
        .map_err(session::error)?;
    finish(folder, name)
}

fn blocked(view: &View, records: &[&Record]) -> Option<&'static str> {
    if records.is_empty() || records.iter().any(|record| !record.state.terminal()) {
        return Some("the move is not finished");
    }
    let source = view.source.as_ref();
    let contested = records.iter().any(|record| {
        record.role == Role::Destination
            && rollback::quarantined(record)
            && source.is_none_or(|source| source.report["reconciliation"]["status"] != "complete")
    });
    if contested || source.is_some_and(rollback::pending) {
        return Some("a rollback of this move is still pending");
    }
    view.attempts
        .iter()
        .any(|attempt| matches!(attempt.outcome, Outcome::Intended | Outcome::Unknown))
        .then_some("an earlier step of this move has an unknown result")
}

fn put_back(vault: &Path) -> bool {
    fs::symlink_metadata(vault.join("put-back")).is_ok_and(|marker| marker.is_file())
}

fn arrival_finished(arrival: &Path) -> Result<bool> {
    for entry in fs::read_dir(arrival).map_err(session::error)? {
        let entry = entry.map_err(session::error)?;
        let vault = entry.path();
        if !matches!(entry.file_name().to_str(), Some("unit" | "session")) || !plain(&vault)? {
            return Ok(false);
        }
        let journal = vault.join("journal.json");
        let placed = journal.is_symlink() || journal.try_exists().map_err(session::error)?;
        if placed && !put_back(&vault) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn undo(folder: &Path) -> Result<bool> {
    let arrival = folder.join("arrival");
    let mut outcome = Ok(false);
    for vault in ["unit", "session"].map(|name| arrival.join(name)) {
        if plain(&arrival)? && plain(&vault)? && !put_back(&vault) {
            outcome = outcome.and(arrival::undo(&vault, false).map(|()| true));
        }
    }
    outcome
}

fn git(workspace: &Path, args: &str) -> Result<Vec<u8>> {
    let safe = "--no-optional-locks -c core.fsmonitor=false -c core.hooksPath=/dev/null";
    let arguments = safe.split(' ').chain(args.split(' ')).map(Into::into);
    let arguments: Vec<_> = arguments.collect();
    let program = Path::new("/usr/bin/git");
    let limit = Duration::from_secs(30);
    let output = command::run(program, &arguments, Some(workspace), limit, 32 << 20)
        .map_err(session::error)?;
    if !output.status.success() {
        return Err(session::error("workspace comparison helper failed"));
    }
    Ok(output.stdout)
}

fn extra_file(workspace: &Path, known: &BTreeSet<PathBuf>, repository: bool) -> Result<bool> {
    let mut pending = vec![PathBuf::new()];
    let mut inspected = 0;
    while let Some(relative) = pending.pop() {
        for entry in fs::read_dir(workspace.join(&relative)).map_err(session::error)? {
            let entry = entry.map_err(session::error)?;
            inspected += 1;
            if inspected > 200_000 {
                return Err(session::error("workspace comparison bound reached"));
            }
            let path = relative.join(entry.file_name());
            if entry.file_name() == ".git" {
                if repository && relative.as_os_str().is_empty() {
                    continue;
                }
                return Ok(true);
            }
            if entry.file_type().map_err(session::error)?.is_dir() {
                pending.push(path);
            } else if !known.contains(&path) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn unchanged(path: &Path, bundle: &Path, record: &Record) -> Result<bool> {
    if Some(workspace::bundle_digest(bundle)?) != record.manifest_sha256 {
        return Err(session::error("moved copy is not the recorded one"));
    }
    let manifest = workspace::load(bundle)?;
    let repository = manifest.head.is_some();
    if repository && !plain(&path.join(".git"))? || workspace::verify(path, &manifest).is_err() {
        return Ok(false);
    }
    let entries = manifest.entries.into_iter();
    let mut known: BTreeSet<_> = entries.map(|entry| entry.path).collect();
    if repository {
        let own = "rev-list --max-count=1 --all --reflog --not HEAD --remotes";
        let nested = ["worktrees", "modules"].map(|name| path.join(".git").join(name));
        if nested.iter().any(|path| path.exists()) || !git(path, own)?.is_empty() {
            return Ok(false);
        }
        let tracked = git(path, "ls-files -z")?;
        let tracked = tracked.split(|byte| *byte == 0).map(OsStr::from_bytes);
        known.extend(tracked.map(PathBuf::from));
    }
    Ok(!extra_file(path, &known, repository)?)
}

pub fn occupied(workspace: &Path, units: &[Unit]) -> bool {
    let real = workspace.canonicalize();
    let real = real.as_deref().unwrap_or(workspace);
    units
        .iter()
        .flat_map(|unit| [&unit.spec.cwd, &unit.spec.launch.cwd])
        .map(Path::new)
        .any(|cwd| {
            cwd.starts_with(workspace) || cwd.canonicalize().is_ok_and(|cwd| cwd.starts_with(real))
        })
}

impl Cleanup {
    fn local<'v>(&self, view: &'v View) -> Vec<&'v Record> {
        let source = view.source.iter();
        let destination = view.destination.iter();
        source
            .filter(|record| record.binding.source == self.host)
            .chain(destination.filter(|record| record.binding.destination == self.host))
            .collect()
    }

    pub fn waiting(&self, id: &str) -> bool {
        let Ok(Some(folder)) = folder(&self.home, id) else {
            return false;
        };
        location(&self.home, id).is_ok_and(|path| path.exists())
            || names(&folder).is_ok_and(|names| {
                let due = |name: &String| COPIES.contains(&&**name) || name.starts_with(ASIDE);
                names.iter().any(due)
            })
    }

    pub fn clean(
        &self,
        view: &View,
        now: u64,
        in_use: impl Fn(&Path) -> Result<bool>,
    ) -> Result<bool> {
        let records = self.local(view);
        let released = records.iter().filter(|it| it.state == State::Released);
        let mut results: Vec<_> = released
            .map(|record| gc(&self.home, record, now, self.days))
            .collect();
        if blocked(view, &records).is_none()
            && let Some(record) = records.first()
            && let Some(folder) = folder(&self.home, &record.binding.id)?
        {
            let names = COPIES.into_iter().chain(["workspace"]);
            results.extend(names.map(|name| finish(&folder, name)));
            let mut compared = true;
            for record in records.iter().filter(|record| called_off(record)) {
                results.push(undo(&folder));
                let settled = settle(&folder, record, &in_use);
                compared = settled.is_ok();
                results.push(settled);
            }
            for name in records.iter().flat_map(|record| copies(record.state)) {
                if compared || *name != "bundle" {
                    results.push(remove(&folder, name));
                }
            }
            let arrival = folder.join("arrival");
            if landed(&records).is_some()
                && now >= self.after(finished(&records))
                && plain(&arrival)?
                && arrival_finished(&arrival)?
            {
                results.push(remove(&folder, "arrival"));
            }
        }
        results
            .into_iter()
            .try_fold(false, |changed, result| Ok(changed | result?))
    }

    fn after(&self, start: u64) -> u64 {
        start.saturating_add(self.days.saturating_mul(DAY))
    }

    pub fn kept(&self, view: &View, in_use: impl Fn(&Path) -> bool) -> Vec<Kept> {
        let records = self.local(view);
        let Some(record) = records.first() else {
            return Vec::new();
        };
        let id = &record.binding.id;
        let root = self.home.join("moves").join(id);
        let found = folder(&self.home, id)
            .and_then(|folder| folder.map_or(Ok(Vec::new()), |folder| names(&folder)));
        let mut kept: Vec<_> = match found {
            Err(_) => vec![Kept {
                name: id.clone(),
                path: root,
                reason: "could not be read as a folder",
                until: None,
            }],
            Ok(names) => names
                .into_iter()
                .map(|name| {
                    let path = root.join(&name);
                    let (reason, until) = self.reason(view, &records, &path, &name, &in_use);
                    Kept {
                        name,
                        path,
                        reason,
                        until,
                    }
                })
                .collect(),
        };
        if let Ok(path) = location(&self.home, id)
            && path.join("bundle").exists()
        {
            let receipt = session::read(&path, Path::new("receipt.json"))
                .ok()
                .filter(|_| record.state == State::Released)
                .and_then(|bytes| serde_json::from_slice::<Receipt>(&bytes).ok());
            kept.push(Kept {
                name: "retained".into(),
                path,
                reason: "holds what the source sent, for a while after the move",
                until: receipt.map(|receipt| self.after(receipt.retained_at)),
            });
        }
        kept
    }

    fn reason(
        &self,
        view: &View,
        records: &[&Record],
        path: &Path,
        name: &str,
        in_use: impl Fn(&Path) -> bool,
    ) -> (&'static str, Option<u64>) {
        let real = |path: &Path| plain(path).unwrap_or(false);
        let finished = finished(records);
        let copied = |record: &&Record| copies(record.state).contains(&name);
        let stays = match (name, landed(records)) {
            _ if !real(path) => "is a link, not a folder, so it is left alone",
            ("workspace", _) if in_use(path) => "a session works here",
            _ if let Some(reason) = blocked(view, records) => reason,
            _ if name.starts_with(ASIDE) => return ("is being removed", Some(finished)),
            _ if records.iter().any(copied) => {
                return ("waits for the next cleanup", Some(finished));
            }
            ("workspace", Some(false)) => "holds the project the session was moved to",
            ("workspace", Some(true)) if path.with_file_name(VERDICT).exists() => CHANGED,
            ("workspace", Some(true)) if real(&path.with_file_name("bundle")) => {
                "has not been compared with the moved copy yet"
            }
            ("workspace", Some(true)) => "could not be compared with the moved copy",
            ("arrival", Some(_)) if arrival_finished(path).unwrap_or(false) => {
                let until = Some(self.after(finished));
                return ("holds files set aside when the session arrived", until);
            }
            ("arrival", Some(true)) => "holds files that could not be put back yet",
            ("arrival", Some(false)) => "holds files from before the session arrived",
            _ if name.starts_with("salvage-") => "holds work saved from the copy that was stopped",
            _ => "is not a folder that cleanup removes",
        };
        (stays, None)
    }
}

fn names(folder: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(folder).map_err(session::error)? {
        let entry = entry.map_err(session::error)?;
        let kind = entry.file_type().map_err(session::error)?;
        if kind.is_dir() || kind.is_symlink() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();
    Ok(names)
}

fn settle(folder: &Path, record: &Record, in_use: impl Fn(&Path) -> Result<bool>) -> Result<bool> {
    let path = folder.join("workspace");
    let bundle = folder.join("bundle");
    if !plain(&path)?
        || !plain(&bundle)?
        || fs::symlink_metadata(folder.join(VERDICT)).is_ok()
        || in_use(&path)?
    {
        return Ok(false);
    }
    match unchanged(&path, &bundle, record) {
        Ok(true) if in_use(&path)? => Ok(false),
        Ok(true) => remove(folder, "workspace"),
        Ok(false) => session::put(folder, Path::new(VERDICT), CHANGED.as_bytes()),
        Err(_) => Ok(false),
    }
}

#[cfg(test)]
mod tests;
