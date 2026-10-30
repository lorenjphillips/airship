use super::{Check, Record, SchedulerEntry, UnitReference};
use serde_json::Value;
use std::fs::{self, Metadata, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

const MAX_RECORDS: usize = 10000;
const MAX_FILE: u64 = 8 * 1024 * 1024;
const MAX_TOTAL: u64 = 32 * 1024 * 1024;

pub(super) fn inspect(home: &Path, uid: u32, report: &mut Check) {
    if !home.is_absolute() {
        report.block("invalid_home", ".");
        return;
    }
    match fs::symlink_metadata(home) {
        Ok(metadata) if directory(&metadata, uid) => {}
        Ok(_) => {
            report.block("invalid_home", ".");
            return;
        }
        Err(error) => {
            report.block(
                if error.kind() == std::io::ErrorKind::NotFound {
                    "legacy_home_missing"
                } else {
                    "legacy_home_unreadable"
                },
                ".",
            );
            return;
        }
    }
    let mut scan = Inventory {
        home,
        uid,
        entries: 0,
        bytes: 0,
        native_generation: super::selector::load(home, uid)
            .ok()
            .flatten()
            .filter(|selected| selected.engine != "legacy")
            .map(|selected| selected.generation),
        report,
    };
    for file in ["config.json", "host.json", "install.json", "repos.json"] {
        scan.file(Path::new(file));
    }
    for directory in [
        "state",
        "units",
        "decisions",
        "history",
        "transcripts",
        "moves",
        "jobs",
    ] {
        scan.walk(Path::new(directory), 0);
    }
}

fn directory(metadata: &Metadata, uid: u32) -> bool {
    metadata.is_dir() && !metadata.file_type().is_symlink() && metadata.uid() == uid
}

struct Inventory<'a> {
    home: &'a Path,
    uid: u32,
    entries: usize,
    bytes: u64,
    report: &'a mut Check,
    native_generation: Option<String>,
}

impl Inventory<'_> {
    fn walk(&mut self, relative: &Path, depth: usize) {
        if depth > 16 || self.entries >= MAX_RECORDS {
            self.report.block("inventory_limit", display(relative));
            return;
        }
        let path = self.home.join(relative);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if directory(&metadata, self.uid) => {}
            Ok(_) => {
                self.report
                    .block("invalid_legacy_directory", display(relative));
                return;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => {
                self.report
                    .block("legacy_directory_unreadable", display(relative));
                return;
            }
        }
        let entries = match fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(_) => {
                self.report
                    .block("legacy_directory_unreadable", display(relative));
                return;
            }
        };
        let mut children = Vec::new();
        for entry in entries {
            self.entries += 1;
            if self.entries > MAX_RECORDS {
                self.report.block("inventory_limit", display(relative));
                return;
            }
            match entry {
                Ok(entry) => children.push(relative.join(entry.file_name())),
                Err(_) => {
                    self.report
                        .block("legacy_directory_unreadable", display(relative));
                    return;
                }
            }
        }
        children.sort();
        for child in children {
            if let Some(generation) = &self.native_generation {
                let name = display(&child);
                if ["", "-wal", "-shm"].iter().any(|suffix| {
                    name == format!("state/control.sqlite3{suffix}")
                        || name == format!("state/migration-{generation}.sqlite3{suffix}")
                }) {
                    continue;
                }
            }
            match fs::symlink_metadata(self.home.join(&child)) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    self.report.block("legacy_symlink", display(&child));
                }
                Ok(metadata) if metadata.is_dir() => self.walk(&child, depth + 1),
                Ok(_)
                    if child
                        .extension()
                        .is_some_and(|extension| extension == "json") =>
                {
                    self.file(&child);
                }
                Ok(metadata) if !metadata.is_file() => {
                    self.report.block("legacy_special_file", display(&child));
                }
                Ok(_) => self
                    .report
                    .block("legacy_artifact_import_unavailable", display(&child)),
                Err(_) => self.report.block("legacy_file_unreadable", display(&child)),
            }
        }
    }

    fn file(&mut self, relative: &Path) {
        let path = self.home.join(relative);
        let before = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => {
                self.report
                    .block("legacy_file_unreadable", display(relative));
                return;
            }
        };
        if !before.is_file()
            || before.file_type().is_symlink()
            || before.uid() != self.uid
            || before.nlink() != 1
        {
            self.report.block("invalid_legacy_file", display(relative));
            return;
        }
        if before.len() > MAX_FILE || self.bytes.saturating_add(before.len()) > MAX_TOTAL {
            self.report.block("inventory_limit", display(relative));
            return;
        }
        let read = || -> std::io::Result<Vec<u8>> {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(
                    nix::fcntl::OFlag::O_NOFOLLOW.bits() | nix::fcntl::OFlag::O_NONBLOCK.bits(),
                )
                .open(&path)?;
            if !same(&before, &file.metadata()?) {
                return Err(std::io::Error::other("legacy file changed"));
            }
            let mut bytes = Vec::new();
            (&file).take(MAX_FILE + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 != before.len()
                || !same(&before, &file.metadata()?)
                || !same(&before, &fs::symlink_metadata(&path)?)
            {
                return Err(std::io::Error::other("legacy file changed"));
            }
            Ok(bytes)
        };
        let bytes = match read() {
            Ok(bytes) => bytes,
            Err(_) => {
                self.report
                    .block("legacy_file_unreadable_or_changed", display(relative));
                return;
            }
        };
        self.bytes += bytes.len() as u64;
        let value = match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) => value,
            _ => {
                self.report
                    .block("corrupt_legacy_record", display(relative));
                return;
            }
        };
        self.report.plan.authoritative_json.push(Record {
            path: display(relative),
            bytes: bytes.len() as u64,
            mode: before.mode() & 0o777,
            sha256: crate::operations::hash(&bytes),
        });
        self.record(relative, &value);
    }

    fn record(&mut self, path: &Path, value: &Value) {
        let source = display(path);
        if !value.is_object()
            && !path.starts_with("state/framework")
            && !path.starts_with("state/plugins")
        {
            self.report.block("invalid_legacy_record", &source);
            return;
        }
        if path == Path::new("install.json") {
            self.install(value);
        } else if path.parent() == Some(Path::new("state")) {
            if let Some(name) = value.get("name").and_then(Value::as_str) {
                if path.file_stem().and_then(|name| name.to_str()) != Some(name) {
                    self.report.block("unit_identity_mismatch", &source);
                }
                self.report.plan.units.push(UnitReference {
                    name: name.into(),
                    session_id: value
                        .get("session_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    recorded_pane_pid: value
                        .get("pane_pid")
                        .and_then(Value::as_u64)
                        .and_then(|pid| u32::try_from(pid).ok()),
                    stop_verified: false,
                });
                self.report.block("unit_stop_unverified", &source);
            }
            self.queue(&source, value);
        } else if path.starts_with("decisions") {
            if value.get("id").and_then(Value::as_str)
                != path.file_stem().and_then(|stem| stem.to_str())
            {
                self.report.block("decision_identity_mismatch", &source);
            }
            if value.get("status").and_then(Value::as_str) == Some("moving") {
                self.report.block("active_move", &source);
            }
            if value.get("delivery_pending") == Some(&Value::Bool(true))
                || value.get("status").and_then(Value::as_str) == Some("delivery_unknown")
                || value.get("moving_from_status").and_then(Value::as_str)
                    == Some("delivery_unknown")
                || value.get("delivery_attempt").is_some_and(nonempty)
                    && value.get("delivered") != Some(&Value::Bool(true))
                    && value.get("status").and_then(Value::as_str) != Some("resolved")
            {
                self.report.block("uncertain_delivery", &source);
            }
        } else if path.parent() == Some(Path::new("moves")) {
            let terminal = if source.ends_with(".src.json") {
                &["released", "cancelled", "rolled_back"][..]
            } else if source.ends_with(".dst.json") {
                &["committed", "aborted", "expired"][..]
            } else {
                &[][..]
            };
            if !value
                .get("state")
                .and_then(Value::as_str)
                .is_some_and(|state| terminal.contains(&state))
            {
                self.report.block("active_or_unrecognized_move", &source);
            }
        }
        for key in [
            "delivery_claim",
            "hook_delivery_attempt",
            "hook_delivery_pending",
        ] {
            if value.get(key).is_some_and(nonempty) {
                self.report.block("uncertain_delivery", &source);
            }
        }
        if value.get("move").is_some_and(nonempty) {
            self.report.block("active_move", &source);
        }
    }

    fn queue(&mut self, source: &str, value: &Value) {
        for key in ["outbox", "queue_delivered"] {
            let Some(queue) = value.get(key).filter(|queue| !queue.is_null()) else {
                continue;
            };
            let Some(queue) = queue.as_array() else {
                self.report.block("invalid_queue", source);
                continue;
            };
            if key == "outbox" && queue.len() > 20 {
                self.report.block("invalid_queue", source);
            }
            let mut ids = std::collections::BTreeSet::new();
            for item in queue {
                if key == "outbox" && item.is_string() {
                    continue;
                }
                if !item.is_object() {
                    self.report.block("invalid_queue", source);
                    continue;
                }
                if let Some(id) = item.get("id").and_then(Value::as_str)
                    && !ids.insert(id)
                {
                    self.report.block("duplicate_queue_id", source);
                }
                match item.get("status").and_then(Value::as_str) {
                    Some("pending") | None if key == "outbox" => {}
                    Some("delivered") => {}
                    Some("delivering" | "delivery_unknown" | "unknown") => {
                        self.report.block("uncertain_delivery", source)
                    }
                    _ => self.report.block("invalid_queue", source),
                }
            }
        }
    }

    fn install(&mut self, value: &Value) {
        if value.get("scheduler") == Some(&Value::Bool(true)) {
            self.report
                .block("legacy_scheduler_configured", "install.json");
        }
        let Some(outside) = value.get("outside") else {
            return;
        };
        let Some(outside) = outside.as_array() else {
            self.report.block("invalid_install_records", "install.json");
            return;
        };
        for entry in outside {
            let Some(kind) = entry.get("kind").and_then(Value::as_str) else {
                self.report.block("invalid_install_records", "install.json");
                continue;
            };
            if ["launchd", "systemd", "cron"].contains(&kind) {
                self.report.plan.owned_schedulers.push(SchedulerEntry {
                    backend: kind.into(),
                    label: entry
                        .get("label")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    path: entry.get("path").and_then(Value::as_str).map(str::to_owned),
                    recorded_digest: entry
                        .get("digest")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    ownership_verified: false,
                });
                self.report
                    .block("legacy_scheduler_entry_unverified", "install.json");
            }
        }
    }
}

fn nonempty(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::Object(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::String(value) => !value.is_empty(),
        _ => true,
    }
}

fn same(left: &Metadata, right: &Metadata) -> bool {
    left.dev() == right.dev()
        && left.ino() == right.ino()
        && left.uid() == right.uid()
        && left.mode() == right.mode()
        && left.nlink() == right.nlink()
        && left.len() == right.len()
        && left.mtime() == right.mtime()
        && left.mtime_nsec() == right.mtime_nsec()
        && left.ctime() == right.ctime()
        && left.ctime_nsec() == right.ctime_nsec()
}

fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub(super) fn read_record(path: &Path, uid: u32) -> crate::storage::Result<Vec<u8>> {
    let before = fs::symlink_metadata(path)?;
    if !before.is_file()
        || before.file_type().is_symlink()
        || before.nlink() != 1
        || before.uid() != uid
        || before.len() > MAX_FILE
    {
        return Err(crate::storage::Error::MigrationRequired);
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    if !same(&before, &file.metadata()?) {
        return Err(crate::storage::Error::MigrationRequired);
    }
    let mut bytes = Vec::new();
    (&file).take(MAX_FILE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != before.len()
        || !same(&before, &file.metadata()?)
        || !same(&before, &fs::symlink_metadata(path)?)
    {
        return Err(crate::storage::Error::MigrationRequired);
    }
    Ok(bytes)
}
