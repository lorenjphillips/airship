use super::{AdapterError, ReadAdapter};
use crate::host::process::{NativeProcessInspector, ProcessInspector};
use crate::paths::FileLock;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, AdapterError>;

fn error(message: &str) -> AdapterError {
    AdapterError {
        code: "preflight_failed".into(),
        message: format!("Destination runtime trust cannot be prepared: {message}"),
    }
}

fn owner_uid() -> Result<u32> {
    NativeProcessInspector
        .inspect(std::process::id())
        .map(|process| process.identity.uid)
        .map_err(|_| error("configuration owner identity unavailable"))
}

fn config(adapter: ReadAdapter, env: &BTreeMap<String, String>) -> PathBuf {
    match adapter {
        ReadAdapter::Claude => env
            .get("CLAUDE_CONFIG_DIR")
            .map(|path| Path::new(path).join(".claude.json"))
            .unwrap_or_else(|| {
                Path::new(env.get("HOME").map(String::as_str).unwrap_or("")).join(".claude.json")
            }),
        ReadAdapter::Codex => adapter.config_home(env).join("config.toml"),
    }
}

fn parent(path: &Path) -> Result<&Path> {
    let parent = path
        .parent()
        .filter(|parent| parent.is_absolute())
        .ok_or_else(|| error("runtime configuration path is not absolute"))?;
    let metadata = fs::symlink_metadata(parent)
        .map_err(|_| error("runtime configuration directory is unavailable"))?;
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || parent.canonicalize().ok().as_deref() != Some(parent)
    {
        return Err(error(
            "runtime configuration directory is not a real directory",
        ));
    }
    Ok(parent)
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    parent(path)?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(error("runtime configuration is unreadable")),
    };
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.nlink() != 1
        || metadata.len() > 8 * 1024 * 1024
        || metadata.uid() != owner_uid()?
    {
        return Err(error(
            "runtime configuration file ownership or type is unsafe",
        ));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| error("runtime configuration is unreadable"))?;
    let opened = file
        .metadata()
        .map_err(|_| error("runtime configuration identity is unavailable"))?;
    if opened.dev() != metadata.dev() || opened.ino() != metadata.ino() {
        return Err(error("runtime configuration changed while opening"));
    }
    let mut bytes = Vec::new();
    file.take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| error("runtime configuration read failed"))?;
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(error("runtime configuration exceeds the safe size bound"));
    }
    Ok(Some(bytes))
}

fn document(bytes: &Option<Vec<u8>>) -> Result<Value> {
    let value = match bytes {
        Some(bytes) => serde_json::from_slice(bytes)
            .map_err(|_| error("runtime configuration is not valid JSON"))?,
        None => json!({}),
    };
    if !value.is_object()
        || value
            .get("projects")
            .is_some_and(|value| !value.is_object())
    {
        return Err(error(
            "runtime project configuration has an unsupported shape",
        ));
    }
    Ok(value)
}

fn writable(path: &Path) -> Result<()> {
    let directory = parent(path)?;
    let metadata = fs::metadata(directory)
        .map_err(|_| error("runtime configuration directory is unreadable"))?;
    if metadata.uid() != owner_uid()? {
        return Err(error(
            "runtime configuration directory belongs to another user",
        ));
    }
    let mode = metadata.mode();
    if mode & 0o200 == 0 || mode & 0o022 != 0 {
        return Err(error(
            "runtime configuration directory is not privately writable",
        ));
    }
    if let Ok(metadata) = fs::symlink_metadata(path)
        && (metadata.mode() & 0o200 == 0 || metadata.mode() & 0o022 != 0)
    {
        return Err(error(
            "runtime configuration file is not privately writable",
        ));
    }
    Ok(())
}

fn codex_trusted(bytes: &Option<Vec<u8>>, cwd: &Path) -> bool {
    let Some(text) = bytes
        .as_ref()
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
    else {
        return false;
    };
    let mut selected = false;
    let mut trusted = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            selected = line
                .strip_prefix("[projects.")
                .and_then(|line| line.strip_suffix(']'))
                .and_then(|key| {
                    serde_json::from_str::<String>(key).ok().or_else(|| {
                        key.strip_prefix('\'')
                            .and_then(|key| key.strip_suffix('\''))
                            .map(String::from)
                    })
                })
                .is_some_and(|key| Path::new(&key) == cwd);
        } else if selected
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "trust_level"
        {
            trusted = matches!(value.trim(), "\"trusted\"" | "'trusted'");
        }
    }
    trusted
}

pub fn probe(
    adapter: ReadAdapter,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    created: bool,
) -> Result<()> {
    if !cwd.is_absolute() {
        return Err(error("destination directory is not absolute"));
    }
    if matches!(adapter, ReadAdapter::Codex) && created {
        return Ok(());
    }
    let path = config(adapter, env);
    let bytes = read(&path)?;
    match adapter {
        ReadAdapter::Codex if codex_trusted(&bytes, cwd) => Ok(()),
        ReadAdapter::Codex => Err(error(
            "the pre-existing destination lacks exact native trust",
        )),
        ReadAdapter::Claude => {
            let value = document(&bytes)?;
            let key = cwd
                .to_str()
                .ok_or_else(|| error("destination path is not UTF-8"))?;
            if value["projects"][key]["hasTrustDialogAccepted"] == true {
                return Ok(());
            }
            if !created {
                return Err(error(
                    "pre-existing destination folder is not trusted; choose a new folder or trust it in the runtime first",
                ));
            }
            if value["projects"]
                .get(key)
                .is_some_and(|project| !project.is_object())
            {
                return Err(error(
                    "destination project configuration has an unsupported shape",
                ));
            }
            writable(&path)
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    config: PathBuf,
    previous: Option<Value>,
    project_created: bool,
    projects_created: bool,
    device: u64,
    inode: u64,
}

fn lock(path: &Path) -> Result<FileLock> {
    writable(path)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(parent(path)?.join(".airship-folder-trust.lock"))
        .map_err(|_| error("runtime configuration lock is unavailable"))?;
    let metadata = lock
        .metadata()
        .map_err(|_| error("runtime configuration lock identity is unavailable"))?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != owner_uid()?
        || metadata.mode() & 0o077 != 0
    {
        return Err(error("runtime configuration lock ownership is unsafe"));
    }
    FileLock::try_lock(lock).map_err(|_| error("runtime configuration writer is busy"))
}

fn mark(journal: &Path, index: usize, suffix: &str) -> Result<()> {
    crate::moves::session::put(
        journal,
        Path::new(&format!("runtime-trust-{index}.{suffix}")),
        b"1",
    )?;
    Ok(())
}

fn marked(journal: &Path, index: usize, suffix: &str) -> bool {
    journal
        .join(format!("runtime-trust-{index}.{suffix}"))
        .exists()
}

fn close(journal: &Path, reason: &str) -> Result<()> {
    if !closure_present(&journal.join(reason))? {
        crate::moves::session::put(journal, Path::new(reason), b"1")?;
    }
    Ok(())
}

fn closure_present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(error("trust closure evidence is unavailable")),
    }
}

fn require_open(journal: &Path) -> Result<()> {
    if closure_present(&journal.join("runtime-trust.refused"))? {
        return Err(error(
            "destination trust was revoked after preparation; import is closed; abort must finish",
        ));
    }
    let mut closed = closure_present(&journal.join("runtime-trust.closed"))?;
    for index in 0..4 {
        closed |= closure_present(&journal.join(format!("runtime-trust-{index}.removed")))?;
    }
    if closed {
        return Err(error(
            "trust preparation is closed for this import; abort must finish",
        ));
    }
    Ok(())
}

fn prior(value: &Value, key: &str) -> Option<Value> {
    value["projects"][key]
        .get("hasTrustDialogAccepted")
        .cloned()
}

fn recover(journal: &Path) -> Result<Option<(usize, Entry)>> {
    for index in 0..4 {
        let name = format!("runtime-trust-{index}.json");
        if !journal.join(&name).exists() {
            continue;
        }
        if marked(journal, index, "unpublished") || marked(journal, index, "removed") {
            continue;
        }
        let entry: Entry =
            serde_json::from_slice(&crate::moves::session::read(journal, Path::new(&name))?)
                .map_err(|_| error("trust creation journal is invalid"))?;
        if !marked(journal, index, "applied") {
            document(&read(&entry.config)?)?;
            let identity = fs::symlink_metadata(&entry.config)
                .ok()
                .is_some_and(|metadata| {
                    metadata.dev() == entry.device && metadata.ino() == entry.inode
                });
            if identity {
                mark(journal, index, "applied")?;
            } else {
                return Err(error(
                    "trust write outcome is unknown; retained creation journal requires inspection",
                ));
            }
        }
        return Ok(Some((index, entry)));
    }
    Ok(None)
}

fn publish(
    path: &Path,
    before: &Option<Vec<u8>>,
    value: &Value,
    mut intent: impl FnMut(&fs::Metadata) -> Result<()>,
    mut before_publish: impl FnMut() -> Result<()>,
) -> Result<bool> {
    let directory = parent(path)?;
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|_| error("runtime configuration encoding failed"))?;
    let temporary = directory.join(format!(
        ".airship-trust-{}",
        crate::operations::random_hex(12)
            .map_err(|_| error("configuration temporary identity unavailable"))?
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(&temporary)
            .map_err(|_| error("runtime configuration temporary file cannot be created"))?;
        if let Ok(metadata) = fs::metadata(path) {
            file.set_permissions(fs::Permissions::from_mode(metadata.mode() & 0o777))
                .map_err(|_| error("runtime configuration permissions cannot be preserved"))?;
        }
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| error("runtime configuration temporary write failed"))?;
        intent(
            &file
                .metadata()
                .map_err(|_| error("temporary configuration identity unavailable"))?,
        )?;
        before_publish()?;
        if &read(path)? != before {
            return Ok(false);
        }
        fs::rename(&temporary, path)
            .map_err(|_| error("runtime configuration atomic replacement failed"))?;
        File::open(directory)
            .and_then(|file| file.sync_all())
            .map_err(|_| error("runtime configuration directory sync failed"))?;
        Ok(true)
    })();
    let _ = fs::remove_file(&temporary);
    result
}

pub fn prepare(
    adapter: ReadAdapter,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    created: bool,
    journal: &Path,
) -> Result<Vec<Value>> {
    prepare_with(adapter, env, cwd, created, journal, || Ok(()))
}

fn prepare_with(
    adapter: ReadAdapter,
    env: &BTreeMap<String, String>,
    cwd: &Path,
    created: bool,
    journal: &Path,
    mut before_publish: impl FnMut() -> Result<()>,
) -> Result<Vec<Value>> {
    let _journal = lock(&journal.join("runtime-trust"))?;
    require_open(journal)?;
    probe(adapter, env, cwd, created)?;
    if !created {
        return Ok(Vec::new());
    }
    if !crate::moves::landing::created(cwd, journal)? {
        return Err(error("destination was not created by this import"));
    }
    if matches!(adapter, ReadAdapter::Codex) {
        return Ok(Vec::new());
    }
    let path = config(adapter, env);
    let key = cwd
        .to_str()
        .ok_or_else(|| error("destination path is not UTF-8"))?;
    let pending = (0..4).any(|index| journal.join(format!("runtime-trust-{index}.json")).exists());
    if !pending && prior(&document(&read(&path)?)?, key) == Some(json!(true)) {
        return Ok(Vec::new());
    }
    let _lock = lock(&path)?;
    if let Some((_, entry)) = recover(journal)? {
        if entry.path != cwd || entry.config != path {
            return Err(error("trust creation journal differs from destination"));
        }
        if prior(&document(&read(&path)?)?, key) != Some(json!(true)) {
            close(journal, "runtime-trust.refused")?;
            return Err(error("destination trust was revoked after preparation"));
        }
        return Ok(vec![
            json!({"kind":"trust","path":cwd,"previous":entry.previous}),
        ]);
    }
    for index in 0..4 {
        if journal.join(format!("runtime-trust-{index}.json")).exists() {
            continue;
        }
        let before = read(&path)?;
        let mut value = document(&before)?;
        let previous = prior(&value, key);
        if previous == Some(json!(true)) {
            return Ok(Vec::new());
        }
        if previous
            .as_ref()
            .is_some_and(|value| !value.is_boolean() && !value.is_null())
        {
            return Err(error("existing trust flag has an unsupported shape"));
        }
        let project_created = value["projects"].get(key).is_none();
        let projects_created = value.get("projects").is_none();
        if projects_created {
            value["projects"] = json!({});
        }
        if project_created {
            value["projects"][key] = json!({});
        }
        if !value["projects"][key].is_object() {
            return Err(error("destination project configuration changed"));
        }
        value["projects"][key]["hasTrustDialogAccepted"] = json!(true);
        let applied = publish(
            &path,
            &before,
            &value,
            |metadata| {
                let entry = Entry {
                    path: cwd.into(),
                    config: path.clone(),
                    previous: previous.clone(),
                    project_created,
                    projects_created,
                    device: metadata.dev(),
                    inode: metadata.ino(),
                };
                crate::moves::session::put(
                    journal,
                    Path::new(&format!("runtime-trust-{index}.json")),
                    &serde_json::to_vec(&entry)
                        .map_err(|_| error("trust journal encoding failed"))?,
                )?;
                Ok(())
            },
            &mut before_publish,
        )?;
        if applied {
            mark(journal, index, "applied")?;
            return Ok(vec![json!({"kind":"trust","path":cwd,"previous":previous})]);
        }
        mark(journal, index, "unpublished")?;
    }
    Err(error(
        "runtime configuration changed repeatedly; source remains running",
    ))
}

pub fn cleanup(journal: &Path) -> Result<()> {
    let _journal = lock(&journal.join("runtime-trust"))?;
    close(journal, "runtime-trust.closed")?;
    let Some((index, entry)) = recover(journal)? else {
        return Ok(());
    };
    if closure_present(&journal.join("runtime-trust.refused"))? {
        return mark(journal, index, "removed");
    }
    let _lock = lock(&entry.config)?;
    for attempt in 0..4 {
        let removal = format!("runtime-trust-{index}-remove-{attempt}.json");
        let skipped = format!("remove-{attempt}-skipped");
        if marked(journal, index, &skipped) {
            continue;
        }
        if journal.join(&removal).exists() {
            let expected: (u64, u64) =
                serde_json::from_slice(&crate::moves::session::read(journal, Path::new(&removal))?)
                    .map_err(|_| error("trust removal journal is invalid"))?;
            let current = document(&read(&entry.config)?)?;
            let key = entry
                .path
                .to_str()
                .ok_or_else(|| error("destination path is not UTF-8"))?;
            if prior(&current, key) != Some(json!(true)) {
                return mark(journal, index, "removed");
            }
            let metadata = fs::symlink_metadata(&entry.config)
                .map_err(|_| error("trust removal file identity unavailable"))?;
            if (metadata.dev(), metadata.ino()) != expected {
                return Err(error(
                    "trust removal outcome is unknown; later trust is preserved",
                ));
            }
            mark(journal, index, &skipped)?;
            continue;
        }
        let before = read(&entry.config)?;
        let mut value = document(&before)?;
        let key = entry
            .path
            .to_str()
            .ok_or_else(|| error("destination path is not UTF-8"))?;
        if prior(&value, key) != Some(json!(true)) {
            return mark(journal, index, "removed");
        }
        let project = value["projects"][key]
            .as_object_mut()
            .ok_or_else(|| error("destination project configuration changed"))?;
        match &entry.previous {
            Some(previous) => {
                project.insert("hasTrustDialogAccepted".into(), previous.clone());
            }
            None => {
                project.remove("hasTrustDialogAccepted");
            }
        }
        if entry.project_created
            && project.is_empty()
            && let Some(projects) = value["projects"].as_object_mut()
        {
            projects.remove(key);
        }
        if entry.projects_created
            && value["projects"]
                .as_object()
                .is_some_and(|projects| projects.is_empty())
            && let Some(root) = value.as_object_mut()
        {
            root.remove("projects");
        }
        let metadata = fs::symlink_metadata(&entry.config)
            .map_err(|_| error("trust removal file identity unavailable"))?;
        let identity = (metadata.dev(), metadata.ino());
        if publish(
            &entry.config,
            &before,
            &value,
            |_| {
                crate::moves::session::put(
                    journal,
                    Path::new(&removal),
                    &serde_json::to_vec(&identity)
                        .map_err(|_| error("trust removal journal encoding failed"))?,
                )?;
                Ok(())
            },
            || Ok(()),
        )? {
            return mark(journal, index, "removed");
        }
        mark(journal, index, &skipped)?;
    }
    Err(error(
        "runtime configuration changed repeatedly during cleanup",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

    fn retry_busy<T>(mut effect: impl FnMut() -> Result<T>) -> Result<T> {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(250);
        loop {
            match effect() {
                Err(failure)
                    if failure
                        .message
                        .ends_with("runtime configuration writer is busy")
                        && std::time::Instant::now() < until =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                result => return result,
            }
        }
    }

    fn prepare(
        adapter: ReadAdapter,
        env: &BTreeMap<String, String>,
        cwd: &Path,
        created: bool,
        journal: &Path,
    ) -> Result<Vec<Value>> {
        retry_busy(|| super::prepare(adapter, env, cwd, created, journal))
    }

    fn cleanup(journal: &Path) -> Result<()> {
        retry_busy(|| super::cleanup(journal))
    }

    struct Temporary(PathBuf);
    impl Temporary {
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Temporary {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    type Fixture = (
        Temporary,
        BTreeMap<String, String>,
        PathBuf,
        PathBuf,
        PathBuf,
    );

    fn fixture() -> TestResult<Fixture> {
        let root = Temporary(
            std::env::temp_dir()
                .canonicalize()?
                .join(format!("move-trust-{}", crate::operations::random_hex(8)?)),
        );
        fs::create_dir(&root.0)?;
        let home = root.path().canonicalize()?;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
        let journal = home.join("journal");
        fs::create_dir(&journal)?;
        let workspace = home.join("destination");
        crate::moves::landing::prepare_path(&workspace, &journal)?;
        let config = home.join(".claude.json");
        Ok((
            root,
            BTreeMap::from([("HOME".into(), home.display().to_string())]),
            workspace,
            journal,
            config,
        ))
    }

    fn write(path: &Path, value: &Value) -> TestResult {
        fs::write(path, serde_json::to_vec(value)?)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(())
    }

    #[test]
    fn created_exact_path_preserves_fields_and_cleanup_restores_only_its_flag() -> TestResult {
        let (_root, env, workspace, journal, config) = fixture()?;
        let key = workspace.to_str().ok_or("non-UTF8 fixture path")?;
        let original = json!({"setting":"retained","projects":{"/unrelated":{"hasTrustDialogAccepted":true,"setting":12},key:{"hasTrustDialogAccepted":false,"setting":"kept"}}});
        write(&config, &original)?;
        let entries = prepare(ReadAdapter::Claude, &env, &workspace, true, &journal)?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["kind"], "trust");
        assert_eq!(entries[0]["path"], json!(workspace));
        let mut current = document(&read(&config)?)?;
        assert_eq!(current["projects"][key]["hasTrustDialogAccepted"], true);
        current["later"] = json!(42);
        write(&config, &current)?;
        cleanup(&journal)?;
        let mut expected = original;
        expected["later"] = json!(42);
        assert_eq!(document(&read(&config)?)?, expected);
        cleanup(&journal)?;
        assert_eq!(document(&read(&config)?)?, expected);
        Ok(())
    }

    #[test]
    fn prior_trust_is_never_owned_or_removed() -> TestResult {
        let (_root, env, workspace, journal, config) = fixture()?;
        let original = json!({"projects":{workspace.to_str().ok_or("non-UTF8 fixture path")?:{"hasTrustDialogAccepted":true}}});
        write(&config, &original)?;
        assert!(prepare(ReadAdapter::Claude, &env, &workspace, true, &journal)?.is_empty());
        cleanup(&journal)?;
        assert_eq!(document(&read(&config)?)?, original);
        Ok(())
    }

    #[test]
    fn preexisting_folder_and_parent_trust_do_not_authorize_addition() -> TestResult {
        let (_root, env, workspace, journal, config) = fixture()?;
        let original = json!({"projects":{workspace.parent().ok_or("fixture parent missing")?.to_str().ok_or("non-UTF8 fixture path")?:{"hasTrustDialogAccepted":true}}});
        write(&config, &original)?;
        assert!(prepare(ReadAdapter::Claude, &env, &workspace, false, &journal).is_err());
        assert_eq!(document(&read(&config)?)?, original);
        let adopted = workspace
            .parent()
            .ok_or("fixture parent missing")?
            .join("adopted");
        fs::create_dir(&adopted)?;
        let other = workspace
            .parent()
            .ok_or("fixture parent missing")?
            .join("other-journal");
        fs::create_dir(&other)?;
        crate::moves::landing::prepare_path(&adopted, &other)?;
        assert!(!crate::moves::landing::created(&adopted, &other)?);
        assert!(prepare(ReadAdapter::Claude, &env, &adopted, true, &other).is_err());
        Ok(())
    }

    #[test]
    fn unwritable_or_linked_config_fails_without_journal_or_change() -> TestResult {
        let (_root, env, workspace, journal, config) = fixture()?;
        write(&config, &json!({"keep":true}))?;
        fs::set_permissions(&config, fs::Permissions::from_mode(0o400))?;
        assert!(probe(ReadAdapter::Claude, &env, &workspace, true).is_err());
        assert!(prepare(ReadAdapter::Claude, &env, &workspace, true, &journal).is_err());
        assert!(!journal.join("runtime-trust-0.json").exists());
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600))?;
        let target = config.with_extension("target");
        fs::rename(&config, &target)?;
        std::os::unix::fs::symlink(&target, &config)?;
        assert!(probe(ReadAdapter::Claude, &env, &workspace, true).is_err());
        assert_eq!(document(&read(&target)?)?, json!({"keep":true}));
        Ok(())
    }

    #[test]
    fn concurrent_writer_is_preserved_and_concurrent_trust_is_not_claimed() -> TestResult {
        for concurrent_trust in [false, true] {
            let (_root, env, workspace, journal, config) = fixture()?;
            let key = workspace.to_str().ok_or("non-UTF8 fixture path")?;
            write(&config, &json!({"initial":true}))?;
            let mut injected = false;
            let entries = prepare_with(
                ReadAdapter::Claude,
                &env,
                &workspace,
                true,
                &journal,
                || {
                    if !injected {
                        injected = true;
                        let mut value = json!({"initial":true,"concurrent":true});
                        if concurrent_trust {
                            value["projects"] = json!({key:{"hasTrustDialogAccepted":true}});
                        }
                        write(&config, &value)
                            .map_err(|_| error("injected concurrent write failed"))?;
                    }
                    Ok(())
                },
            )?;
            assert_eq!(entries.len(), usize::from(!concurrent_trust));
            assert!(marked(&journal, 0, "unpublished"));
            assert_eq!(marked(&journal, 1, "applied"), !concurrent_trust);
            let current = document(&read(&config)?)?;
            assert_eq!(current["concurrent"], true);
            assert_eq!(current["projects"][key]["hasTrustDialogAccepted"], true);
            cleanup(&journal)?;
            let current = document(&read(&config)?)?;
            assert_eq!(current["concurrent"], true);
            assert_eq!(
                current["projects"][key]["hasTrustDialogAccepted"] == true,
                concurrent_trust
            );
        }
        Ok(())
    }

    #[test]
    fn restart_recovers_published_inode_and_cleanup_ownership() -> TestResult {
        let (_root, env, workspace, journal, config) = fixture()?;
        prepare(ReadAdapter::Claude, &env, &workspace, true, &journal)?;
        fs::remove_file(journal.join("runtime-trust-0.applied"))?;
        assert_eq!(
            prepare(ReadAdapter::Claude, &env, &workspace, true, &journal)?.len(),
            1
        );
        cleanup(&journal)?;
        assert_eq!(document(&read(&config)?)?, json!({}));
        Ok(())
    }

    #[test]
    fn unpublished_intent_without_receipt_remains_unknown() -> TestResult {
        let (_root, env, workspace, journal, config) = fixture()?;
        assert!(
            prepare_with(
                ReadAdapter::Claude,
                &env,
                &workspace,
                true,
                &journal,
                || Err(error("injected write failure"))
            )
            .is_err()
        );
        let intent = fs::read(journal.join("runtime-trust-0.json"))?;
        for attempt in 0..2 {
            let Err(failure) = prepare(ReadAdapter::Claude, &env, &workspace, true, &journal)
            else {
                return Err("an intent alone cannot establish non-publication".into());
            };
            assert_eq!(failure.code, "preflight_failed");
            assert!(failure.message.contains(if attempt == 0 {
                "trust write outcome is unknown"
            } else {
                "closed"
            }));
            assert!(cleanup(&journal).is_err());
            assert_eq!(fs::read(journal.join("runtime-trust-0.json"))?, intent);
            assert!(!marked(&journal, 0, "skipped"));
            assert!(!marked(&journal, 0, "applied"));
            assert!(!journal.join("runtime-trust-1.json").exists());
        }
        assert!(!config.exists());
        Ok(())
    }

    fn revoked_publication(replacement: bool) -> TestResult {
        for (completion, skipped) in [(false, false), (true, false), (false, true)] {
            for previous in [Some(json!(false)), Some(Value::Null), None] {
                let (_root, env, workspace, journal, config) = fixture()?;
                let key = workspace.to_str().ok_or("non-UTF8 fixture path")?;
                let mut original = json!({"setting":"retained","projects":{"/unrelated":{"hasTrustDialogAccepted":true},key:{"setting":"kept"}}});
                if let Some(previous) = previous {
                    original["projects"][key]["hasTrustDialogAccepted"] = previous;
                }
                write(&config, &original)?;
                let entries = prepare(ReadAdapter::Claude, &env, &workspace, true, &journal)?;
                assert_eq!(entries.len(), 1);
                assert_eq!(
                    document(&read(&config)?)?["projects"][key]["hasTrustDialogAccepted"],
                    true
                );
                let intent = fs::read(journal.join("runtime-trust-0.json"))?;
                let entry: Entry = serde_json::from_slice(&intent)?;
                if !completion {
                    fs::remove_file(journal.join("runtime-trust-0.applied"))?;
                }
                if skipped {
                    mark(&journal, 0, "skipped")?;
                }
                let mut revoked = original;
                revoked["later"] = json!("revoked");
                if replacement {
                    let temporary = config.with_extension("replacement");
                    write(&temporary, &revoked)?;
                    fs::rename(temporary, &config)?;
                } else {
                    write(&config, &revoked)?;
                }
                let metadata = fs::metadata(&config)?;
                assert_eq!(
                    (metadata.dev(), metadata.ino()) == (entry.device, entry.inode),
                    !replacement
                );
                let bytes = fs::read(&config)?;
                let reason = if replacement && !completion {
                    "trust write outcome is unknown"
                } else {
                    "destination trust was revoked after preparation"
                };
                for _ in 0..2 {
                    let Err(failure) =
                        prepare(ReadAdapter::Claude, &env, &workspace, true, &journal)
                    else {
                        return Err("recovery must not republish revoked trust".into());
                    };
                    assert_eq!(failure.code, "preflight_failed");
                    assert!(failure.message.contains(reason), "{}", failure.message);
                    assert_eq!(fs::read(&config)?, bytes);
                    assert_eq!(fs::read(journal.join("runtime-trust-0.json"))?, intent);
                    assert_eq!(marked(&journal, 0, "skipped"), skipped);
                    assert!(!marked(&journal, 0, "unpublished"));
                    assert!(!journal.join("runtime-trust-1.json").exists());
                    assert_eq!(marked(&journal, 0, "applied"), completion || !replacement);
                }
                assert_eq!(cleanup(&journal).is_ok(), completion || !replacement);
                assert_eq!(fs::read(&config)?, bytes);
                for _ in 0..2 {
                    assert!(
                        prepare(ReadAdapter::Claude, &env, &workspace, true, &journal).is_err(),
                        "cleanup must not reopen a revoked import"
                    );
                    assert_eq!(fs::read(&config)?, bytes);
                    assert!(!journal.join("runtime-trust-1.json").exists());
                    assert_eq!(cleanup(&journal).is_ok(), completion || !replacement);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn interrupted_publication_preserves_in_place_revocation() -> TestResult {
        revoked_publication(false)
    }

    #[test]
    fn interrupted_publication_preserves_atomic_replacement_revocation() -> TestResult {
        revoked_publication(true)
    }

    #[test]
    fn interrupted_cleanup_preserves_later_independent_trust() -> TestResult {
        let (_root, env, workspace, journal, config) = fixture()?;
        prepare(ReadAdapter::Claude, &env, &workspace, true, &journal)?;
        cleanup(&journal)?;
        fs::remove_file(journal.join("runtime-trust-0.removed"))?;
        let current = json!({"projects":{workspace.to_str().ok_or("non-UTF8 fixture path")?:{"hasTrustDialogAccepted":true,"new":true}}});
        let temporary = config.with_extension("new");
        write(&temporary, &current)?;
        fs::rename(temporary, &config)?;
        assert!(cleanup(&journal).is_err());
        assert_eq!(document(&read(&config)?)?, current);
        Ok(())
    }

    #[test]
    fn removed_import_never_reopens_even_with_legacy_marker_or_later_trust() -> TestResult {
        for legacy in [false, true] {
            for later in [false, true] {
                let (_root, env, workspace, journal, config) = fixture()?;
                prepare(ReadAdapter::Claude, &env, &workspace, true, &journal)?;
                cleanup(&journal)?;
                if legacy {
                    fs::remove_file(journal.join("runtime-trust.closed"))?;
                }
                let value = json!({"later":"kept","projects":{workspace.to_str().ok_or("workspace encoding")?:{"hasTrustDialogAccepted":later}}});
                write(&config, &value)?;
                for _ in 0..2 {
                    let failure = prepare(ReadAdapter::Claude, &env, &workspace, true, &journal)
                        .err()
                        .ok_or("removed import reopened")?;
                    assert!(failure.message.contains("closed"));
                    cleanup(&journal)?;
                    assert_eq!(document(&read(&config)?)?, value);
                    assert!(!journal.join("runtime-trust-1.json").exists());
                }
            }
        }
        Ok(())
    }

    #[test]
    fn cleanup_before_publication_closes_both_adapter_preparations() -> TestResult {
        for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
            let (_root, env, workspace, journal, config) = fixture()?;
            cleanup(&journal)?;
            for _ in 0..2 {
                let failure = prepare(adapter, &env, &workspace, true, &journal)
                    .err()
                    .ok_or("closed import prepared")?;
                assert!(failure.message.contains("closed"));
                cleanup(&journal)?;
                assert!(!config.exists());
                assert!(!journal.join("runtime-trust-0.json").exists());
            }
        }
        Ok(())
    }

    #[test]
    fn interrupted_closure_marker_refuses_preparation_and_allows_cleanup() -> TestResult {
        for marker in ["runtime-trust.closed", "runtime-trust.refused"] {
            let (_root, env, workspace, journal, config) = fixture()?;
            prepare(ReadAdapter::Claude, &env, &workspace, true, &journal)?;
            fs::write(journal.join(marker), b"")?;
            let before = fs::read(&config)?;
            assert!(prepare(ReadAdapter::Claude, &env, &workspace, true, &journal).is_err());
            assert_eq!(fs::read(&config)?, before);
            cleanup(&journal)?;
            cleanup(&journal)?;
            assert!(marked(&journal, 0, "removed"));
            assert!(prepare(ReadAdapter::Claude, &env, &workspace, true, &journal).is_err());
        }
        Ok(())
    }

    #[test]
    fn revocation_closes_import_before_cleanup_even_if_later_restored() -> TestResult {
        let (_root, env, workspace, journal, config) = fixture()?;
        prepare(ReadAdapter::Claude, &env, &workspace, true, &journal)?;
        let key = workspace.to_str().ok_or("workspace encoding")?;
        let value = json!({"projects":{key:{"hasTrustDialogAccepted":false}}});
        write(&config, &value)?;
        assert!(prepare(ReadAdapter::Claude, &env, &workspace, true, &journal).is_err());
        let value = json!({"projects":{key:{"hasTrustDialogAccepted":true,"later":"kept"}}});
        write(&config, &value)?;
        let failure = prepare(ReadAdapter::Claude, &env, &workspace, true, &journal)
            .err()
            .ok_or("refused import reopened")?;
        assert!(failure.message.contains("closed"));
        cleanup(&journal)?;
        assert_eq!(document(&read(&config)?)?, value);
        Ok(())
    }

    #[test]
    fn changed_folder_identity_refuses_preparation() -> TestResult {
        let (_root, env, workspace, journal, config) = fixture()?;
        fs::rename(&workspace, workspace.with_extension("old"))?;
        fs::create_dir(&workspace)?;
        assert!(prepare(ReadAdapter::Claude, &env, &workspace, true, &journal).is_err());
        assert!(!config.exists());
        Ok(())
    }

    #[test]
    fn dialog_preparation_is_import_only_and_never_writes_config() -> TestResult {
        let (_root, env, workspace, journal, config) = fixture()?;
        assert!(prepare(ReadAdapter::Codex, &env, &workspace, true, &journal)?.is_empty());
        assert!(!config.exists());
        assert!(probe(ReadAdapter::Codex, &env, &workspace, false).is_err());
        probe(ReadAdapter::Codex, &env, &workspace, true)?;
        let home = Path::new(&env["HOME"]).join(".codex");
        fs::create_dir(&home)?;
        fs::write(
            home.join("config.toml"),
            format!(
                "[projects.{}]\ntrust_level = \"trusted\"\n",
                serde_json::to_string(workspace.to_str().ok_or("non-UTF8 fixture path")?)?
            ),
        )?;
        probe(ReadAdapter::Codex, &env, &workspace, false)?;
        Ok(())
    }
}
