use super::{Check, Record, check, selector};
use crate::{
    operations::random_hex,
    paths::Paths,
    storage::{self, Error, Result},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::Path,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    format: u32,
    home_identity: String,
    phase: String,
    generation: String,
    epoch: u64,
    previous: Option<selector::Selector>,
    manifest: Vec<Record>,
    maintenance: Value,
    artifacts: Vec<String>,
}

fn journal(home: &Path, uid: u32) -> Result<Option<Journal>> {
    match fs::symlink_metadata(home.join("migration")) {
        Ok(metadata)
            if !metadata.is_dir()
                || metadata.file_type().is_symlink()
                || metadata.uid() != uid
                || metadata.mode() & 0o077 != 0 =>
        {
            return Err(Error::MigrationRequired);
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let saved = selector::read(home, "migration/journal.json", uid)?;
    let Some(saved) = saved else {
        return Ok(None);
    };
    let journal: Journal = serde_json::from_slice(&saved)?;
    if journal.format != 1
        || journal.home_identity != selector::home_identity(home)?
        || journal.generation.len() != 32
        || !journal
            .generation
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(Error::MigrationRequired);
    }
    if ![
        "prepared",
        "backed_up",
        "imported",
        "selected",
        "accepted",
        "aborted",
    ]
    .contains(&journal.phase.as_str())
        || journal.epoch == 0
        || journal.epoch > i64::MAX as u64
        || journal.manifest.len() > 10000
        || journal.previous.as_ref().is_some_and(|previous| {
            previous.format != 1
                || previous.home_identity != journal.home_identity
                || previous.engine != "legacy"
                || previous.migration_epoch >= journal.epoch
                || previous.generation.len() != 32
                || !previous
                    .generation
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
        })
        || journal.artifacts != artifacts(&journal.generation, &journal.manifest)
    {
        return Err(Error::MigrationRequired);
    }
    let mut paths = std::collections::BTreeSet::new();
    let mut total = 0u64;
    for record in &journal.manifest {
        validate_record(record)?;
        if !paths.insert(&record.path) {
            return Err(Error::MigrationRequired);
        }
        total = total
            .checked_add(record.bytes)
            .ok_or(Error::MigrationRequired)?;
        if total > 32 * 1024 * 1024 {
            return Err(Error::MigrationRequired);
        }
    }
    Ok(Some(journal))
}

fn artifacts(generation: &str, manifest: &[Record]) -> Vec<String> {
    let mut paths = vec!["migration/backup".into()];
    for suffix in ["", "-wal", "-shm"] {
        paths.push(format!("state/migration-{generation}.sqlite3{suffix}"));
        paths.push(format!("state/control.sqlite3{suffix}"));
    }
    paths.extend(
        manifest
            .iter()
            .map(|record| format!("migration/backup/{}", record.path)),
    );
    paths
}

fn save(home: &Path, journal: &Journal) -> Result<()> {
    let bytes = serde_json::to_vec(journal)?;
    if bytes.len() > 1024 * 1024 {
        return Err(Error::MigrationRequired);
    }
    selector::publish(home, "migration/journal.json", &bytes)
}

pub fn status(home: &Path, uid: u32) -> Result<Value> {
    let selected = selector::load(home, uid)?;
    let journal = journal(home, uid)?;
    let accepted = storage::migration_accepted(home, uid, selected.as_ref())?;
    if let Some(saved) = &journal {
        if saved.phase == "accepted" && !accepted {
            return Err(Error::MigrationRequired);
        }
        if let Some(selected) = &selected
            && selected.engine != "legacy"
            && (selected.generation != saved.generation || selected.migration_epoch != saved.epoch)
        {
            return Err(Error::MigrationRequired);
        }
    }
    Ok(
        json!({"phase":if accepted {"accepted"} else {journal.as_ref().map_or("not_started", |saved|saved.phase.as_str())},"engine":selected.as_ref().map_or("legacy",|selected|selected.engine.as_str()),"generation":selected.map(|selected|selected.generation),"rollback_allowed":!accepted && journal.as_ref().is_some_and(|saved|saved.phase != "aborted")}),
    )
}

pub fn apply(home: &Path, uid: u32, host: &str) -> Result<Value> {
    apply_with(home, uid, host, &|| check(home, uid))
}

fn apply_with(home: &Path, uid: u32, host: &str, inspect: &impl Fn() -> Check) -> Result<Value> {
    let before = inspect();
    if !before.eligible {
        return Err(Error::MigrationRequired);
    }
    let paths = Paths::resolve(home, uid)?;
    let owner = paths.acquire_owner()?;
    let verified = inspect();
    if !verified.eligible || before.plan.authoritative_json != verified.plan.authoritative_json {
        return Err(Error::MigrationRequired);
    }
    if storage::migration_accepted(home, uid, selector::load(home, uid)?.as_ref())? {
        return Err(Error::MigrationRequired);
    }
    let mut saved = if let Some(saved) = journal(home, uid)? {
        if saved.phase == "aborted" {
            return Err(Error::MigrationRequired);
        }
        saved
    } else {
        if paths.database().try_exists()? {
            return Err(Error::MigrationRequired);
        }
        let previous = selector::load(home, uid)?;
        if previous
            .as_ref()
            .is_some_and(|selected| selected.engine != "legacy")
        {
            return Err(Error::MigrationRequired);
        }
        let generation = random_hex(16)?;
        let saved = Journal {
            format: 1,
            home_identity: selector::home_identity(home)?,
            phase: "prepared".into(),
            generation: generation.clone(),
            epoch: previous.as_ref().map_or(Ok(1), |selected| {
                selected
                    .migration_epoch
                    .checked_add(1)
                    .ok_or(Error::MigrationRequired)
            })?,
            previous,
            manifest: verified.plan.authoritative_json.clone(),
            maintenance: serde_json::to_value(&verified)?,
            artifacts: artifacts(&generation, &verified.plan.authoritative_json),
        };
        fs::DirBuilder::new()
            .mode(0o700)
            .create(home.join("migration"))?;
        File::open(home)?.sync_all()?;
        save(home, &saved)?;
        saved
    };
    if saved.manifest != verified.plan.authoritative_json {
        return Err(Error::MigrationRequired);
    }
    let selected = selector::Selector {
        format: 1,
        home_identity: saved.home_identity.clone(),
        engine: "migrating".into(),
        migration_epoch: saved.epoch,
        generation: saved.generation.clone(),
    };
    selector::save(home, &selected)?;
    owner.validate()?;
    if saved.phase == "prepared" {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(home.join("migration/backup"))
            .or_else(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    Ok(())
                } else {
                    Err(error)
                }
            })?;
        let backup_root = home.join("migration/backup");
        let metadata = fs::symlink_metadata(&backup_root)?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != uid
            || metadata.mode() & 0o077 != 0
        {
            return Err(Error::MigrationRequired);
        }
        for record in &saved.manifest {
            validate_record(record)?;
            let bytes = verified_record(home, record, uid)?;
            let backup = home.join("migration/backup").join(&record.path);
            let parent = backup.parent().ok_or(Error::MigrationRequired)?;
            private_directories(&backup_root, parent, uid)?;
            selector::publish(&home.join("migration/backup"), &record.path, &bytes)?;
            fs::set_permissions(&backup, fs::Permissions::from_mode(record.mode))?;
            File::open(&backup)?.sync_all()?;
            verify_backup(home, record, uid)?;
        }
        saved.phase = "backed_up".into();
        save(home, &saved)?;
    }
    if saved.phase == "backed_up" {
        for record in &saved.manifest {
            verify_backup(home, record, uid)?;
            verified_record(home, record, uid)?;
        }
        let imported =
            super::records::prepare(&home.join("migration/backup"), home, uid, &saved.manifest)
                .map_err(|_| Error::MigrationRequired)?;
        storage::migration_create(&paths, &owner, host, &saved.generation, saved.epoch)?;
        storage::migration_import(
            &paths,
            &owner,
            &saved.generation,
            &crate::operations::hash(&serde_json::to_vec(&saved.manifest)?),
            &imported,
        )?;
        saved.phase = "imported".into();
        save(home, &saved)?;
    }
    if saved.phase == "imported" {
        storage::migration_publish(&paths, &owner, &saved.generation)?;
        saved.phase = "selected".into();
        save(home, &saved)?;
    }
    if saved.phase != "selected" {
        return Err(Error::MigrationRequired);
    }
    let final_check = inspect();
    if !final_check.eligible || final_check.plan.authoritative_json != saved.manifest {
        return Err(Error::MigrationRequired);
    }
    for record in &saved.manifest {
        verified_record(home, record, uid)?;
        verify_backup(home, record, uid)?;
    }
    let mut selected = selected;
    selected.engine = "rust".into();
    selector::save(home, &selected)?;
    storage::migration_accept(&paths, &owner, &selected)?;
    saved.phase = "accepted".into();
    save(home, &saved)?;
    Ok(json!({"phase":"accepted","generation":saved.generation,"rollback_allowed":false}))
}

fn private_directories(root: &Path, target: &Path, uid: u32) -> Result<()> {
    let mut current = root.to_owned();
    for component in target
        .strip_prefix(root)
        .map_err(|_| Error::MigrationRequired)?
        .components()
    {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(Error::MigrationRequired);
        }
        let parent = current.clone();
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata)
                if metadata.is_dir()
                    && !metadata.file_type().is_symlink()
                    && metadata.uid() == uid
                    && metadata.mode() & 0o077 == 0 => {}
            Ok(_) => return Err(Error::MigrationRequired),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::DirBuilder::new().mode(0o700).create(&current)?;
                File::open(parent)?.sync_all()?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn validate_record(record: &Record) -> Result<()> {
    let path = Path::new(&record.path);
    if path.is_absolute()
        || path
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
        || !["config.json", "host.json", "install.json", "repos.json"]
            .contains(&record.path.as_str())
            && ![
                "state",
                "units",
                "decisions",
                "history",
                "transcripts",
                "moves",
                "jobs",
            ]
            .iter()
            .any(|prefix| path.starts_with(prefix))
        || record.bytes > 8 * 1024 * 1024
        || record.mode & !0o777 != 0
        || record.sha256.len() != 64
        || !record.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(Error::MigrationRequired);
    }
    Ok(())
}

pub(super) fn verified_record(home: &Path, record: &Record, uid: u32) -> Result<Vec<u8>> {
    validate_record(record)?;
    let root = fs::symlink_metadata(home)?;
    if !root.is_dir() || root.file_type().is_symlink() || root.uid() != uid {
        return Err(Error::MigrationRequired);
    }
    let path = home.join(&record.path);
    let mut parent = path.parent();
    while let Some(path) = parent.filter(|path| *path != home) {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() || metadata.uid() != uid {
            return Err(Error::MigrationRequired);
        }
        parent = path.parent();
    }
    let bytes = super::inventory::read_record(&path, uid)?;
    if bytes.len() as u64 != record.bytes
        || crate::operations::hash(&bytes) != record.sha256
        || fs::symlink_metadata(path)?.mode() & 0o777 != record.mode
    {
        return Err(Error::MigrationRequired);
    }
    Ok(bytes)
}

fn verify_backup(home: &Path, record: &Record, uid: u32) -> Result<()> {
    verified_record(&home.join("migration/backup"), record, uid).map(|_| ())
}

pub fn abort(home: &Path, uid: u32) -> Result<Value> {
    let paths = Paths::resolve(home, uid)?;
    let owner = paths.acquire_owner()?;
    let mut saved = journal(home, uid)?.ok_or(Error::MigrationRequired)?;
    let selected = selector::load(home, uid)?;
    if storage::migration_accepted(home, uid, selected.as_ref())? || saved.phase == "accepted" {
        return Err(Error::MigrationRequired);
    }
    if saved.phase == "aborted" {
        return Ok(json!({"phase":"aborted","engine":"legacy"}));
    }
    if !["prepared", "backed_up", "imported", "selected"].contains(&saved.phase.as_str()) {
        return Err(Error::MigrationRequired);
    }
    if let Some(selected) = &selected
        && (selected.generation != saved.generation || selected.migration_epoch != saved.epoch)
        && saved.previous.as_ref() != Some(selected)
    {
        return Err(Error::MigrationRequired);
    }
    if saved.phase != "prepared" {
        for record in &saved.manifest {
            verify_backup(home, record, uid)?;
            verified_record(home, record, uid)?;
        }
    }
    owner.validate()?;
    storage::migration_discard(&paths, &owner, &saved.generation)?;
    let restored = saved.previous.clone().unwrap_or(selector::Selector {
        format: 1,
        home_identity: saved.home_identity.clone(),
        engine: "legacy".into(),
        migration_epoch: saved.epoch,
        generation: saved.generation.clone(),
    });
    selector::save(home, &restored)?;
    saved.phase = "aborted".into();
    save(home, &saved)?;
    Ok(json!({"phase":"aborted","engine":"legacy"}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        decisions::DecisionLimits,
        storage::{SystemClock, Writer},
    };
    use std::{path::PathBuf, sync::Arc};

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    struct Home(PathBuf);
    impl Home {
        fn new() -> std::result::Result<Self, Box<dyn std::error::Error>> {
            let path = std::env::temp_dir().join(format!("airship-offline-{}", random_hex(16)?));
            fs::DirBuilder::new().mode(0o700).create(&path)?;
            Ok(Self(path))
        }
        fn uid(&self) -> std::io::Result<u32> {
            Ok(fs::metadata(&self.0)?.uid())
        }
        fn writer(&self) -> storage::Result<Writer> {
            Writer::open(
                Paths::resolve(&self.0, self.uid()?)?,
                "box-a".into(),
                Arc::new(SystemClock),
                DecisionLimits::default(),
            )
        }
        fn inspect(&self) -> Check {
            let mut report = check(
                &self.0,
                fs::metadata(&self.0).map_or(u32::MAX, |metadata| metadata.uid()),
            );
            report.blockers.clear();
            for entry in &mut report.plan.writer_entrypoints {
                entry.absence_verified = true;
            }
            report.eligible = true;
            report
        }
        fn prepared(
            &self,
        ) -> std::result::Result<
            (Paths, crate::paths::OwnerLock, Journal, selector::Selector),
            Box<dyn std::error::Error>,
        > {
            let paths = Paths::resolve(&self.0, self.uid()?)?;
            let owner = paths.acquire_owner()?;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(self.0.join("migration"))?;
            let generation = random_hex(16)?;
            let saved = Journal {
                format: 1,
                home_identity: selector::home_identity(&self.0)?,
                phase: "backed_up".into(),
                generation: generation.clone(),
                epoch: 1,
                previous: None,
                manifest: vec![],
                maintenance: json!({"synthetic":true}),
                artifacts: artifacts(&generation, &[]),
            };
            save(&self.0, &saved)?;
            let selected = selector::Selector {
                format: 1,
                home_identity: saved.home_identity.clone(),
                engine: "migrating".into(),
                migration_epoch: 1,
                generation,
            };
            selector::save(&self.0, &selected)?;
            Ok((paths, owner, saved, selected))
        }
    }
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn native_preflight_refuses_before_creating_state() -> TestResult {
        let home = Home::new()?;
        assert!(apply(&home.0, home.uid()?, "box-a").is_err());
        assert!(!home.0.join("migration").exists());
        assert!(!home.0.join("run").exists());
        assert!(!home.0.join("engine.json").exists());
        Ok(())
    }

    #[test]
    fn empty_native_home_is_accepted_and_reopens() -> TestResult {
        let home = Home::new()?;
        drop(home.writer()?);
        assert_eq!(status(&home.0, home.uid()?)?["phase"], "accepted");
        drop(home.writer()?);
        Ok(())
    }

    #[test]
    fn legacy_state_requires_migration_without_database_creation() -> TestResult {
        let home = Home::new()?;
        fs::create_dir(home.0.join("state"))?;
        fs::write(home.0.join("state/sample.json"), b"{}")?;
        assert!(matches!(home.writer(), Err(Error::MigrationRequired)));
        assert!(!home.0.join("state/control.sqlite3").exists());
        Ok(())
    }

    #[test]
    fn verified_empty_import_seals_backup_and_enables_once() -> TestResult {
        let home = Home::new()?;
        fs::write(home.0.join("config.json"), b"{}")?;
        let applied = apply_with(&home.0, home.uid()?, "box-a", &|| home.inspect())?;
        assert_eq!(applied["rollback_allowed"], false);
        assert_eq!(
            fs::read(home.0.join("migration/backup/config.json"))?,
            b"{}"
        );
        let connection = rusqlite::Connection::open(home.0.join("state/control.sqlite3"))?;
        let count: i64 = connection.query_row(
            "SELECT count(*) FROM events WHERE kind='migration.accepted'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 1);
        drop(connection);
        assert!(abort(&home.0, home.uid()?).is_err());
        drop(home.writer()?);
        Ok(())
    }

    #[test]
    fn unaccepted_selection_blocks_normal_writer() -> TestResult {
        let home = Home::new()?;
        let (paths, owner, _, mut selected) = home.prepared()?;
        storage::migration_create(&paths, &owner, "box-a", &selected.generation, 1)?;
        storage::migration_publish(&paths, &owner, &selected.generation)?;
        selected.engine = "rust".into();
        selector::save(&home.0, &selected)?;
        drop(owner);
        assert!(matches!(home.writer(), Err(Error::MigrationRequired)));
        Ok(())
    }

    #[test]
    fn abort_discards_only_unaccepted_generation_and_keeps_backup() -> TestResult {
        let home = Home::new()?;
        let (paths, owner, mut saved, _) = home.prepared()?;
        storage::migration_create(&paths, &owner, "box-a", &saved.generation, 1)?;
        storage::migration_publish(&paths, &owner, &saved.generation)?;
        saved.phase = "selected".into();
        save(&home.0, &saved)?;
        drop(owner);
        assert_eq!(abort(&home.0, home.uid()?)?["engine"], "legacy");
        assert!(!paths.database().exists());
        assert_eq!(status(&home.0, home.uid()?)?["phase"], "aborted");
        assert!(matches!(home.writer(), Err(Error::MigrationRequired)));
        assert_eq!(abort(&home.0, home.uid()?)?["phase"], "aborted");
        Ok(())
    }

    #[test]
    fn enabling_transaction_remains_boundary_when_journal_lags() -> TestResult {
        let home = Home::new()?;
        let (paths, owner, mut saved, mut selected) = home.prepared()?;
        storage::migration_create(&paths, &owner, "box-a", &saved.generation, 1)?;
        storage::migration_publish(&paths, &owner, &saved.generation)?;
        saved.phase = "selected".into();
        save(&home.0, &saved)?;
        selected.engine = "rust".into();
        selector::save(&home.0, &selected)?;
        storage::migration_accept(&paths, &owner, &selected)?;
        drop(owner);
        assert_eq!(status(&home.0, home.uid()?)?["rollback_allowed"], false);
        assert!(abort(&home.0, home.uid()?).is_err());
        assert!(paths.database().exists());
        Ok(())
    }

    #[test]
    fn owner_lock_prevents_migration_and_abort() -> TestResult {
        let home = Home::new()?;
        let (_paths, owner, _, _) = home.prepared()?;
        assert!(matches!(
            abort(&home.0, home.uid()?),
            Err(Error::Paths(crate::paths::Error::OwnerBusy))
        ));
        assert!(matches!(
            apply_with(&home.0, home.uid()?, "box-a", &|| home.inspect()),
            Err(Error::Paths(crate::paths::Error::OwnerBusy))
        ));
        drop(owner);
        Ok(())
    }

    #[test]
    fn mismatched_generation_and_selector_symlink_are_refused() -> TestResult {
        let home = Home::new()?;
        drop(home.writer()?);
        let mut selected = selector::load(&home.0, home.uid()?)?.ok_or("missing selector")?;
        selected.generation = random_hex(16)?;
        selector::save(&home.0, &selected)?;
        assert!(matches!(home.writer(), Err(Error::MigrationRequired)));
        fs::rename(home.0.join("engine.json"), home.0.join("other.json"))?;
        std::os::unix::fs::symlink("other.json", home.0.join("engine.json"))?;
        assert!(status(&home.0, home.uid()?).is_err());
        Ok(())
    }

    #[test]
    fn stopped_legacy_import_uses_native_consumers_without_launching() -> TestResult {
        let home = Home::new()?;
        fs::create_dir_all(home.0.join("units/sample"))?;
        fs::create_dir(home.0.join("state"))?;
        fs::create_dir(home.0.join("decisions"))?;
        fs::write(
            home.0.join("units/sample/spec.json"),
            serde_json::to_vec(
                &json!({"name":"sample","runtime":"fixture","role":"agent","cwd":"/fixture/project","permission":"ask","framework":"none","caps":{"inbox":true,"restart":true}}),
            )?,
        )?;
        fs::write(
            home.0.join("state/sample.json"),
            serde_json::to_vec(
                &json!({"name":"sample","host":"box-a","runtime":"fixture","role":"agent","dir":"/fixture/project","session_id":"kept-session","started":1,"outbox":[{"id":"first","text":"first body"},{"id":"second","text":"second body"}],"queue_revision":4}),
            )?,
        )?;
        fs::write(
            home.0.join("decisions/d-fixture.json"),
            serde_json::to_vec(
                &json!({"id":"d-fixture","host":"box-a","asker":{"kind":"unit","unit":"sample"},"question":"Keep?","recommendation":"Yes","context":"context","status":"answered","created":1,"answered":2,"answer":"Yes\nverbatim","delivery":"pane","delivered":false}),
            )?,
        )?;
        let report = check(&home.0, home.uid()?);
        assert!(
            !report
                .blockers
                .iter()
                .any(|blocker| blocker.reason == "legacy_record_not_losslessly_representable")
        );
        let applied = apply_with(&home.0, home.uid()?, "box-a", &|| home.inspect())?;
        assert_eq!(applied["phase"], "accepted");
        let db = rusqlite::Connection::open_with_flags(
            home.0.join("state/control.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let snapshot = crate::units::store::snapshot(&db)?;
        assert_eq!(snapshot.units.len(), 1);
        assert_eq!(snapshot.units[0].phase, "stopped");
        assert_eq!(
            snapshot.units[0].spec.launch.resume_id.as_deref(),
            Some("kept-session")
        );
        assert!(snapshot.jobs.is_empty());
        let payload: String =
            db.query_row("SELECT payload FROM delivery_queues", [], |row| row.get(0))?;
        let queue: crate::delivery::Queue = serde_json::from_str(&payload)?;
        assert_eq!(queue.revision, 4);
        assert_eq!(
            queue
                .messages
                .iter()
                .map(|message| message.id.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "second"]
        );
        assert_eq!(
            db.query_row(
                "SELECT answer FROM decisions WHERE id='d-fixture'",
                [],
                |row| row.get::<_, String>(0)
            )?,
            "Yes\nverbatim"
        );
        assert!(abort(&home.0, home.uid()?).is_err());
        Ok(())
    }

    #[test]
    fn interrupted_import_replays_once_and_status_stays_read_only() -> TestResult {
        let home = Home::new()?;
        let (paths, owner, saved, _) = home.prepared()?;
        storage::migration_create(&paths, &owner, "box-a", &saved.generation, saved.epoch)?;
        let imported = super::super::records::Import::default();
        let digest = crate::operations::hash(&serde_json::to_vec(&saved.manifest)?);
        storage::migration_import(&paths, &owner, &saved.generation, &digest, &imported)?;
        drop(owner);
        let before = fs::read(home.0.join("migration/journal.json"))?;
        assert_eq!(status(&home.0, home.uid()?)?["phase"], "backed_up");
        assert_eq!(fs::read(home.0.join("migration/journal.json"))?, before);
        assert_eq!(
            apply_with(&home.0, home.uid()?, "box-a", &|| home.inspect())?["phase"],
            "accepted"
        );
        let db = rusqlite::Connection::open_with_flags(
            paths.database(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        assert_eq!(
            db.query_row("SELECT count(*) FROM migration_imports", [], |row| row
                .get::<_, i64>(0))?,
            1
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM events WHERE kind='migration.accepted'",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            1
        );
        Ok(())
    }

    #[test]
    fn enabling_refuses_a_changed_final_inventory() -> TestResult {
        let home = Home::new()?;
        let attempts = std::cell::Cell::new(0);
        let inspect = || {
            let attempt = attempts.get() + 1;
            attempts.set(attempt);
            let mut report = home.inspect();
            if attempt >= 3 {
                report.plan.authoritative_json.push(Record {
                    path: "state/new.json".into(),
                    bytes: 2,
                    mode: 0o600,
                    sha256: crate::operations::hash(b"{}"),
                });
            }
            report
        };
        assert!(apply_with(&home.0, home.uid()?, "box-a", &inspect).is_err());
        assert_eq!(status(&home.0, home.uid()?)?["rollback_allowed"], true);
        assert_eq!(abort(&home.0, home.uid()?)?["phase"], "aborted");
        Ok(())
    }

    #[test]
    fn malformed_journal_and_backup_directory_symlinks_are_refused() -> TestResult {
        let home = Home::new()?;
        let (_paths, owner, mut saved, _) = home.prepared()?;
        saved.phase = "unknown".into();
        save(&home.0, &saved)?;
        drop(owner);
        assert!(status(&home.0, home.uid()?).is_err());
        assert!(abort(&home.0, home.uid()?).is_err());
        let outside = Home::new()?;
        let backup = home.0.join("migration/backup");
        std::os::unix::fs::symlink(&outside.0, &backup)?;
        assert!(private_directories(&home.0, &backup, home.uid()?).is_err());
        Ok(())
    }
}
