use super::*;
use crate::{
    decisions::DecisionLimits,
    operations::InspectionScope,
    storage::{DbReply, DbRequest, SystemClock, Writer},
};
use std::{
    os::unix::fs::{MetadataExt, symlink},
    path::PathBuf,
    sync::Arc,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    root: PathBuf,
    paths: Paths,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("airship-config-write-{}", random_hex(16)?));
        fs::create_dir(&root)?;
        let paths = Paths::resolve(&root.join("home"), fs::metadata(&root)?.uid())?;
        Ok(Self { root, paths })
    }
    fn writer(&self) -> storage::Result<Writer> {
        Writer::open(
            self.paths.clone(),
            "local".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )
    }
    fn request(
        &self,
        writer: &Writer,
        value: Option<Value>,
    ) -> Result<Request, Box<dyn std::error::Error>> {
        let DbReply::Status(status) = writer.submit_blocking(DbRequest::ReadStatus)? else {
            return Err("unexpected status".into());
        };
        Ok(Request {
            authorization: Authorization {
                principal_key: "external:fixture".into(),
                asker_key: "fixture".into(),
                policy_revision: 0,
                inspect: InspectionScope::External,
            },
            generation: status.cursor.generation,
            key: RequestKey::generate(crate::storage::Clock::now(&SystemClock))?,
            action: Action::Edit(Edit {
                key: "operator".into(),
                value,
                host: None,
            }),
            dry_run: false,
            cutpoint: None,
        })
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn apply(writer: &Writer, request: Request) -> Result<Value, Box<dyn std::error::Error>> {
    let DbReply::ConfigWritten(result) = writer.submit_blocking(DbRequest::ConfigWrite(request))?
    else {
        return Err("unexpected reply".into());
    };
    result.map_err(|error| format!("{}: {}", error.code, error.message).into())
}

#[test]
fn writer_saves_replays_and_unsets_with_one_owner() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let request = fixture.request(&writer, Some(json!("fixture-operator")))?;
    let key = request.key.clone();
    let result = apply(&writer, request)?;
    assert_eq!(result["revision"], 1);
    assert!(matches!(
        fixture.writer(),
        Err(storage::Error::Paths(crate::paths::Error::OwnerBusy))
    ));
    let mut replay = fixture.request(&writer, Some(json!("fixture-operator")))?;
    replay.key = key.clone();
    assert_eq!(apply(&writer, replay)?, result);
    let mut conflict = fixture.request(&writer, None)?;
    conflict.key = key;
    assert!(matches!(
        writer.submit_blocking(DbRequest::ConfigWrite(conflict)),
        Err(storage::Error::IdempotencyConflict(_))
    ));
    let result = apply(&writer, fixture.request(&writer, None)?)?;
    assert_eq!(result["revision"], 2);
    assert!(
        document::read(&fixture.paths.home().join("config.json"))
            .map_err(|error| error.message)?
            .get("operator")
            .is_none()
    );
    let metadata = fs::metadata(fixture.paths.home().join("config.json"))?;
    assert_eq!(metadata.mode() & 0o777, 0o600);
    drop(writer);
    let writer = fixture.writer()?;
    assert_eq!(
        apply(&writer, fixture.request(&writer, Some(json!("next")))?)?["revision"],
        3
    );
    Ok(())
}

#[test]
fn dry_run_validation_protection_and_worker_refusal_have_no_writes() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let before = match writer.submit_blocking(DbRequest::ReadStatus)? {
        DbReply::Status(status) => status.cursor,
        _ => return Err("unexpected status".into()),
    };
    let mut request = fixture.request(&writer, Some(json!("fixture")))?;
    request.dry_run = true;
    assert_eq!(apply(&writer, request)?["dry_run"], true);
    for (key, expected) in [
        ("no_such_key", "unknown_key"),
        ("hosts.local.permissions.mode", "protected_key"),
    ] {
        let mut request = fixture.request(&writer, Some(json!("ask")))?;
        if let Action::Edit(edit) = &mut request.action {
            edit.key = key.into();
        }
        let DbReply::ConfigWritten(Err(error)) =
            writer.submit_blocking(DbRequest::ConfigWrite(request))?
        else {
            return Err("expected domain refusal".into());
        };
        assert_eq!(error.code, expected);
    }
    assert!(!fixture.paths.home().join("config.json").exists());
    let DbReply::Status(after) = writer.submit_blocking(DbRequest::ReadStatus)? else {
        return Err("unexpected status".into());
    };
    assert_eq!(before, after.cursor);
    drop(writer);
    fs::write(fixture.paths.home().join("host.json"), "{}")?;
    let writer = fixture.writer()?;
    let DbReply::ConfigWritten(Err(error)) = writer.submit_blocking(DbRequest::ConfigWrite(
        fixture.request(&writer, Some(json!("fixture")))?,
    ))?
    else {
        return Err("expected invalid host document".into());
    };
    assert_eq!(error.code, "config_invalid");
    Ok(())
}

#[test]
fn publication_reconciles_receipt_and_preserves_intervening_edit() -> TestResult {
    let fixture = Fixture::new()?;
    let owner = fixture.paths.acquire_owner()?;
    let path = fixture.paths.home().join("config.json");
    publish(&fixture.paths, &owner, "fixture", "absent", "{}\n")?;
    publish(&fixture.paths, &owner, "fixture", "absent", "{}\n")?;
    fs::write(&path, "{\"operator\":\"edited\"}\n")?;
    assert!(matches!(
        publish(&fixture.paths, &owner, "fixture", "absent", "{}\n"),
        Err(storage::Error::RevisionChanged)
    ));
    assert_eq!(fs::read_to_string(&path)?, "{\"operator\":\"edited\"}\n");
    fs::remove_file(&path)?;
    let unrelated = fixture.root.join("unrelated");
    fs::write(&unrelated, "untouched")?;
    symlink(&unrelated, &path)?;
    assert!(publish(&fixture.paths, &owner, "fixture", "absent", "{}\n").is_err());
    assert_eq!(fs::read_to_string(unrelated)?, "untouched");
    Ok(())
}

#[test]
fn startup_reconciles_both_crash_boundaries_without_duplicate_revision() -> TestResult {
    for cutpoint in [
        Cutpoint::Intent,
        Cutpoint::ConfigPublished,
        Cutpoint::Published,
    ] {
        let fixture = Fixture::new()?;
        let writer = fixture.writer()?;
        let mut request = fixture.request(&writer, Some(json!("fixture")))?;
        let key = request.key.clone();
        request.cutpoint = Some(cutpoint);
        assert!(matches!(
            writer.submit_blocking(DbRequest::ConfigWrite(request)),
            Err(storage::Error::Closed)
        ));
        assert_eq!(
            fixture.paths.home().join("config.json").exists(),
            cutpoint != Cutpoint::Intent
        );
        drop(writer);
        let writer = fixture.writer()?;
        assert!(fixture.paths.home().join("host.json").exists());
        let mut retry = fixture.request(&writer, Some(json!("fixture")))?;
        retry.key = key;
        assert_eq!(apply(&writer, retry)?["revision"], 1);
        assert_eq!(
            apply(&writer, fixture.request(&writer, Some(json!("new")))?)?["revision"],
            2
        );
    }
    Ok(())
}

#[test]
fn local_push_preserves_hand_edits_and_publishes_validated_document() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let source = "{ \"operator\": \"hand-edited\" }\n";
    fs::write(fixture.paths.home().join("config.json"), source)?;
    let mut request = fixture.request(&writer, None)?;
    request.action = Action::Push {
        host: Some("local".into()),
    };
    let result = apply(&writer, request)?;
    assert_eq!(result["pushed"], json!(["local"]));
    assert_eq!(
        fs::read_to_string(fixture.paths.home().join("config.json"))?,
        source
    );
    let host =
        document::read(&fixture.paths.home().join("host.json")).map_err(|error| error.message)?;
    assert_eq!(host["settings"]["operator"], "hand-edited");
    assert_eq!(
        host["digest"],
        document::digest(
            &json!({"host":host["host"],"inventory":host["inventory"],"settings":host["settings"]})
        )
        .map_err(|error| error.message)?
    );
    Ok(())
}

#[test]
fn remote_targets_are_durably_stale_and_partial_replays_do_not_republish() -> TestResult {
    let fixture = Fixture::new()?;
    fs::write(
        fixture.paths.home().join("config.json"),
        serde_json::to_vec(
            &json!({"self":"local","hosts":{"local":{},"worker":{"ssh":"fixture"}}}),
        )?,
    )?;
    let writer = fixture.writer()?;
    let request = fixture.request(&writer, Some(json!("fixture")))?;
    let key = request.key.clone();
    let DbReply::ConfigWritten(Err(error)) =
        writer.submit_blocking(DbRequest::ConfigWrite(request))?
    else {
        return Err("expected partial".into());
    };
    assert_eq!(error.code, "partial");
    assert_eq!(error.details["stale"], json!(["worker"]));
    let host_bytes = fs::read(fixture.paths.home().join("host.json"))?;
    let mut request = fixture.request(&writer, Some(json!("fixture")))?;
    request.key = key;
    let DbReply::ConfigWritten(Err(replayed)) =
        writer.submit_blocking(DbRequest::ConfigWrite(request))?
    else {
        return Err("expected partial replay".into());
    };
    assert_eq!(replayed.details, error.details);
    assert_eq!(
        fs::read(fixture.paths.home().join("host.json"))?,
        host_bytes
    );
    let db = Connection::open_with_flags(
        fixture.paths.database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    assert_eq!(
        db.query_row(
            "SELECT stale FROM config_host_push WHERE host='worker'",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        1
    );
    Ok(())
}

#[test]
fn host_capacity_updates_publish_and_protect_inventory_ownership() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let mut request = fixture.request(&writer, None)?;
    request.action = Action::Host {
        action: HostAction::Set,
        id: "local".into(),
        fields: serde_json::from_value(json!({"slots":7,"tags":["fixture"]}))?,
    };
    let DbReply::ConfigWritten(Err(error)) =
        writer.submit_blocking(DbRequest::ConfigWrite(request))?
    else {
        return Err("empty inventory must refuse unknown host".into());
    };
    assert_eq!(error.code, "host_not_found");
    fs::write(
        fixture.paths.home().join("config.json"),
        "{\"hosts\":{\"local\":{}}}",
    )?;
    let mut request = fixture.request(&writer, None)?;
    request.action = Action::Host {
        action: HostAction::Set,
        id: "local".into(),
        fields: serde_json::from_value(json!({"slots":7,"tags":["fixture"]}))?,
    };
    apply(&writer, request)?;
    assert_eq!(
        document::read(&fixture.paths.home().join("host.json")).map_err(|e| e.message)?["host"]["slots"],
        7
    );
    for (action, id, fields, code) in [
        (
            HostAction::Add,
            "local",
            json!({"ssh":"fixture"}),
            "invalid_value",
        ),
        (
            HostAction::Set,
            "local",
            json!({"permissions":{"mode":"unattended"}}),
            "unknown_key",
        ),
        (
            HostAction::Set,
            "local",
            json!({"slots":-1}),
            "config_invalid",
        ),
    ] {
        let before = fs::read(fixture.paths.home().join("config.json"))?;
        let mut request = fixture.request(&writer, None)?;
        request.action = Action::Host {
            action,
            id: id.into(),
            fields: serde_json::from_value(fields)?,
        };
        let DbReply::ConfigWritten(Err(error)) =
            writer.submit_blocking(DbRequest::ConfigWrite(request))?
        else {
            return Err("expected host refusal".into());
        };
        assert_eq!(error.code, code);
        assert_eq!(fs::read(fixture.paths.home().join("config.json"))?, before);
    }
    Ok(())
}

#[test]
fn host_empty_label_is_never_stored() -> TestResult {
    let fixture = Fixture::new()?;
    fs::write(
        fixture.paths.home().join("config.json"),
        "{\"hosts\":{\"local\":{\"slots\":7}}}",
    )?;
    let writer = fixture.writer()?;
    for (label, expected) in [
        ("Studio", json!("Studio")),
        ("", Value::Null),
        ("Again", json!("Again")),
        ("  ", Value::Null),
    ] {
        let mut request = fixture.request(&writer, None)?;
        request.action = Action::Host {
            action: HostAction::Set,
            id: "local".into(),
            fields: serde_json::from_value(json!({"label":label}))?,
        };
        apply(&writer, request)?;
        let document = Document::load(fixture.paths.home()).map_err(|e| e.message)?;
        assert_eq!(document.raw["hosts"]["local"]["label"], expected);
        assert_eq!(document.raw["hosts"]["local"]["slots"], 7);
    }
    let mut request = fixture.request(&writer, None)?;
    request.action = Action::Host {
        action: HostAction::Add,
        id: "box-b".into(),
        fields: serde_json::from_value(json!({"ssh":"fixture","label":""}))?,
    };
    let DbReply::ConfigWritten(Err(failure)) =
        writer.submit_blocking(DbRequest::ConfigWrite(request))?
    else {
        return Err("expected pending worker publication".into());
    };
    assert_eq!(failure.code, "partial");
    let document = Document::load(fixture.paths.home()).map_err(|e| e.message)?;
    assert_eq!(document.raw["hosts"]["box-b"]["ssh"], "fixture");
    assert!(document.raw["hosts"]["box-b"].get("label").is_none());
    Ok(())
}

#[test]
fn host_add_migrates_placeholder_and_preserves_controller_settings() -> TestResult {
    let fixture = Fixture::new()?;
    fs::write(
        fixture.paths.home().join("config.json"),
        br#"{"self":"local","hosts":{"local":{"slots":7,"label":"Controller"}}}"#,
    )?;
    let writer = fixture.writer()?;
    let mut request = fixture.request(&writer, None)?;
    request.action = Action::Host {
        action: HostAction::Add,
        id: "box-b".into(),
        fields: serde_json::from_value(json!({"ssh":"fixture"}))?,
    };
    let DbReply::ConfigWritten(Err(failure)) =
        writer.submit_blocking(DbRequest::ConfigWrite(request))?
    else {
        return Err("expected pending worker publication".into());
    };
    assert_eq!(failure.code, "partial");
    let document = Document::load(fixture.paths.home()).map_err(|e| e.message)?;
    let target = document.raw["self"].as_str().ok_or("missing controller")?;
    assert_ne!(target, "local");
    assert_ne!(target, "box-b");
    assert_eq!(
        failure.details["controller_renamed"],
        json!(["local", target])
    );
    assert!(document.raw["hosts"].get("local").is_none());
    assert_eq!(document.raw["hosts"][target]["slots"], 7);
    assert_eq!(document.raw["hosts"][target]["label"], "Controller");
    assert_eq!(document.raw["hosts"]["box-b"]["ssh"], "fixture");
    assert_eq!(
        document::read(&fixture.paths.home().join("host.json")).map_err(|e| e.message)?["self"],
        target
    );
    drop(writer);
    let writer = Writer::open(
        fixture.paths.clone(),
        target.into(),
        Arc::new(SystemClock),
        DecisionLimits::default(),
    )?;
    let connection = Connection::open_with_flags(
        fixture.paths.database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    assert_eq!(
        connection.query_row("SELECT host_identity FROM meta", [], |row| row
            .get::<_, String>(0))?,
        target
    );
    drop(writer);
    Ok(())
}

#[test]
fn host_add_cannot_migrate_controller_for_a_managed_caller() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let mut request = fixture.request(&writer, None)?;
    request.authorization.inspect = InspectionScope::Unit("fixture-unit".into());
    request.action = Action::Host {
        action: HostAction::Add,
        id: "box-b".into(),
        fields: serde_json::from_value(json!({"ssh":"fixture"}))?,
    };
    assert!(matches!(
        writer.submit_blocking(DbRequest::ConfigWrite(request)),
        Err(storage::Error::Refused)
    ));
    assert!(!fixture.paths.home().join("config.json").exists());
    Ok(())
}

#[test]
fn host_remove_requires_a_remote_check_and_preserves_inventory_on_refusal() -> TestResult {
    let fixture = Fixture::new()?;
    let config = br#"{"self":"local","hosts":{"local":{},"box-b":{"ssh":"fixture"}}}"#;
    fs::write(fixture.paths.home().join("config.json"), config)?;
    let writer = fixture.writer()?;
    let mut request = fixture.request(&writer, None)?;
    request.action = Action::Host {
        action: HostAction::Remove { force: false },
        id: "box-b".into(),
        fields: Default::default(),
    };
    let DbReply::ConfigWritten(Err(failure)) =
        writer.submit_blocking(DbRequest::ConfigWrite(request))?
    else {
        return Err("expected removal preflight refusal".into());
    };
    assert_eq!(failure.code, "preflight_failed");
    assert!(
        failure
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("--force"))
    );
    assert_eq!(fs::read(fixture.paths.home().join("config.json"))?, config);
    for action in [
        HostAction::RemoveChecked,
        HostAction::Remove { force: true },
    ] {
        fs::write(fixture.paths.home().join("config.json"), config)?;
        let mut request = fixture.request(&writer, None)?;
        request.action = Action::Host {
            action,
            id: "box-b".into(),
            fields: Default::default(),
        };
        apply(&writer, request)?;
        let document = Document::load(fixture.paths.home()).map_err(|e| e.message)?;
        assert!(document.raw["hosts"].get("box-b").is_none());
        assert!(document.raw["hosts"].get("local").is_some());
    }
    Ok(())
}

#[test]
fn recovery_keeps_intervening_config_edits_and_pending_intent() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let mut request = fixture.request(&writer, Some(json!("fixture")))?;
    request.cutpoint = Some(Cutpoint::Intent);
    assert!(
        writer
            .submit_blocking(DbRequest::ConfigWrite(request))
            .is_err()
    );
    drop(writer);
    fs::write(
        fixture.paths.home().join("config.json"),
        "{\"operator\":\"edited\"}",
    )?;
    let writer = fixture.writer()?;
    assert_eq!(
        fs::read_to_string(fixture.paths.home().join("config.json"))?,
        "{\"operator\":\"edited\"}"
    );
    assert!(matches!(
        writer.submit_blocking(DbRequest::ConfigWrite(
            fixture.request(&writer, Some(json!("new")))?
        )),
        Err(storage::Error::StoreBusy)
    ));
    Ok(())
}

#[test]
fn model_batch_publishes_once_and_rejects_partial_validation() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let mut request = fixture.request(&writer, None)?;
    request.action = Action::Batch(vec![
        Edit {
            key: "models.codex.default.model".into(),
            value: Some(json!("synthetic-model")),
            host: None,
        },
        Edit {
            key: "models.codex.default.effort".into(),
            value: Some(json!("high")),
            host: None,
        },
    ]);
    let result = apply(&writer, request)?;
    assert_eq!(result["revision"], 1);
    let before = fs::read(fixture.paths.home().join("config.json"))?;
    let mut request = fixture.request(&writer, None)?;
    request.action = Action::Batch(vec![
        Edit {
            key: "models.codex.default.model".into(),
            value: Some(json!("changed-model")),
            host: None,
        },
        Edit {
            key: "context.codex.limit_pct".into(),
            value: Some(json!(99)),
            host: None,
        },
    ]);
    assert!(apply(&writer, request).is_err());
    assert_eq!(fs::read(fixture.paths.home().join("config.json"))?, before);
    let mut request = fixture.request(&writer, None)?;
    request.action = Action::Edit(Edit {
        key: "providers.example".into(),
        host: None,
        value: Some(
            json!({"id":"example","name":"Example","base_url":"https://example.invalid/v1","wire_api":"responses","headers":{},"models":[]}),
        ),
    });
    apply(&writer, request)?;
    assert_eq!(
        document::read(&fixture.paths.home().join("config.json")).map_err(|error| error.message)?["providers"]
            ["example"]["id"],
        "example"
    );
    Ok(())
}

#[test]
fn permission_change_confirms_audits_and_replays_once() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let mut request = fixture.request(&writer, None)?;
    request.action = Action::Permissions {
        id: "local".into(),
        mode: "unattended".into(),
        confirmation: None,
        apply: None,
    };
    let DbReply::ConfigWritten(result) = writer.submit_blocking(DbRequest::ConfigWrite(request))?
    else {
        return Err("unexpected reply".into());
    };
    assert_eq!(result.err().map(|e| e.code), Some("host_not_found".into()));
    fs::write(
        fixture.paths.home().join("config.json"),
        br#"{"self":"local","hosts":{"local":{}}}"#,
    )?;
    let mut request = fixture.request(&writer, None)?;
    request.action = Action::Permissions {
        id: "local".into(),
        mode: "unattended".into(),
        confirmation: None,
        apply: None,
    };
    let DbReply::ConfigWritten(result) = writer.submit_blocking(DbRequest::ConfigWrite(request))?
    else {
        return Err("unexpected reply".into());
    };
    assert_eq!(
        result.err().map(|e| e.code),
        Some("confirmation_required".into())
    );
    let mut request = fixture.request(&writer, None)?;
    let key = request.key.clone();
    let action = Action::Permissions {
        id: "local".into(),
        mode: "unattended".into(),
        confirmation: Some("unattended local".into()),
        apply: None,
    };
    request.action = action.clone();
    apply(&writer, request)?;
    let mut request = fixture.request(&writer, None)?;
    request.key = key;
    request.action = action;
    apply(&writer, request)?;
    let connection = rusqlite::Connection::open_with_flags(
        fixture.paths.database(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let count: i64 =
        connection.query_row("SELECT count(*) FROM permission_audit", [], |r| r.get(0))?;
    assert_eq!(count, 1);
    let phase: String =
        connection.query_row("SELECT phase FROM permission_notifications", [], |r| {
            r.get(0)
        })?;
    assert_eq!(phase, "pending");
    assert_eq!(
        Document::load(fixture.paths.home())
            .map_err(|e| e.message)?
            .raw["hosts"]["local"]["permissions"]["mode"],
        "unattended"
    );
    let mut request = fixture.request(&writer, None)?;
    request.authorization.inspect = InspectionScope::Unit("fixture-unit".into());
    request.action = Action::Permissions {
        id: "local".into(),
        mode: "ask".into(),
        confirmation: None,
        apply: None,
    };
    assert!(matches!(
        writer.submit_blocking(DbRequest::ConfigWrite(request)),
        Err(storage::Error::Refused)
    ));
    Ok(())
}

#[test]
fn permission_dry_run_and_notification_attempt_are_durable() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    fs::write(
        fixture.paths.home().join("config.json"),
        br#"{"self":"local","hosts":{"local":{}}}"#,
    )?;
    let before = fs::read(fixture.paths.home().join("config.json"))?;
    let mut request = fixture.request(&writer, None)?;
    request.dry_run = true;
    request.action = Action::Permissions {
        id: "local".into(),
        mode: "auto".into(),
        confirmation: None,
        apply: Some("idle".into()),
    };
    assert_eq!(apply(&writer, request)?["dry_run"], true);
    assert_eq!(fs::read(fixture.paths.home().join("config.json"))?, before);
    let mut request = fixture.request(&writer, None)?;
    request.action = Action::Permissions {
        id: "local".into(),
        mode: "auto".into(),
        confirmation: Some("auto local".into()),
        apply: Some("idle".into()),
    };
    apply(&writer, request)?;
    let DbReply::ConfigControlled(notice) = writer.submit_blocking(DbRequest::ConfigControl(
        super::super::control::Request::Notification,
    ))?
    else {
        return Err("unexpected reply".into());
    };
    assert!(
        notice["message"]
            .as_str()
            .is_some_and(|s| s.contains("Auto-review"))
    );
    let DbReply::ConfigControlled(notice) = writer.submit_blocking(DbRequest::ConfigControl(
        super::super::control::Request::Notification,
    ))?
    else {
        return Err("unexpected reply".into());
    };
    assert!(notice.is_null());
    Ok(())
}

#[test]
fn remote_publications_remain_retryable_until_exact_digest_acknowledgement() -> TestResult {
    let fixture = Fixture::new()?;
    fs::write(
        fixture.paths.home().join("config.json"),
        br#"{"self":"local","hosts":{"local":{},"box-b":{"ssh":"fixture-worker"}}}"#,
    )?;
    let writer = fixture.writer()?;
    let mut request = fixture.request(&writer, None)?;
    request.action = Action::Push {
        host: Some("box-b".into()),
    };
    let DbReply::ConfigWritten(result) = writer.submit_blocking(DbRequest::ConfigWrite(request))?
    else {
        return Err("writer reply".into());
    };
    assert_eq!(result.err().map(|e| e.code), Some("partial".into()));
    let DbReply::ConfigControlled(rows) = writer.submit_blocking(DbRequest::ConfigControl(
        super::super::control::Request::PendingPush,
    ))?
    else {
        return Err("pending reply".into());
    };
    let row = rows
        .as_array()
        .and_then(|r| r.first())
        .ok_or("pending push missing")?;
    let body: Value = serde_json::from_str(row["body"].as_str().ok_or("body missing")?)?;
    assert!(body["publication"]["revision"].as_u64().is_some());
    writer.submit_blocking(DbRequest::ConfigControl(
        super::super::control::Request::PushAcknowledged {
            host: "box-b".into(),
            digest: "wrong".into(),
        },
    ))?;
    let DbReply::ConfigControlled(rows) = writer.submit_blocking(DbRequest::ConfigControl(
        super::super::control::Request::PendingPush,
    ))?
    else {
        return Err("pending reply".into());
    };
    assert_eq!(rows.as_array().ok_or("pending array")?.len(), 1);
    writer.submit_blocking(DbRequest::ConfigControl(
        super::super::control::Request::PushAcknowledged {
            host: "box-b".into(),
            digest: body["digest"].as_str().ok_or("digest missing")?.into(),
        },
    ))?;
    let DbReply::ConfigControlled(rows) = writer.submit_blocking(DbRequest::ConfigControl(
        super::super::control::Request::PendingPush,
    ))?
    else {
        return Err("pending reply".into());
    };
    assert_eq!(rows, json!([]));
    Ok(())
}

#[test]
fn framework_publication_recovers_once_and_replays_with_current_policy() -> TestResult {
    use crate::framework::{
        jobs,
        publish::{Directory, File, Publication},
    };
    for cutpoint in [
        Cutpoint::Intent,
        Cutpoint::ConfigPublished,
        Cutpoint::Published,
    ] {
        let fixture = Fixture::new()?;
        let writer = fixture.writer()?;
        let manifest = json!({"api":1,"name":"sample","version":"0.1.0","summary":"Synthetic framework","requires_core":">=1.0,<2"});
        let directory = Directory {
            path: fixture.paths.home().join("frameworks/sample"),
            files: std::collections::BTreeMap::from([(
                "framework.json".into(),
                File {
                    bytes: serde_json::to_vec(&manifest)?,
                    executable: false,
                },
            )]),
        };
        let publication = Publication {
            input: json!({"command":"framework new","name":"sample"}),
            command: "framework new".into(),
            directories: vec![directory.clone()],
            chain: Vec::new(),
            select: None,
            host: None,
            result: json!({"path":directory.path}),
        };
        let mut request = fixture.request(&writer, None)?;
        request.action = Action::Framework(publication.clone());
        request.dry_run = true;
        assert_eq!(apply(&writer, request)?["dry_run"], true);
        assert!(!directory.path.exists());
        let mut request = fixture.request(&writer, None)?;
        let key = request.key.clone();
        request.action = Action::Framework(publication.clone());
        request.cutpoint = Some(cutpoint);
        assert!(matches!(
            writer.submit_blocking(DbRequest::ConfigWrite(request)),
            Err(storage::Error::Closed)
        ));
        drop(writer);
        let writer = fixture.writer()?;
        assert_eq!(
            fs::read(directory.path.join("framework.json"))?,
            directory.files["framework.json"].bytes
        );
        let DbReply::Framework(jobs::Reply::Policy(policy)) =
            writer.submit_blocking(DbRequest::Framework(jobs::Request::Policy))?
        else {
            return Err("policy".into());
        };
        assert_eq!(policy, 1);
        let mut retry = fixture.request(&writer, None)?;
        retry.key = key;
        retry.authorization.policy_revision = policy;
        retry.action = Action::Framework(publication);
        assert_eq!(apply(&writer, retry)?["revision"], 1);
        let DbReply::Framework(jobs::Reply::Policy(after)) =
            writer.submit_blocking(DbRequest::Framework(jobs::Request::Policy))?
        else {
            return Err("policy".into());
        };
        assert_eq!(after, policy);
    }
    Ok(())
}
