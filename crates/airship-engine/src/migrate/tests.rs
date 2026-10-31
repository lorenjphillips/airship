use super::*;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Home(PathBuf);

impl Home {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let home = Self(std::env::temp_dir().join(format!(
            "airship-migrate-{}",
            crate::operations::random_hex(16)?
        )));
        fs::create_dir(&home.0)?;
        Ok(home)
    }

    fn fixture() -> Result<Self, Box<dyn std::error::Error>> {
        let home = Self::new()?;
        copy(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy/stopped"),
            &home.0,
        )?;
        Ok(home)
    }

    fn write(&self, relative: &str, value: Value) -> TestResult {
        let path = self.0.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, serde_json::to_vec(&value)?)?;
        Ok(())
    }

    fn check(&self) -> Result<Check, Box<dyn std::error::Error>> {
        Ok(inventory_check(&self.0, fs::metadata(&self.0)?.uid()))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy(source: &Path, target: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let destination = target.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir(&destination)?;
            copy(&entry.path(), &destination)?;
        } else {
            fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

fn blocked(report: &Check, reason: &str, source: &str) -> bool {
    report
        .blockers
        .iter()
        .any(|blocker| blocker.reason == reason && blocker.source == source)
}

type SnapshotEntry = (PathBuf, u32, Vec<u8>);

fn snapshot(home: &Path) -> Result<Vec<SnapshotEntry>, Box<dyn std::error::Error>> {
    fn visit(root: &Path, path: &Path, entries: &mut Vec<SnapshotEntry>) -> TestResult {
        let metadata = fs::symlink_metadata(path)?;
        entries.push((
            path.strip_prefix(root)?.to_owned(),
            metadata.mode(),
            if metadata.is_file() {
                fs::read(path)?
            } else {
                Vec::new()
            },
        ));
        if metadata.is_dir() {
            for entry in fs::read_dir(path)? {
                visit(root, &entry?.path(), entries)?;
            }
        }
        Ok(())
    }
    let mut entries = Vec::new();
    visit(home, home, &mut entries)?;
    entries.sort();
    Ok(entries)
}

#[test]
fn reference_fixture_inventory_preserves_bytes_modes_session_and_queue_order() -> TestResult {
    let home = Home::fixture()?;
    fs::set_permissions(&home.0, fs::Permissions::from_mode(0o750))?;
    let before = snapshot(&home.0)?;
    let report = home.check()?;
    assert!(!report.eligible);
    assert_eq!(report.plan.authoritative_json.len(), 8);
    assert_eq!(report.plan.units.len(), 1);
    assert_eq!(
        report.plan.units[0].session_id.as_deref(),
        Some("session-kept")
    );
    assert!(!report.plan.units[0].stop_verified);
    assert!(blocked(
        &report,
        "unit_stop_unverified",
        "state/sample.json"
    ));
    assert!(
        !report
            .blockers
            .iter()
            .any(|blocker| blocker.reason == "uncertain_delivery")
    );
    for record in &report.plan.authoritative_json {
        let bytes = fs::read(home.0.join(&record.path))?;
        assert_eq!(record.bytes, bytes.len() as u64);
        assert_eq!(record.sha256, crate::operations::hash(&bytes));
    }
    let rendered = serde_json::to_string(&report)?;
    assert!(!rendered.contains("Keep exact text?"));
    assert!(!rendered.contains("first queued body"));
    assert_eq!(snapshot(&home.0)?, before);
    assert!(!home.0.join("engine.json").exists());
    assert!(!home.0.join("run").exists());
    assert_eq!(report, home.check()?);
    Ok(())
}

#[test]
fn empty_home_and_manifest_claims_never_prove_writer_absence() -> TestResult {
    let home = Home::new()?;
    home.write("install.json", json!({"scheduler":false,"outside":[]}))?;
    let before = snapshot(&home.0)?;
    let report = home.check()?;
    assert_eq!(report.plan.writer_entrypoints.len(), 13);
    for writer in &report.plan.writer_entrypoints {
        assert!(!writer.absence_verified);
        assert!(blocked(
            &report,
            "writer_absence_unverified",
            writer.category
        ));
    }
    assert_eq!(report.blockers.len(), 13);
    assert!(!report.eligible);
    assert_eq!(snapshot(&home.0)?, before);
    Ok(())
}

#[test]
fn missing_home_and_relative_home_do_not_create_directories() -> TestResult {
    let home = Home::new()?;
    let uid = fs::metadata(&home.0)?.uid();
    let missing = home.0.join("absent");
    assert!(blocked(&check(&missing, uid), "legacy_home_missing", "."));
    assert!(!missing.exists());
    assert!(blocked(
        &check(Path::new("relative"), uid),
        "invalid_home",
        "."
    ));
    assert!(blocked(
        &check(&home.0, uid.saturating_add(1)),
        "invalid_home",
        "."
    ));
    Ok(())
}

#[test]
fn corrupt_authoritative_json_never_becomes_an_empty_default() -> TestResult {
    for relative in [
        "config.json",
        "install.json",
        "state/sample.json",
        "decisions/d-000000000001.json",
        "history/h-000000000001.json",
        "state/framework/check.json",
    ] {
        let home = Home::new()?;
        home.write(relative, json!({}))?;
        fs::write(home.0.join(relative), b"{invalid")?;
        let report = home.check()?;
        assert!(blocked(&report, "corrupt_legacy_record", relative));
        assert!(report.plan.authoritative_json.is_empty());
    }
    let home = Home::new()?;
    home.write("config.json", json!([]))?;
    home.write("state/framework/check.json", json!(["variable", 1]))?;
    let report = home.check()?;
    assert!(blocked(&report, "invalid_legacy_record", "config.json"));
    assert!(!blocked(
        &report,
        "invalid_legacy_record",
        "state/framework/check.json"
    ));
    Ok(())
}

#[test]
fn terminal_move_states_are_distinguished_from_active_and_unknown_states() -> TestResult {
    for (side, states) in [
        ("src", vec!["released", "cancelled", "rolled_back"]),
        ("dst", vec!["committed", "aborted", "expired"]),
    ] {
        let home = Home::new()?;
        let relative = format!("moves/m-synthetic.{side}.json");
        for state in states {
            home.write(&relative, json!({"state":state}))?;
            assert!(!blocked(
                &home.check()?,
                "active_or_unrecognized_move",
                &relative
            ));
        }
        for state in ["frozen", "starting", "unrecognized", "live"] {
            home.write(&relative, json!({"state":state}))?;
            assert!(blocked(
                &home.check()?,
                "active_or_unrecognized_move",
                &relative
            ));
        }
    }
    let home = Home::new()?;
    home.write("state/sample.json", json!({"move":{"id":"m-synthetic"}}))?;
    assert!(blocked(&home.check()?, "active_move", "state/sample.json"));
    Ok(())
}

#[test]
fn claims_and_terminal_and_hook_uncertainty_block_independently() -> TestResult {
    for value in [
        json!({"delivery_claim":{"token":"synthetic","at":0}}),
        json!({"hook_delivery_pending":true}),
        json!({"hook_delivery_attempt":{"phase":"intent"}}),
        json!({"outbox":[{"id":"q-a","text":"body","status":"delivering"}]}),
        json!({"outbox":[{"id":"q-a","text":"body","status":"delivery_unknown"}]}),
    ] {
        let home = Home::new()?;
        home.write("state/sample.json", value)?;
        assert!(blocked(
            &home.check()?,
            "uncertain_delivery",
            "state/sample.json"
        ));
    }
    for extra in [
        json!({"status":"delivery_unknown"}),
        json!({"status":"moving","moving_from_status":"delivery_unknown"}),
        json!({"status":"answered","delivery":"hook","delivery_pending":true}),
        json!({"status":"answered","delivery_attempt":{"at":0}}),
    ] {
        let home = Home::new()?;
        let mut decision = json!({"id":"d-000000000001","delivered":false});
        if let Some(fields) = extra.as_object() {
            for (key, value) in fields {
                decision[key] = value.clone();
            }
        }
        home.write("decisions/d-000000000001.json", decision)?;
        assert!(blocked(
            &home.check()?,
            "uncertain_delivery",
            "decisions/d-000000000001.json"
        ));
    }
    Ok(())
}

#[test]
fn queue_shapes_duplicates_and_limits_have_specific_blockers() -> TestResult {
    let home = Home::new()?;
    for value in [
        json!({"outbox":{}}),
        json!({"outbox":[42]}),
        json!({"outbox":[{"status":"future"}]}),
        json!({"outbox":vec!["message";21]}),
    ] {
        home.write("state/sample.json", value)?;
        assert!(blocked(
            &home.check()?,
            "invalid_queue",
            "state/sample.json"
        ));
    }
    home.write(
        "state/sample.json",
        json!({"outbox":[{"id":"q-same"},{"id":"q-same"}]}),
    )?;
    assert!(blocked(
        &home.check()?,
        "duplicate_queue_id",
        "state/sample.json"
    ));
    home.write(
        "state/sample.json",
        json!({"outbox":["legacy string",{"id":"q-next","status":"pending"}]}),
    )?;
    assert!(!blocked(
        &home.check()?,
        "invalid_queue",
        "state/sample.json"
    ));
    Ok(())
}

#[test]
fn scheduler_manifest_entries_are_reported_without_outside_home_reads_or_effects() -> TestResult {
    let home = Home::new()?;
    home.write("install.json", json!({"scheduler":true,"outside":[
        {"kind":"launchd","label":"synthetic.tick","path":"/fixture/not-readable/tick.plist","digest":"synthetic-digest"},
        {"kind":"systemd","label":"synthetic.timer","path":"/fixture/not-readable/tick.timer"},
        {"kind":"cron","label":"synthetic-cron"},
        {"kind":"file","path":"/fixture/not-readable/unrelated"}
    ]}))?;
    let before = snapshot(&home.0)?;
    let report = home.check()?;
    assert_eq!(report.plan.owned_schedulers.len(), 3);
    assert!(
        report
            .plan
            .owned_schedulers
            .iter()
            .all(|entry| !entry.ownership_verified)
    );
    assert_eq!(
        report.plan.owned_schedulers[0].recorded_digest.as_deref(),
        Some("synthetic-digest")
    );
    assert!(blocked(
        &report,
        "legacy_scheduler_configured",
        "install.json"
    ));
    assert!(blocked(
        &report,
        "legacy_scheduler_entry_unverified",
        "install.json"
    ));
    assert_eq!(snapshot(&home.0)?, before);
    Ok(())
}

#[test]
fn symlinks_hardlinks_and_special_files_are_not_authoritative_inputs() -> TestResult {
    let home = Home::new()?;
    let outside = Home::new()?;
    outside.write("secret.json", json!({"private":"outside fixture bytes"}))?;
    symlink(&outside.0, home.0.join("decisions"))?;
    symlink(outside.0.join("secret.json"), home.0.join("config.json"))?;
    let report = home.check()?;
    assert!(blocked(&report, "invalid_legacy_directory", "decisions"));
    assert!(blocked(&report, "invalid_legacy_file", "config.json"));
    assert!(report.plan.authoritative_json.is_empty());
    let linked = Home::new()?;
    fs::hard_link(outside.0.join("secret.json"), linked.0.join("config.json"))?;
    assert!(blocked(
        &linked.check()?,
        "invalid_legacy_file",
        "config.json"
    ));
    let fifo = Home::new()?;
    nix::unistd::mkfifo(&fifo.0.join("config.json"), nix::sys::stat::Mode::S_IRUSR)?;
    assert!(blocked(
        &fifo.check()?,
        "invalid_legacy_file",
        "config.json"
    ));
    Ok(())
}

#[test]
fn oversized_records_and_directory_depth_stop_with_bounded_inventory() -> TestResult {
    let home = Home::new()?;
    let file = fs::File::create(home.0.join("config.json"))?;
    file.set_len(8 * 1024 * 1024 + 1)?;
    assert!(blocked(&home.check()?, "inventory_limit", "config.json"));
    let relative = format!("state/{}/record.json", vec!["nested"; 18].join("/"));
    home.write(&relative, json!({}))?;
    assert!(
        home.check()?
            .blockers
            .iter()
            .any(|blocker| blocker.reason == "inventory_limit"
                && blocker.source.starts_with("state/"))
    );
    Ok(())
}
