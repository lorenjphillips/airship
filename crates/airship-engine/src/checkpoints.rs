use crate::{
    moves::{command, session, transfer, workspace},
    operations,
    runtimes::AdapterError,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::Duration,
};

type Result<T> = std::result::Result<T, AdapterError>;
pub const MAX_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_FILES: usize = 1024;
pub const MAX_COUNT: usize = 32;
pub const RETAIN_BYTES: u64 = 256 * 1024 * 1024;
pub const CHUNK_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub source: String,
    pub unit: String,
    pub unit_id: String,
    pub launch_id: String,
    pub session_id: Option<String>,
    pub runtime: String,
    pub captured_at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub version: u32,
    pub metadata: Metadata,
    pub files: Vec<Artifact>,
    pub bytes: u64,
    pub workspace_digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Summary {
    pub id: String,
    #[serde(flatten)]
    pub metadata: Metadata,
    pub bytes: u64,
    pub age_seconds: u64,
    pub work_only: bool,
    pub limitation: String,
}

fn fail(value: impl std::fmt::Display) -> AdapterError {
    session::error(value)
}
fn git(root: &Path, args: &[OsString]) -> Result<Vec<u8>> {
    git_status(root, args, false)
}
fn git_status(root: &Path, args: &[OsString], allow_one: bool) -> Result<Vec<u8>> {
    let mut values: Vec<OsString> = [
        "--no-pager",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.attributesFile=/dev/null",
    ]
    .iter()
    .map(Into::into)
    .collect();
    values.extend_from_slice(args);
    let out = command::run(
        Path::new("/usr/bin/git"),
        &values,
        Some(root),
        Duration::from_secs(30),
        MAX_BYTES as usize,
    )
    .map_err(fail)?;
    if !out.status.success() && !(allow_one && out.status.code() == Some(1)) {
        return Err(fail(
            "checkpoint Git operation failed; repository must have a committed HEAD and no concurrent Git operation",
        ));
    }
    Ok(out.stdout)
}
fn words(args: &[&str]) -> Vec<OsString> {
    args.iter().map(Into::into).collect()
}
fn sync(path: &Path) -> Result<()> {
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(fail)
}
fn sync_tree(root: &Path) -> Result<()> {
    let mut directories = BTreeSet::new();
    for path in transfer::files(root)? {
        sync(&root.join(&path))?;
        for parent in path
            .ancestors()
            .skip(1)
            .filter(|p| !p.as_os_str().is_empty())
        {
            directories.insert(root.join(parent));
        }
    }
    let mut directories = directories.into_iter().collect::<Vec<_>>();
    directories.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for directory in directories {
        sync(&directory)?;
    }
    sync(root)
}
fn private(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path).map_err(fail)?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || path.canonicalize().map_err(fail)? != path
    {
        return Err(fail(
            "checkpoint directory must be canonical and contain no symlinks",
        ));
    }
    Ok(())
}
pub fn open(paths: &crate::paths::Paths) -> Result<PathBuf> {
    paths.validate().map_err(fail)?;
    let target = paths.checkpoints();
    session::directory(
        paths.home(),
        target.strip_prefix(paths.home()).map_err(fail)?,
    )
}
pub fn lock(root: &Path) -> Result<File> {
    private(root)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(root.join("lock"))
        .map_err(fail)?;
    file.try_lock()
        .map_err(|_| fail("checkpoint worker is busy"))?;
    Ok(file)
}
fn valid_id(id: &str) -> bool {
    id.len() == 67
        && id.starts_with("cp-")
        && id[3..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn location(root: &Path, id: &str) -> Result<PathBuf> {
    private(root)?;
    if !valid_id(id) {
        return Err(fail("invalid checkpoint identity"));
    }
    Ok(root.join(id))
}
fn sensitive(path: &Path) -> bool {
    path.components().any(|part| {
        let name = part.as_os_str().to_string_lossy().to_ascii_lowercase();
        name == ".env"
            || name.starts_with(".env.")
            || [".envrc", ".npmrc", ".netrc", ".pypirc", ".git-credentials"]
                .contains(&name.as_str())
            || name.starts_with("id_rsa")
            || name.starts_with("id_ed25519")
            || name == ".ssh"
            || name == ".aws"
            || name == ".config"
            || name == ".local"
            || name == ".airship"
            || name.contains("credential")
            || name.contains("secret")
            || name == "auth.json"
            || name == "credentials.json"
            || name.ends_with(".pem")
            || name.ends_with(".key")
            || name == ".git"
    })
}
fn paths(bytes: &[u8]) -> Vec<PathBuf> {
    bytes
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| PathBuf::from(std::ffi::OsStr::from_bytes(p)))
        .collect()
}
fn permitted(path: &Path) -> Result<()> {
    session::relative(path)?;
    if sensitive(path) {
        return Err(fail(
            "workspace contains protected paths; checkpoint refused",
        ));
    }
    Ok(())
}
fn summary(id: String, receipt: &Receipt, now: u64) -> Summary {
    Summary { id, metadata:receipt.metadata.clone(), bytes:receipt.bytes, age_seconds:now.saturating_sub(receipt.metadata.captured_at), work_only:true, limitation:"Work-only live file capture; no runtime resume or stop proof. Concurrent application writes are not quiescent.".into() }
}
fn receipt(root: &Path, id: &str) -> Result<Receipt> {
    let target = location(root, id)?;
    let bytes = session::read(&target, Path::new("checkpoint.json"))?;
    if bytes.len() > 512 * 1024 || format!("cp-{}", operations::hash(&bytes)) != id {
        return Err(fail("checkpoint receipt identity mismatch"));
    }
    let receipt: Receipt = serde_json::from_slice(&bytes).map_err(fail)?;
    validate_receipt(&receipt)?;
    Ok(receipt)
}
pub fn validate_receipt(receipt: &Receipt) -> Result<()> {
    let metadata_bytes = serde_json::to_vec(receipt).map_err(fail)?.len() as u64;
    if receipt.version != 1
        || serde_json::to_vec(&receipt.metadata).map_err(fail)?.len() > 4096
        || receipt.files.len() > MAX_FILES + 3
        || receipt.bytes > MAX_BYTES
        || metadata_bytes > 512 * 1024
        || receipt.bytes.saturating_add(metadata_bytes) > MAX_BYTES
    {
        return Err(fail("checkpoint bounds exceeded"));
    }
    let mut seen = BTreeSet::new();
    let mut bytes = 0u64;
    for file in &receipt.files {
        session::relative(&file.path)?;
        if !seen.insert(&file.path) || file.bytes > MAX_BYTES || file.sha256.len() != 64 {
            return Err(fail("invalid checkpoint artifact"));
        }
        if !["workspace.json", "index.patch", "history.bundle"]
            .contains(&file.path.to_string_lossy().as_ref())
        {
            permitted(file.path.strip_prefix("files").map_err(fail)?)?;
        }
        bytes = bytes
            .checked_add(file.bytes)
            .ok_or_else(|| fail("checkpoint bytes overflow"))?;
    }
    if bytes != receipt.bytes {
        return Err(fail("checkpoint size mismatch"));
    }
    Ok(())
}
pub fn verify(root: &Path, id: &str) -> Result<Receipt> {
    let receipt = receipt(root, id)?;
    verify_directory(&location(root, id)?, &receipt)?;
    Ok(receipt)
}
fn verify_directory(target: &Path, receipt: &Receipt) -> Result<()> {
    validate_receipt(receipt)?;
    let actual = transfer::files(target)?;
    let expected: BTreeSet<_> = receipt
        .files
        .iter()
        .map(|f| f.path.clone())
        .chain(std::iter::once(PathBuf::from("checkpoint.json")))
        .collect();
    if actual.into_iter().collect::<BTreeSet<_>>() != expected {
        return Err(fail("checkpoint has unrecognized artifacts"));
    }
    fn directories(path: &Path, relative: &Path, expected: &BTreeSet<PathBuf>) -> Result<()> {
        for entry in fs::read_dir(path.join(relative)).map_err(fail)? {
            let entry = entry.map_err(fail)?;
            let nested = relative.join(entry.file_name());
            if entry.file_type().map_err(fail)?.is_dir() {
                if !expected
                    .iter()
                    .any(|file| file.starts_with(&nested) && file != &nested)
                {
                    return Err(fail("checkpoint has an unrecognized directory"));
                }
                directories(path, &nested, expected)?;
            }
        }
        Ok(())
    }
    directories(target, Path::new(""), &expected)?;
    for artifact in &receipt.files {
        let data = session::read(target, &artifact.path)?;
        if data.len() as u64 != artifact.bytes || operations::hash(&data) != artifact.sha256 {
            return Err(fail("checkpoint artifact integrity failure"));
        }
    }
    let manifest = workspace::load(target)?;
    if manifest.entries.len() > MAX_FILES
        || manifest
            .entries
            .iter()
            .any(|e| e.link.is_some() || sensitive(&e.path))
        || workspace::digest(&manifest)? != receipt.workspace_digest
    {
        return Err(fail("checkpoint workspace integrity failure"));
    }
    Ok(())
}
pub fn list(root: &Path, now: u64) -> Result<Vec<Summary>> {
    match fs::symlink_metadata(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(fail(error)),
        Ok(_) => {}
    }
    private(root)?;
    let mut result = Vec::new();
    for entry in fs::read_dir(root).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if valid_id(&id)
            && let Ok(receipt) = receipt(root, &id)
        {
            result.push(summary(id, &receipt, now));
        }
        if result.len() > MAX_COUNT {
            return Err(fail(
                "checkpoint store exceeds count bound; inspect retained artifacts",
            ));
        }
    }
    result.sort_by(|a, b| {
        b.metadata
            .captured_at
            .cmp(&a.metadata.captured_at)
            .then(a.id.cmp(&b.id))
    });
    Ok(result)
}
fn usage(root: &Path) -> Result<(usize, u64)> {
    let mut count = 0usize;
    let mut bytes = 0u64;
    for entry in fs::read_dir(root).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        if entry.file_name() == "lock" {
            continue;
        }
        count += 1;
        for file in transfer::files(&entry.path())? {
            bytes = bytes
                .checked_add(
                    fs::symlink_metadata(entry.path().join(file))
                        .map_err(fail)?
                        .len(),
                )
                .ok_or_else(|| fail("checkpoint store overflow"))?;
        }
    }
    Ok((count, bytes))
}
pub fn gc(root: &Path, incoming: u64) -> Result<()> {
    let mut retained = list(root, 0)?;
    loop {
        let (count, bytes) = usage(root)?;
        if count < MAX_COUNT && bytes.saturating_add(incoming) < RETAIN_BYTES {
            return Ok(());
        }
        let candidate = retained
            .pop()
            .ok_or_else(|| fail("checkpoint storage full; unverifiable material preserved"))?;
        if verify(root, &candidate.id).is_err() {
            continue;
        }
        let target = location(root, &candidate.id)?;
        fs::remove_dir_all(target).map_err(fail)?;
        sync(root)?;
    }
}

pub fn capture(
    root: &Path,
    source: &Path,
    metadata: Metadata,
    excluded: &[PathBuf],
) -> Result<Summary> {
    private(root)?;
    let source = source.canonicalize().map_err(fail)?;
    if root.starts_with(&source) || excluded.iter().any(|p| source.starts_with(p)) {
        return Err(fail("checkpoint workspace overlaps a protected home"));
    }
    if PathBuf::from(
        String::from_utf8(git(&source, &words(&["rev-parse", "--show-toplevel"]))?)
            .map_err(fail)?
            .trim(),
    )
    .canonicalize()
    .map_err(fail)?
        != source
    {
        return Err(fail("checkpoint requires a repository root"));
    }
    let refs = git(&source, &words(&["show-ref", "--head"]))?;
    let history = git(
        &source,
        &words(&["log", "--format=", "--name-only", "-z", "--all", "HEAD"]),
    )?;
    let history_paths = paths(&history).into_iter().collect::<BTreeSet<_>>();
    if history_paths.len() > MAX_FILES {
        return Err(fail("checkpoint history path count exceeds bound"));
    }
    let mut ignored = words(&["check-ignore", "--no-index", "--"]);
    ignored.extend(history_paths.iter().map(|p| p.as_os_str().to_owned()));
    if ignored.len() > 3 && !git_status(&source, &ignored, true)?.is_empty() {
        return Err(fail(
            "reachable history contains ignored files; checkpoint refused",
        ));
    }
    for path in history_paths {
        permitted(&path)?;
        if excluded.iter().any(|p| source.join(&path).starts_with(p)) {
            return Err(fail("Git history overlaps a protected runtime home"));
        }
    }
    if !git(
        &source,
        &words(&[
            "ls-files",
            "--cached",
            "--ignored",
            "--exclude-standard",
            "-z",
        ]),
    )?
    .is_empty()
    {
        return Err(fail(
            "tracked ignored files prevent a secret-free history checkpoint",
        ));
    }
    let directory = PathBuf::from(
        String::from_utf8(git(&source, &words(&["rev-parse", "--absolute-git-dir"]))?)
            .map_err(fail)?
            .trim(),
    );
    for marker in [
        "index.lock",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "rebase-merge",
        "rebase-apply",
        "BISECT_LOG",
    ] {
        if directory.join(marker).exists() {
            return Err(fail("checkpoint refused during active Git operation"));
        }
    }
    let head = String::from_utf8(git(&source, &words(&["rev-parse", "HEAD"]))?)
        .map_err(fail)?
        .trim()
        .to_owned();
    for path in paths(&git(
        &source,
        &words(&["diff", "--cached", "--name-only", "-z", "HEAD"]),
    )?) {
        permitted(&path)?;
        if excluded.iter().any(|p| source.join(&path).starts_with(p)) {
            return Err(fail("staged paths overlap a protected runtime home"));
        }
    }
    let index = git(
        &source,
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
    )?;
    let candidates = paths(&git(
        &source,
        &words(&[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ]),
    )?);
    if candidates.len() > MAX_FILES {
        return Err(fail("checkpoint file count exceeds bound"));
    }
    gc(root, MAX_BYTES)?;
    let temp = root.join("capture-pending");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&temp)
        .map_err(|_| fail("checkpoint capture pending artifact exists; inspect before retrying"))?;
    sync(root)?;
    let result = (|| {
        let bundle = git(&source, &words(&["bundle", "create", "-", "--all", "HEAD"]))?;
        session::put(&temp, Path::new("history.bundle"), &bundle)?;
        session::put(&temp, Path::new("index.patch"), &index)?;
        let mut manifest = workspace::Manifest {
            delta: None,
            entries: vec![],
            head: Some(head.clone()),
            bundle_sha256: Some(operations::hash(&bundle)),
            index_sha256: Some(operations::hash(&index)),
            bytes: 0,
        };
        for path in candidates.into_iter().collect::<BTreeSet<_>>() {
            if sensitive(&path) || excluded.iter().any(|p| source.join(&path).starts_with(p)) {
                continue;
            }
            permitted(&path)?;
            let stat = match fs::symlink_metadata(source.join(&path)) {
                Ok(stat) => stat,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(fail(e)),
            };
            if !stat.is_file() || stat.file_type().is_symlink() {
                return Err(fail(
                    "checkpoint refuses symlinks, submodules and special files",
                ));
            }
            let data = session::read(&source, &path)?;
            manifest.bytes += data.len() as u64;
            if manifest.bytes + bundle.len() as u64 + index.len() as u64 > MAX_BYTES {
                return Err(fail("checkpoint exceeds byte bound"));
            }
            session::put(&temp, &Path::new("files").join(&path), &data)?;
            manifest.entries.push(workspace::Entry {
                path,
                bytes: data.len() as u64,
                sha256: Some(operations::hash(&data)),
                executable: stat.mode() & 0o111 != 0,
                link: None,
            });
        }
        if git(&source, &words(&["rev-parse", "HEAD"]))? != format!("{head}\n").as_bytes()
            || git(
                &source,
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
            )? != index
        {
            return Err(fail("Git state changed during checkpoint"));
        }
        if git(&source, &words(&["show-ref", "--head"]))? != refs {
            return Err(fail("Git references changed during checkpoint"));
        }
        for path in paths(&git(
            &source,
            &words(&["diff", "--cached", "--name-only", "-z", "HEAD"]),
        )?) {
            permitted(&path)?;
            if excluded.iter().any(|p| source.join(&path).starts_with(p)) {
                return Err(fail("staged paths overlap a protected runtime home"));
            }
        }
        session::put(
            &temp,
            Path::new("workspace.json"),
            &serde_json::to_vec(&manifest).map_err(fail)?,
        )?;
        let files = transfer::files(&temp)?
            .into_iter()
            .map(|path| {
                let data = session::read(&temp, &path)?;
                Ok(Artifact {
                    path,
                    bytes: data.len() as u64,
                    sha256: operations::hash(&data),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let receipt = Receipt {
            version: 1,
            metadata,
            bytes: files.iter().map(|f| f.bytes).sum(),
            files,
            workspace_digest: workspace::digest(&manifest)?,
        };
        publish(root, &temp, &receipt)
    })();
    if result.is_err() {
        fs::remove_dir_all(&temp).map_err(fail)?;
        sync(root)?;
    }
    result
}
fn publish(root: &Path, temp: &Path, receipt: &Receipt) -> Result<Summary> {
    let bytes = serde_json::to_vec(receipt).map_err(fail)?;
    let id = format!("cp-{}", operations::hash(&bytes));
    session::put(temp, Path::new("checkpoint.json"), &bytes)?;
    verify_directory(temp, receipt)?;
    sync_tree(temp)?;
    let target = location(root, &id)?;
    if fs::symlink_metadata(&target).is_ok() {
        return Err(fail("checkpoint already exists"));
    }
    fs::rename(temp, &target).map_err(fail)?;
    sync(root)?;
    Ok(summary(id, receipt, receipt.metadata.captured_at))
}
pub fn export(root: &Path, id: &str) -> Result<Receipt> {
    verify(root, id)
}
pub fn chunk(root: &Path, id: &str, file: usize, offset: u64) -> Result<Vec<u8>> {
    let receipt = receipt(root, id)?;
    let file = receipt
        .files
        .get(file)
        .ok_or_else(|| fail("invalid checkpoint file index"))?;
    if offset > file.bytes {
        return Err(fail("invalid checkpoint offset"));
    }
    let target = location(root, id)?;
    let path = target.join(&file.path);
    if path.canonicalize().map_err(fail)? != path {
        return Err(fail("checkpoint artifact follows a symlink"));
    }
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path)
        .map_err(fail)?;
    input.seek(SeekFrom::Start(offset)).map_err(fail)?;
    let mut data = Vec::new();
    input
        .take((file.bytes - offset).min(CHUNK_BYTES as u64))
        .read_to_end(&mut data)
        .map_err(fail)?;
    Ok(data)
}
pub fn begin_import(root: &Path, receipt: &Receipt) -> Result<PathBuf> {
    validate_receipt(receipt)?;
    gc(
        root,
        receipt
            .bytes
            .saturating_add(serde_json::to_vec(receipt).map_err(fail)?.len() as u64),
    )?;
    let target = root.join("import-pending");
    match fs::DirBuilder::new().mode(0o700).create(&target) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if session::read(&target, Path::new("checkpoint.json"))?
                != serde_json::to_vec(receipt).map_err(fail)?
            {
                return Err(fail(
                    "a different incomplete transfer is preserved; inspect import-pending",
                ));
            }
            return Ok(target);
        }
        Err(error) => return Err(fail(error)),
    }
    session::put(
        &target,
        Path::new("checkpoint.json"),
        &serde_json::to_vec(receipt).map_err(fail)?,
    )?;
    sync(root)?;
    Ok(target)
}
pub fn finish_import(root: &Path, temp: &Path, receipt: &Receipt, id: &str) -> Result<Summary> {
    if temp != root.join("import-pending")
        || format!(
            "cp-{}",
            operations::hash(&serde_json::to_vec(receipt).map_err(fail)?)
        ) != id
    {
        return Err(fail("checkpoint import identity mismatch"));
    }
    publish(root, temp, receipt)
}
pub fn restore(root: &Path, id: &str, destination: &Path, excluded: &[PathBuf]) -> Result<Summary> {
    let receipt = verify(root, id)?;
    if !destination.is_absolute() {
        return Err(fail("restore destination must be absolute"));
    }
    if destination
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(fail("restore path cannot traverse parents"));
    }
    let name = destination
        .file_name()
        .ok_or_else(|| fail("restore destination needs a fresh directory name"))?;
    let parent = destination
        .parent()
        .ok_or_else(|| fail("restore destination parent missing"))?
        .canonicalize()
        .map_err(fail)?;
    let destination = parent.join(name);
    if excluded.iter().any(|p| destination.starts_with(p)) {
        return Err(fail("restore destination overlaps a protected home"));
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&destination)
        .map_err(|_| {
            fail("restore destination exists or cannot be created; no overwrite allowed")
        })?;
    sync(&parent)?;
    let target = location(root, id)?;
    workspace::prepare(&target, &destination, &receipt.workspace_digest)?;
    git(
        &destination,
        &[
            "fetch".into(),
            "--no-tags".into(),
            target.join("history.bundle").into_os_string(),
            "+refs/heads/*:refs/heads/*".into(),
            "+refs/tags/*:refs/tags/*".into(),
            "+refs/remotes/*:refs/remotes/*".into(),
        ],
    )?;
    git(&destination, &words(&["fsck", "--full", "--strict"]))?;
    sync_tree(&destination)?;
    sync(&parent)?;
    Ok(summary(id.into(), &receipt, receipt.metadata.captured_at))
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture {
        root: PathBuf,
        source: PathBuf,
        retained: PathBuf,
    }
    impl Fixture {
        fn new() -> std::result::Result<Self, Box<dyn std::error::Error>> {
            let root = std::env::temp_dir()
                .join(format!("airship-checkpoint-{}", operations::random_hex(8)?));
            fs::create_dir(&root)?;
            let root = root.canonicalize()?;
            let source = root.join("source");
            let retained = root.join("retained");
            fs::create_dir(&source)?;
            fs::create_dir(&retained)?;
            git(&source, &words(&["init", "--quiet"]))?;
            fs::write(source.join("tracked"), b"base\n")?;
            fs::write(source.join(".gitignore"), b"ignored\n")?;
            git(&source, &words(&["add", "."]))?;
            git(
                &source,
                &words(&[
                    "-c",
                    "user.name=Airship",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "commit",
                    "--quiet",
                    "-m",
                    "Initial work",
                ]),
            )?;
            Ok(Self {
                root,
                source,
                retained,
            })
        }
        fn metadata(&self, captured_at: u64) -> Metadata {
            Metadata {
                source: "source".into(),
                unit: "work".into(),
                unit_id: "unit-1".into(),
                launch_id: "launch-1".into(),
                session_id: Some("session-1".into()),
                runtime: "stub".into(),
                captured_at,
            }
        }
        fn capture(&self, at: u64) -> Result<Summary> {
            capture(&self.retained, &self.source, self.metadata(at), &[])
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
    #[test]
    #[ignore = "requires inherited containment through test-checkpoints"]
    fn retained_peer_restores_unpushed_history_and_index_with_source_offline()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        fs::write(fixture.source.join("unpushed"), b"unique commit\n")?;
        git(&fixture.source, &words(&["add", "unpushed"]))?;
        git(
            &fixture.source,
            &words(&[
                "-c",
                "user.name=Airship",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "Preserve local work",
            ]),
        )?;
        let head = git(&fixture.source, &words(&["rev-parse", "HEAD"]))?;
        fs::write(fixture.source.join("tracked"), b"staged\n")?;
        git(&fixture.source, &words(&["add", "tracked"]))?;
        fs::write(fixture.source.join("tracked"), b"unstaged\n")?;
        fs::write(fixture.source.join("untracked"), b"new work\n")?;
        fs::write(fixture.source.join("ignored"), b"excluded\n")?;
        fs::write(fixture.source.join(".env"), b"SYNTHETIC_TOKEN=private\n")?;
        let runtime_home = fixture.source.join("runtime-home");
        fs::create_dir(&runtime_home)?;
        fs::write(
            runtime_home.join("session.jsonl"),
            b"mutable synthetic session\n",
        )?;
        let saved = capture(
            &fixture.retained,
            &fixture.source,
            fixture.metadata(100),
            std::slice::from_ref(&runtime_home),
        )?;
        assert!(
            !location(&fixture.retained, &saved.id)?
                .join("files/.env")
                .exists()
        );
        assert!(
            !location(&fixture.retained, &saved.id)?
                .join("files/runtime-home")
                .exists()
        );
        fs::remove_dir_all(runtime_home)?;
        fs::remove_file(fixture.source.join(".env"))?;
        let expected = git(&fixture.source, &words(&["status", "--porcelain=v1", "-z"]))?;
        let receipt = export(&fixture.retained, &saved.id)?;
        let peer = fixture.root.join("peer");
        fs::create_dir(&peer)?;
        let incoming = begin_import(&peer, &receipt)?;
        for (i, file) in receipt.files.iter().enumerate() {
            let mut offset = 0;
            loop {
                let bytes = chunk(&fixture.retained, &saved.id, i, offset)?;
                transfer::receive(
                    &incoming,
                    &file.path,
                    &crate::transport::move_scope::Chunk {
                        offset,
                        total: file.bytes,
                        sha256: operations::hash(&bytes),
                        bytes: bytes.clone(),
                    },
                )?;
                offset += bytes.len() as u64;
                if offset == file.bytes {
                    break;
                }
            }
        }
        finish_import(&peer, &incoming, &receipt, &saved.id)?;
        fs::remove_dir_all(&fixture.source)?;
        fs::remove_dir_all(&fixture.retained)?;
        let destination = fixture.root.join("recovered");
        restore(&peer, &saved.id, &destination, &[])?;
        assert_eq!(git(&destination, &words(&["rev-parse", "HEAD"]))?, head);
        assert_eq!(
            git(&destination, &words(&["rev-list", "--count", "HEAD"]))?,
            b"2\n"
        );
        assert_eq!(
            git(&destination, &words(&["show", ":tracked"]))?,
            b"staged\n"
        );
        assert_eq!(fs::read(destination.join("tracked"))?, b"unstaged\n");
        assert_eq!(fs::read(destination.join("untracked"))?, b"new work\n");
        assert!(!destination.join("ignored").exists());
        assert_eq!(
            git(&destination, &words(&["status", "--porcelain=v1", "-z"]))?,
            expected
        );
        assert_eq!(list(&peer, 145)?[0].age_seconds, 45);
        assert_eq!(
            list(&peer, 145)?[0].metadata.session_id.as_deref(),
            Some("session-1")
        );
        Ok(())
    }
    #[test]
    #[ignore = "requires inherited containment through test-checkpoints"]
    fn resumed_chunk_copy_preserves_other_branch_history_and_rejects_corruption()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let original = String::from_utf8(git(&fixture.source, &words(&["rev-parse", "HEAD"]))?)?
            .trim()
            .to_owned();
        git(
            &fixture.source,
            &words(&["checkout", "--quiet", "-b", "saved-work"]),
        )?;
        fs::write(fixture.source.join("branch-work"), b"unpublished branch\n")?;
        git(&fixture.source, &words(&["add", "branch-work"]))?;
        git(
            &fixture.source,
            &words(&[
                "-c",
                "user.name=Airship",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "Save branch work",
            ]),
        )?;
        git(
            &fixture.source,
            &words(&["checkout", "--quiet", "--detach", &original]),
        )?;
        fs::write(fixture.source.join("large"), vec![42; CHUNK_BYTES * 3 + 7])?;
        let saved = fixture.capture(100)?;
        let receipt = export(&fixture.retained, &saved.id)?;
        let peer = fixture.root.join("peer");
        fs::create_dir(&peer)?;
        let incoming = begin_import(&peer, &receipt)?;
        for (i, file) in receipt.files.iter().enumerate() {
            let mut offset = 0;
            loop {
                let bytes = chunk(&fixture.retained, &saved.id, i, offset)?;
                assert!(bytes.len() <= CHUNK_BYTES);
                let block = crate::transport::move_scope::Chunk {
                    offset,
                    total: file.bytes,
                    sha256: operations::hash(&bytes),
                    bytes: bytes.clone(),
                };
                transfer::receive(&incoming, &file.path, &block)?;
                assert_eq!(begin_import(&peer, &receipt)?, incoming);
                transfer::receive(&incoming, &file.path, &block)?;
                offset += bytes.len() as u64;
                if offset == file.bytes {
                    break;
                }
            }
        }
        finish_import(&peer, &incoming, &receipt, &saved.id)?;
        let destination = fixture.root.join("restored");
        restore(&peer, &saved.id, &destination, &[])?;
        assert_eq!(
            git(&destination, &words(&["show", "saved-work:branch-work"]))?,
            b"unpublished branch\n"
        );
        assert_eq!(
            fs::read(destination.join("large"))?,
            vec![42; CHUNK_BYTES * 3 + 7]
        );
        fs::write(peer.join(&saved.id).join("history.bundle"), b"damaged")?;
        assert!(list(&peer, 100)?.len() == 1);
        assert!(restore(&peer, &saved.id, &fixture.root.join("corrupt"), &[]).is_err());
        Ok(())
    }
    #[test]
    #[ignore = "requires inherited containment through test-checkpoints"]
    fn corrupt_artifact_refuses_restore_and_gc_preserves_it()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let saved = fixture.capture(100)?;
        fs::write(
            fixture.retained.join(&saved.id).join("files/tracked"),
            b"damaged",
        )?;
        let destination = fixture.root.join("recovered");
        assert!(restore(&fixture.retained, &saved.id, &destination, &[]).is_err());
        assert!(!destination.exists());
        assert!(gc(&fixture.retained, RETAIN_BYTES).is_err());
        assert!(fixture.retained.join(saved.id).exists());
        Ok(())
    }
    #[test]
    #[ignore = "requires inherited containment through test-checkpoints"]
    fn restore_never_overwrites_existing_work_or_follows_destination_symlink()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let saved = fixture.capture(100)?;
        let destination = fixture.root.join("existing");
        fs::create_dir(&destination)?;
        fs::write(destination.join("work"), b"keep")?;
        assert!(restore(&fixture.retained, &saved.id, &destination, &[]).is_err());
        assert_eq!(fs::read(destination.join("work"))?, b"keep");
        let link = fixture.root.join("link");
        std::os::unix::fs::symlink(&destination, &link)?;
        assert!(restore(&fixture.retained, &saved.id, &link, &[]).is_err());
        assert!(
            restore(
                &fixture.retained,
                &saved.id,
                &fixture.root.join("../escape"),
                &[]
            )
            .is_err()
        );
        Ok(())
    }
    #[test]
    #[ignore = "requires inherited containment through test-checkpoints"]
    fn symlinks_and_tracked_protected_history_are_refused()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        std::os::unix::fs::symlink("../outside", fixture.source.join("link"))?;
        assert!(fixture.capture(100).is_err());
        fs::remove_file(fixture.source.join("link"))?;
        fs::write(fixture.source.join(".env"), b"SYNTHETIC_VALUE=fixture\n")?;
        git(&fixture.source, &words(&["add", ".env"]))?;
        assert!(fixture.capture(100).is_err());
        git(
            &fixture.source,
            &words(&[
                "-c",
                "user.name=Airship",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "Protected fixture",
            ]),
        )?;
        assert!(fixture.capture(100).is_err());
        assert!(list(&fixture.retained, 100)?.is_empty());
        Ok(())
    }
    #[test]
    #[ignore = "requires inherited containment through test-checkpoints"]
    fn malformed_receipts_and_path_traversal_cannot_publish()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let saved = fixture.capture(100)?;
        let mut receipt = export(&fixture.retained, &saved.id)?;
        receipt.files[0].path = "../outside".into();
        assert!(begin_import(&fixture.retained, &receipt).is_err());
        assert!(chunk(&fixture.retained, "../outside", 0, 0).is_err());
        assert!(chunk(&fixture.retained, &saved.id, usize::MAX, 0).is_err());
        fs::create_dir(fixture.retained.join(&saved.id).join("unexpected"))?;
        assert!(verify(&fixture.retained, &saved.id).is_err());
        Ok(())
    }
    #[test]
    #[ignore = "requires inherited containment through test-checkpoints"]
    fn retention_bounds_valid_artifacts_and_preserves_unknown_material()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let saved = fixture.capture(1)?;
        let unknown = fixture.retained.join("unrecognized");
        fs::create_dir(&unknown)?;
        fs::write(unknown.join("work"), b"keep")?;
        for at in 2..=33 {
            fixture.capture(at)?;
        }
        assert!(list(&fixture.retained, 100)?.len() < MAX_COUNT);
        assert!(!fixture.retained.join(saved.id).exists());
        assert_eq!(fs::read(unknown.join("work"))?, b"keep");
        Ok(())
    }
}

#[cfg(test)]
mod additional_tests {
    use super::*;
    #[test]
    fn checkpoint_bounds_reject_oversize_receipts_and_duplicate_artifacts()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let metadata = Metadata {
            source: "source".into(),
            unit: "work".into(),
            unit_id: "unit-1".into(),
            launch_id: "launch-1".into(),
            session_id: None,
            runtime: "stub".into(),
            captured_at: 1,
        };
        let file = Artifact {
            path: "workspace.json".into(),
            bytes: 1,
            sha256: operations::hash(b"x"),
        };
        let mut receipt = Receipt {
            version: 1,
            metadata,
            files: vec![file.clone(), file],
            bytes: 2,
            workspace_digest: operations::hash(b"x"),
        };
        assert!(validate_receipt(&receipt).is_err());
        receipt.files.pop();
        receipt.files[0].bytes = MAX_BYTES;
        receipt.bytes = MAX_BYTES;
        assert!(validate_receipt(&receipt).is_err());
        receipt.files[0].bytes = MAX_BYTES + 1;
        receipt.bytes = MAX_BYTES + 1;
        assert!(validate_receipt(&receipt).is_err());
        receipt.files[0].bytes = 1;
        receipt.bytes = 1;
        receipt.metadata.unit = "x".repeat(4097);
        assert!(validate_receipt(&receipt).is_err());
        Ok(())
    }
}
