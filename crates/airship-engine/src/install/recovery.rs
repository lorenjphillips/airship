use super::{manager, state};
use crate::paths::{Error as PathError, Paths};
use airship_protocol::public::ErrorRecord;
use serde_json::json;
use std::{fs, os::unix::fs::MetadataExt, path::Path};

fn failure(stage: &str, reason: &str, message: &str) -> ErrorRecord {
    let mut error = crate::config::document::error("service_unavailable", message);
    error.details = json!({"stage":stage,"reason":reason,"retryable":false});
    error.hint =
        Some("Run airship doctor --json to inspect the recorded service installation".into());
    error
}

pub fn start_registered(
    home: &Path,
    uid: u32,
    manager: &dyn manager::ServiceManager,
    dry_run: bool,
) -> Result<bool, ErrorRecord> {
    let saved = state(home)
        .map_err(|_| {
            failure(
                "registration",
                "invalid",
                "service installation record is unavailable",
            )
        })?
        .ok_or_else(|| {
            let mut error = failure(
                "registration",
                "not_registered",
                "no installed service is recorded",
            );
            error.hint = Some("Run airship init to complete installation".into());
            error
        })?;
    if !saved.scheduler {
        let mut error = failure(
            "registration",
            "scheduler_disabled",
            "automatic service startup is disabled",
        );
        error.hint =
            Some("Run airship init --scheduler to explicitly enable the service manager".into());
        return Err(error);
    }
    if pending(home)? {
        return Err(failure(
            "registration",
            "maintenance",
            "service installation maintenance is pending",
        ));
    }
    if super::uninstall::pending(home).map_err(|_| {
        failure(
            "registration",
            "invalid",
            "service maintenance state is unavailable",
        )
    })? {
        return Err(failure(
            "registration",
            "maintenance",
            "service uninstall is pending",
        ));
    }
    let label = if cfg!(target_os = "macos") {
        "party.airship.service"
    } else {
        "airship.service"
    };
    let registrations: Vec<_> = saved
        .outside
        .iter()
        .filter(|entry| entry.label == label)
        .collect();
    let [registration] = registrations.as_slice() else {
        return Err(failure(
            "registration",
            "not_registered",
            "one owned host service registration is required",
        ));
    };
    let definition = manager::OwnedDefinition {
        path: registration.path.clone(),
        digest: registration.digest.clone(),
        label: registration.label.clone(),
        uid,
        backend: if cfg!(target_os = "macos") {
            manager::Backend::Launchd
        } else {
            manager::Backend::Systemd
        },
    };
    definition.validate().map_err(|_| {
        failure(
            "ownership",
            "definition_changed",
            "registered service definition ownership changed",
        )
    })?;
    let database = fs::symlink_metadata(home.join("state/control.sqlite3")).map_err(|_| {
        failure(
            "ownership",
            "database_invalid",
            "service state ownership cannot be verified",
        )
    })?;
    if database.uid() != uid || database.nlink() != 1 || database.mode() & 0o077 != 0 {
        return Err(failure(
            "ownership",
            "database_invalid",
            "service state ownership cannot be verified",
        ));
    }
    for path in [home.to_owned(), home.join("run"), home.join("state")] {
        let metadata = fs::symlink_metadata(path).map_err(|_| {
            failure(
                "ownership",
                "home_invalid",
                "service home ownership cannot be verified",
            )
        })?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != uid
            || metadata.mode() & 0o077 != 0
        {
            return Err(failure(
                "ownership",
                "home_invalid",
                "service home ownership cannot be verified",
            ));
        }
    }
    if dry_run {
        return Ok(false);
    }
    manager.preflight().map_err(|_| {
        failure(
            "manager",
            "unavailable",
            "native service recovery is unavailable in this context",
        )
    })?;
    let paths = Paths::resolve(home, uid).map_err(|_| {
        failure(
            "ownership",
            "home_invalid",
            "service home ownership cannot be verified",
        )
    })?;
    let owner = match paths.acquire_owner() {
        Ok(owner) => owner,
        Err(PathError::OwnerBusy) => return Ok(false),
        Err(_) => {
            return Err(failure(
                "ownership",
                "owner_invalid",
                "service owner lock cannot be verified",
            ));
        }
    };
    let current = state(home).map_err(|_| {
        failure(
            "registration",
            "invalid",
            "service installation record is unavailable",
        )
    })?;
    if current.as_ref().is_none_or(|current| {
        !current.scheduler
            || current
                .outside
                .iter()
                .filter(|entry| entry.label == label)
                .count()
                != 1
            || !current.outside.iter().any(|entry| {
                entry.label == label
                    && entry.path == definition.path
                    && entry.digest == definition.digest
            })
    }) {
        return Err(failure(
            "registration",
            "changed",
            "service installation changed during recovery",
        ));
    }
    let observed = manager.inspect(&definition).map_err(|_| {
        failure(
            "manager",
            "inspection_failed",
            "registered service manager state cannot be verified",
        )
    })?;
    if observed.loaded
        && (!observed.definition_current
            || observed.loaded_path.as_ref() != Some(&definition.path)
            || observed.owner_uid != Some(uid))
    {
        return Err(failure(
            "ownership",
            "manager_mismatch",
            "loaded service does not match its recorded owner",
        ));
    }
    if pending(home)?
        || super::uninstall::pending(home).map_err(|_| {
            failure(
                "registration",
                "invalid",
                "service maintenance state is unavailable",
            )
        })?
    {
        return Err(failure(
            "registration",
            "maintenance",
            "service installation maintenance is pending",
        ));
    }
    if observed.active {
        return Ok(false);
    }
    owner.validate().map_err(|_| {
        failure(
            "ownership",
            "owner_changed",
            "service owner changed during recovery",
        )
    })?;
    definition.validate().map_err(|_| {
        failure(
            "ownership",
            "definition_changed",
            "registered service definition ownership changed",
        )
    })?;
    drop(owner);
    if !observed.loaded {
        manager
            .request(definition.clone(), manager::Action::Register)
            .map_err(|_| {
                failure(
                    "manager",
                    "registration_failed",
                    "the recorded service could not be registered",
                )
            })?;
    }
    manager
        .request(definition, manager::Action::Start)
        .map_err(|_| {
            failure(
                "manager",
                "start_failed",
                "the registered service could not be started",
            )
        })?;
    Ok(true)
}

fn pending(home: &Path) -> Result<bool, ErrorRecord> {
    let read = || -> rusqlite::Result<bool> {
        let connection = rusqlite::Connection::open_with_flags(
            home.join("state/control.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM install_batches WHERE phase='intent')",
            [],
            |row| row.get(0),
        )
    };
    read().map_err(|_| {
        failure(
            "registration",
            "invalid",
            "service installation maintenance state is unavailable",
        )
    })
}
