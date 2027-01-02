use super::{
    Outcome, Record, Role, State, View, arrival, rollback, session,
    workspace::{self, original},
};
use crate::{runtimes::AdapterError, units::Unit};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::ErrorKind,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, AdapterError>;
type InUse<'a> = &'a dyn Fn(&Path, Option<&str>) -> Result<bool>;
type Reason = (&'static str, Option<u64>);
pub type Errors = BTreeMap<String, String>;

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
const COPIES: [&str; 8] = [
    "bundle",
    "precopy",
    "precopy-destination",
    "ahead",
    "history",
    "history-unfinished",
    "arrival",
    original::FOLDER,
];
const VERDICT: &str = "workspace-kept";
const CHANGED: &str = "has changes that are not in the moved copy";
const SET_ASIDE: &str = "holds files from before the session arrived that were not put back";
const RETAINED: &str = "retained";
const ERROR_CHARS: usize = 300;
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Default)]
pub struct Cleaned {
    pub changed: bool,
    pub errors: Errors,
}

impl Cleaned {
    fn note(&mut self, name: &str, result: Result<bool>) {
        match result {
            Ok(changed) => self.changed |= changed,
            Err(failure) => {
                self.errors.insert(name.into(), bounded(&failure));
            }
        }
    }
}

fn bounded(failure: &AdapterError) -> String {
    failure.message.chars().take(ERROR_CHARS).collect()
}

fn copies(state: State) -> &'static [&'static str] {
    match state {
        State::Committed | State::Aborted | State::Expired => &[
            "bundle",
            "precopy-destination",
            "ahead",
            "history",
            "history-unfinished",
        ],
        State::Released => &["precopy", "ahead"],
        State::RolledBack | State::Cancelled => &["bundle", "precopy", "ahead"],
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
    Ok(!absent(path) && fs::symlink_metadata(path).map_err(session::error)?.is_dir())
}

fn vacant(path: &Path) -> Result<bool> {
    Ok(plain(path)? && fs::read_dir(path).map_err(session::error)?.next().is_none())
}

fn folder(home: &Path, id: &str) -> Result<Option<PathBuf>> {
    location(home, id)?;
    let moves = home.join("moves");
    let folder = moves.join(id);
    for path in [&moves, &folder] {
        if absent(path) {
            return Ok(None);
        }
        if !plain(path)? {
            return Err(session::error("move folder is not a plain folder"));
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

fn absent(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|failure| failure.kind() == ErrorKind::NotFound)
}

fn arrival_keeps(arrival: &Path) -> Result<Option<&'static str>> {
    for entry in fs::read_dir(arrival).map_err(session::error)? {
        let entry = entry.map_err(session::error)?;
        let vault = entry.path();
        if !matches!(entry.file_name().to_str(), Some("unit" | "session")) || !plain(&vault)? {
            return Ok(Some("holds something that cleanup does not know"));
        }
        let before = vault.join("before");
        if !absent(&before) && (!plain(&before)? || extra_file(&before, &BTreeSet::new())?) {
            return Ok(Some(SET_ASIDE));
        }
        if !absent(&vault.join("journal.json")) && !put_back(&vault) {
            return Ok(Some("holds files the session brought that were not undone"));
        }
    }
    Ok(None)
}

fn replaced_keeps(vault: &Path, called_off: bool) -> Result<Option<&'static str>> {
    let landed = !called_off && original::stands(vault);
    if !landed && !put_back(vault) {
        return Ok(Some(
            "holds files of the project folder that were not put back",
        ));
    }
    let after = vault.join("after");
    let later = !absent(&after) && extra_file(&after, &BTreeSet::new())?;
    Ok((later || !original::intact(vault)?).then_some("holds later changes to project files"))
}

fn remove_replaced(folder: &Path, called_off: bool) -> Result<bool> {
    let vault = folder.join(original::FOLDER);
    if !plain(&vault)? || replaced_keeps(&vault, called_off)?.is_some() {
        return Ok(false);
    }
    remove(folder, original::FOLDER)
}

fn restore_replaced(folder: &Path, unit: &str, in_use: InUse) -> Result<bool> {
    let vault = folder.join(original::FOLDER);
    if !plain(&vault)? || put_back(&vault) {
        return Ok(false);
    }
    original::undo(&vault, &|path| in_use(path, Some(unit))).map(|()| true)
}

pub fn discard(folder: &Path, name: &str) -> Result<()> {
    remove(folder, name).map(|_| ())
}

fn remove_arrival(folder: &Path) -> Result<bool> {
    let arrival = folder.join("arrival");
    if !plain(&arrival)? || arrival_keeps(&arrival)?.is_some() {
        return Ok(false);
    }
    remove(folder, "arrival")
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

fn git(path: &Path, args: &str) -> Result<Vec<u8>> {
    let args: Vec<_> = args.split(' ').map(Into::into).collect();
    workspace::git(path, &args)
}

fn extra_file(workspace: &Path, known: &BTreeSet<PathBuf>) -> Result<bool> {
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
            let folder = entry.file_type().map_err(session::error)?.is_dir();
            if folder && entry.file_name() != ".git" {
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
    let mut entries = manifest.entries.iter();
    let missing = entries.any(|entry| absent(&path.join(&entry.path)));
    if missing || repository && !plain(&path.join(".git"))? {
        return Ok(false);
    }
    match workspace::verify(path, &manifest) {
        Err(failure) if failure.message.starts_with("prepared workspace ") => return Ok(false),
        verified => verified?,
    }
    let entries = manifest.entries.into_iter();
    let mut known: BTreeSet<_> = entries.map(|entry| entry.path).collect();
    if repository {
        let own = "rev-list --max-count=1 --all --reflog --not HEAD --remotes";
        let nested = ["worktrees", "modules"].map(|name| path.join(".git").join(name));
        let refs = git(path, "for-each-ref --format=%(refname)")?;
        let branch = manifest.delta.and_then(|delta| delta.branch);
        let refs = String::from_utf8_lossy(&refs);
        let own_ref =
            |name: &str| !name.starts_with("refs/remotes/") && Some(name) != branch.as_deref();
        if nested.iter().any(|path| path.exists())
            || refs.lines().any(own_ref)
            || !git(path, own)?.is_empty()
        {
            return Ok(false);
        }
        known.insert(".git".into());
        let tracked = git(path, "ls-files -z")?;
        let tracked = tracked.split(|byte| *byte == 0).map(OsStr::from_bytes);
        known.extend(tracked.map(PathBuf::from));
    }
    Ok(!extra_file(path, &known)?)
}

pub fn others<'u>(units: &'u [Unit], own: Option<&str>) -> impl Iterator<Item = &'u Unit> {
    let open = units.iter().filter(|unit| unit.closed.is_none());
    open.filter(move |unit| Some(unit.id.as_str()) != own)
}

pub fn occupied<'u>(workspace: &Path, units: impl IntoIterator<Item = &'u Unit>) -> bool {
    occupied_paths(
        workspace,
        units
            .into_iter()
            .flat_map(|unit| [&unit.spec.cwd, &unit.spec.launch.cwd]),
    )
}

pub fn occupied_paths<'a>(workspace: &Path, paths: impl IntoIterator<Item = &'a String>) -> bool {
    let real = workspace.canonicalize();
    let real = real.as_deref().unwrap_or(workspace);
    paths.into_iter().map(Path::new).any(|cwd| {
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
                let empty =
                    |name: &str| name == "workspace" && vacant(&folder.join(name)).unwrap_or(true);
                let due = |name: &String| {
                    COPIES.contains(&&**name) || name.starts_with(ASIDE) || empty(name)
                };
                names.iter().any(due)
            })
    }

    pub fn clean(&self, view: &View, now: u64, in_use: InUse) -> Cleaned {
        let mut cleaned = Cleaned::default();
        let records = self.local(view);
        for record in records.iter().filter(|it| it.state == State::Released) {
            cleaned.note(RETAINED, gc(&self.home, record, now, self.days));
        }
        let Some(record) = records.first() else {
            return cleaned;
        };
        if blocked(view, &records).is_some() {
            return cleaned;
        }
        let id = &record.binding.id;
        let folder = match folder(&self.home, id) {
            Ok(Some(folder)) => folder,
            Ok(None) => return cleaned,
            Err(failure) => {
                cleaned.note(id, Err(failure));
                return cleaned;
            }
        };
        for name in COPIES.into_iter().chain(["workspace"]) {
            cleaned.note(name, finish(&folder, name));
        }
        let due = now >= self.after(finished(&records));
        let mut compared = true;
        for record in records.iter().filter(|record| called_off(record)) {
            cleaned.note("arrival", undo(&folder));
            let restored = restore_replaced(&folder, &record.binding.unit, in_use);
            cleaned.note(original::FOLDER, restored);
            let settled = settle(&folder, record, in_use);
            compared = settled.is_ok();
            cleaned.note("workspace", settled);
        }
        for name in records.iter().flat_map(|record| copies(record.state)) {
            if compared || due || *name != "bundle" {
                cleaned.note(name, remove(&folder, name));
            }
        }
        if let Some(called_off) = landed(&records).filter(|_| due) {
            cleaned.note("arrival", remove_arrival(&folder));
            cleaned.note(original::FOLDER, remove_replaced(&folder, called_off));
        }
        cleaned
    }

    fn after(&self, start: u64) -> u64 {
        start.saturating_add(self.days.saturating_mul(DAY))
    }

    pub fn kept(&self, view: &View, errors: &Errors, in_use: impl Fn(&Path) -> bool) -> Vec<Kept> {
        let records = self.local(view);
        let Some(record) = records.first() else {
            return Vec::new();
        };
        let id = &record.binding.id;
        let root = self.home.join("moves").join(id);
        let found = folder(&self.home, id)
            .and_then(|folder| folder.map_or(Ok(Vec::new()), |folder| names(&folder)));
        let entry = |name: &str, path, (reason, until)| Kept {
            name: name.into(),
            path,
            reason,
            until,
            error: errors
                .get(name.strip_prefix(ASIDE).unwrap_or(name))
                .or_else(|| errors.get(id))
                .cloned(),
        };
        let mut kept: Vec<_> = match found {
            Err(failure) => vec![Kept {
                error: Some(bounded(&failure)),
                ..entry(id, root, ("could not be read", None))
            }],
            Ok(names) => names
                .iter()
                .map(|name| {
                    let path = root.join(name);
                    let reason = self.reason(view, &path, name, in_use(&path));
                    entry(name, path, reason)
                })
                .collect(),
        };
        if let Ok(path) = location(&self.home, id)
            && (path.join("bundle").exists() || (path.exists() && errors.contains_key(RETAINED)))
        {
            let receipt = session::read(&path, Path::new("receipt.json"))
                .ok()
                .filter(|_| record.state == State::Released)
                .and_then(|bytes| serde_json::from_slice::<Receipt>(&bytes).ok());
            let until = receipt.map(|receipt| self.after(receipt.retained_at));
            let reason = "holds what the source sent, for a while after the move";
            kept.push(entry(RETAINED, path, (reason, until)));
        }
        kept
    }

    fn reason(&self, view: &View, path: &Path, name: &str, in_use: bool) -> Reason {
        let records = &self.local(view);
        let real = |path: &Path| plain(path).unwrap_or(false);
        let now = Some(finished(records));
        let later = Some(self.after(finished(records)));
        let copied = |record: &&Record| copies(record.state).contains(&name);
        let stays = match (name, landed(records)) {
            _ if !real(path) => "is a link, not a folder, so it is left alone",
            ("workspace", _) if in_use => "a session works here",
            _ if let Some(reason) = blocked(view, records) => reason,
            _ if name.starts_with(ASIDE) => return ("is being removed", now),
            _ if records.iter().any(copied) => return ("waits for the next cleanup", now),
            ("workspace", Some(false)) => "holds the project the session was moved to",
            ("workspace", Some(true)) if vacant(path).unwrap_or(false) => {
                return ("is empty and waits for the next cleanup", now);
            }
            ("workspace", Some(true)) if path.with_file_name(VERDICT).exists() => CHANGED,
            ("workspace", Some(true)) if real(&path.with_file_name("bundle")) => {
                "is not yet known to equal the moved copy, so cleanup compares it again"
            }
            ("workspace", Some(true)) => "could not be compared with the moved copy",
            ("arrival", Some(_)) => match arrival_keeps(path) {
                Ok(None) => return ("holds files set aside for the session", later),
                Ok(Some(reason)) => reason,
                Err(_) => "could not be read",
            },
            (original::FOLDER, Some(called_off)) => match replaced_keeps(path, called_off) {
                Ok(None) => return ("holds the files that were replaced in the project", later),
                Ok(Some(reason)) => reason,
                Err(_) => "could not be read",
            },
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

fn remove_vacant(path: &Path) -> Result<bool> {
    match fs::remove_dir(path) {
        Err(failure) if failure.kind() == ErrorKind::DirectoryNotEmpty => Ok(false),
        removed => removed.map(|()| true).map_err(session::error),
    }
}

fn settle(folder: &Path, record: &Record, in_use: InUse) -> Result<bool> {
    let path = folder.join("workspace");
    if vacant(&path)? {
        return if in_use(&path, None)? {
            Ok(false)
        } else {
            remove_vacant(&path)
        };
    }
    let bundle = folder.join("bundle");
    let settled = !plain(&path)? || !plain(&bundle)? || !absent(&folder.join(VERDICT));
    if settled || in_use(&path, None)? {
        return Ok(false);
    }
    match unchanged(&path, &bundle, record)? {
        true if in_use(&path, None)? => Ok(false),
        true => remove(folder, "workspace"),
        false => session::put(folder, Path::new(VERDICT), CHANGED.as_bytes()),
    }
}

#[cfg(test)]
mod tests;
