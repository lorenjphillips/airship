use super::*;
use airship_engine::moves::{Binding, Driver, Phase};

fn session_unit(runtime: &str) -> Result<airship_engine::units::Unit, serde_json::Error> {
    serde_json::from_value(json!({
        "id":"u-session", "name":"session", "host":"local",
        "launch_id":"source-launch", "session_id":"source-session", "pane":"%1",
        "phase":"live", "revision":1, "started":1000, "operation_id":"op-source",
        "spec":{
            "role":"agent", "runtime":runtime, "cwd":"/fixture/work",
            "permissions":"unattended", "framework":"none", "tags":{},
            "capabilities":[], "oneshot":false,
            "launch":{
                "unit":"session", "cwd":"/fixture/work", "unit_dir":"/fixture/unit",
                "mode":"tui", "permission":"unattended", "allow":[],
                "extra_dirs":[], "env":{}
            }
        }
    }))
}

#[test]
fn move_allocation_uses_each_native_adapter_for_fresh_and_handoff() -> Result<(), ErrorRecord> {
    use airship_engine::runtimes::{Runtime, claude, codex};
    let adapters: [(&str, Box<dyn Runtime>); 2] = [
        (
            "claude",
            Box::new(claude::Claude {
                capabilities: Default::default(),
                efforts: vec![],
                effort_source: claude::EffortSource::Explicit,
                hook_command: vec![],
                statusline_settings: Value::Null,
            }),
        ),
        ("codex", Box::new(codex::Codex::default())),
    ];
    let mut failures = vec![];
    for (name, adapter) in adapters {
        let saved = session_unit(name).map_err(|failure| error("internal", failure.to_string()))?;
        for strategy in ["fresh", "handoff"] {
            let allocated = std::cell::RefCell::new(None);
            let calls = std::cell::Cell::new(0);
            let selected = allocate_destination_session(&saved, strategy, || {
                calls.set(calls.get() + 1);
                let session = adapter.allocate_session().map_err(adapter_error)?;
                allocated.replace(Some(session.clone()));
                Ok(session)
            })?;
            if calls.get() != 1 || allocated.into_inner() != Some(selected.clone()) {
                failures.push(format!(
                    "{name} {strategy} did not use its adapter allocation"
                ));
            }
            assert_ne!(selected, saved.session_id);
            if selected.is_some() != (name == "claude") {
                failures.push(format!(
                    "{name} {strategy} changed its optional ID semantics"
                ));
            }
            let persisted = json!({"destination_session_id":selected,"strategy":strategy});
            assert_eq!(
                destination_session(&persisted, saved.session_id.as_deref(), false),
                selected,
                "{name} {strategy} must retain its allocated optional ID",
            );
        }
        let exact = allocate_destination_session(&saved, "resume", || {
            Err(error("internal", "exact resume must not allocate"))
        })?;
        assert_eq!(exact, saved.session_id);
    }
    assert!(failures.is_empty(), "{}", failures.join("; "));
    Ok(())
}

#[test]
fn move_destination_preserves_explicit_absence_and_exact_source_identity() {
    for strategy in ["fresh", "handoff"] {
        for allocated in [None, Some("destination-session")] {
            let persisted = json!({"strategy":strategy,"destination_session_id":allocated});
            assert_eq!(
                destination_session(&persisted, Some("source-session"), false).as_deref(),
                allocated,
            );
            assert_eq!(
                destination_session(&persisted, Some("source-session"), true).as_deref(),
                Some("source-session"),
            );
        }
    }
}

#[test]
fn permission_modes_accept_normalized_and_legacy_host_documents() {
    assert_eq!(permission_mode(&json!({"mode":"unattended"})), "unattended");
    assert_eq!(permission_mode(&json!("auto")), "auto");
    assert_eq!(permission_mode(&Value::Null), "ask");
}

#[test]
fn destination_environment_replaces_source_account_and_runtime_paths() {
    let mut source = BTreeMap::from([
        ("HOME".into(), "/source-home".into()),
        ("USER".into(), "source-user".into()),
        ("PATH".into(), "/source-home/bin".into()),
        (
            "CLAUDE_CONFIG_DIR".into(),
            "/source-home/private-runtime".into(),
        ),
        ("GEMINI_HOME".into(), "/source-home/antigravity".into()),
        ("TMPDIR".into(), "/source-temporary".into()),
        ("AIRSHIP_ACCOUNT".into(), "claude:work".into()),
        ("PROJECT_FILE".into(), "/source-work/file".into()),
    ]);
    let destination = BTreeMap::from([
        ("HOME".into(), "/destination-home".into()),
        ("USER".into(), "destination-user".into()),
        ("PATH".into(), "/destination-home/bin:/usr/bin".into()),
        ("CODEX_HOME".into(), "/destination-home/runtime".into()),
        ("GEMINI_HOME".into(), "/destination-home/antigravity".into()),
    ]);
    destination_environment(&mut source, &destination);
    for (key, value) in &destination {
        assert_eq!(source.get(key), Some(value));
    }
    assert!(!source.contains_key("CLAUDE_CONFIG_DIR"));
    assert!(!source.contains_key("TMPDIR"));
    assert!(!source.contains_key("AIRSHIP_ACCOUNT"));
    assert_eq!(source["PROJECT_FILE"], "/source-work/file");
}

#[test]
fn rollback_outcome_points_to_the_restored_source_session() -> Result<(), ErrorRecord> {
    let mut source = record(State::RolledBack);
    source.spec = json!({"session_id":"original-native-session"});
    let mut destination = record(State::Aborted);
    destination.name = "renamed-destination".into();
    destination.session_id = Some("unverified-destination-session".into());
    let data = outcome(
        &View {
            source: Some(source),
            destination: Some(destination),
            attempts: Vec::new(),
            events: Vec::new(),
        },
        false,
    )?;
    assert_eq!(data["target"], "host-source:sample");
    assert_eq!(data["session_id"], "original-native-session");
    assert_eq!(data["outcome"], "rolled_back");
    Ok(())
}

#[test]
fn move_futures_fit_the_stack_budget() {
    fn size<'a, F: std::future::Future>(
        _: impl FnOnce(&'a Service, &'a mut VerifiedCaller, &'a Invocation) -> F,
    ) -> usize {
        std::mem::size_of::<F>()
    }
    fn record_size<'a, F: std::future::Future>(
        _: impl FnOnce(&'a Service, &'a Record) -> F,
    ) -> usize {
        std::mem::size_of::<F>()
    }
    fn effect_size<'a, F: std::future::Future>(
        _: impl FnOnce(&'a Service, &'a Record, &'a moves::Step) -> F,
    ) -> usize {
        std::mem::size_of::<F>()
    }
    let sizes = [
        ("preflight", size(preflight)),
        ("inspection", size(inspect_preflight)),
        ("admission", size(|s, c, i| admit_move(s, c, i, None, None))),
        (
            "planned",
            size(|s, c, i| mutate_planned(s, c, i, None, None)),
        ),
        ("dispatch", size(|s, c, i| dispatch(s, c, i, None, None))),
        (
            "request",
            size(|s, c, i| dispatch_request(s, c, i, None, None)),
        ),
        ("mutate", size(|s, c, i| mutate(s, c, i, None))),
        (
            "host_operation",
            size(|s, c, i| host_operation(s, c, i, None)),
        ),
        ("precopy", record_size(precopy)),
        ("transfer", record_size(transfer)),
        (
            "effect",
            effect_size(|s, r, step| effect(s, r, r, step, false)),
        ),
        (
            "verify",
            effect_size(|s, r, step| verify_destination(s, r, r, step)),
        ),
        ("advance", record_size(|s, r| advance(s, &r.binding.id))),
        (
            "destination",
            record_size(|s, r| advance_destination(s, &r.binding.id, r.clone(), r.clone())),
        ),
        ("poll", record_size(|s, _| poll(s))),
        (
            "remote_data",
            record_size(|s, r| remote_data(s, r, CommandId::InternalMoveRecv, Value::Null, None)),
        ),
    ];
    for (name, bytes) in sizes {
        println!("{name}: {bytes} bytes");
    }
    for (name, bytes) in sizes {
        assert!(bytes < 32 * 1024, "{name} future uses {bytes} bytes");
    }
}
pub(super) fn record(state: State) -> Record {
    Record {
        binding: Binding {
            id: "mv-20300101T000000-sample-abcd".into(),
            unit: "u-sample".into(),
            source: "host-source".into(),
            destination: "host-destination".into(),
            source_generation: "generation-source".into(),
            destination_generation: "generation-destination".into(),
            source_launch: "launch-source".into(),
        },
        role: state.role(),
        state,
        phase: Phase::Freeze,
        name: "sample".into(),
        revision: 1,
        driver: Driver {
            host: "host-driver".into(),
            operation: "op-sample".into(),
            service_generation: "generation-driver".into(),
            epoch: 1,
            beat: 1000,
        },
        spec: Value::Null,
        report: json!({"verdict":"ok"}),
        freeze: None,
        manifest_sha256: None,
        fence: None,
        destination_launch: None,
        verified_launch: None,
        session_id: None,
        wait_reason: None,
        created: 1000,
        updated: 1000,
        expires: None,
        failed_phase: None,
        error: None,
        hint: None,
    }
}

fn invocation(arguments: Value) -> Invocation {
    Invocation {
        command: CommandId::MoveLs,
        arguments: arguments.as_object().cloned().unwrap_or_default(),
        options: Default::default(),
    }
}

#[test]
fn precopy_batches_use_the_bounded_bulk_plan() -> Result<(), Box<dyn std::error::Error>> {
    use airship_engine::transport::move_scope::Chunk;
    let chunks: Vec<_> = (0..airship_engine::moves::transfer::BATCH_BLOCKS)
        .map(|_| {
            let bytes = vec![255; 128 * 1024];
            Chunk {
                offset: 0,
                total: bytes.len() as u64,
                sha256: airship_engine::operations::hash(&bytes),
                bytes,
            }
        })
        .collect();
    let body = serde_json::to_string(&json!({"precopy":true,"chunks":chunks}))?;
    assert!(body.len() > 1024 * 1024);
    assert!(airship_protocol::ipc::bulk::Plan::new(json!({"body":body}))?.is_some());
    Ok(())
}

#[test]
fn move_rows_retain_source_identity_across_reused_names() {
    let mut original = record(State::RolledBack);
    original.name = "shared-name".into();
    original.binding.unit = "original-unit".into();
    let mut replacement = original.clone();
    replacement.binding.id = "replacement-move".into();
    replacement.binding.unit = "replacement-unit".into();
    let original_row = row(&original);
    let replacement_row = row(&replacement);
    assert_eq!(original_row["unit"], replacement_row["unit"]);
    assert_eq!(original_row["unit_id"], "original-unit");
    assert_eq!(replacement_row["unit_id"], "replacement-unit");
    assert_eq!(
        show(
            &original.binding.id,
            View {
                source: Some(original.clone()),
                destination: None,
                attempts: vec![],
                events: vec![]
            }
        )["src_record"]["binding"]["unit"],
        original_row["unit_id"]
    );
}

#[test]
fn same_host_roles_are_one_row_and_cancelled_failure_retains_its_remedy() {
    let mut source = record(State::Cancelled);
    source.failed_phase = Some(Phase::Snapshot);
    source.error = Some("export did not complete".into());
    source.hint = Some("retry with a new move".into());
    let data = listing(
        vec![source, record(State::Reserved)],
        &invocation(json!({})),
        1001,
    );
    assert_eq!(data["moves"].as_array().map(Vec::len), Some(1));
    assert_eq!(data["moves"][0]["state"], "rolled_back");
    assert_eq!(data["moves"][0]["error"], "export did not complete");
    assert_eq!(data["moves"][0]["hint"], "retry with a new move");
}

#[test]
fn rolled_back_attention_expires_but_unresolved_frozen_remains_visible() {
    assert_eq!(
        listing(
            vec![record(State::RolledBack)],
            &invocation(json!({})),
            1601
        ),
        json!({"moves":[]})
    );
    let mut frozen = record(State::Committing);
    frozen.failed_phase = Some(Phase::Verify);
    let data = listing(vec![frozen], &invocation(json!({"attention":true})), 100000);
    assert_eq!(data["moves"][0]["state"], "frozen");
    assert_eq!(
        listing(
            vec![record(State::Released)],
            &invocation(json!({"recent":true})),
            1601
        )["moves"][0]["state"],
        "done"
    );
}

#[test]
fn show_reports_authoritative_records_without_inventing_workspace_recovery() {
    let source = record(State::Quiescing);
    let view = View {
        source: Some(source),
        destination: None,
        attempts: vec![],
        events: vec![],
    };
    let data = show("mv-sample", view);
    assert_eq!(data["src_record"]["state"], "quiescing");
    assert_eq!(data["dst_record"], Value::Null);
    assert_eq!(data["report"]["verdict"], "ok");
    assert_eq!(
        data["recovery"][0]["command"],
        "airship move resume mv-sample"
    );
}

#[tokio::test]
async fn move_process_check_rejects_a_changed_or_closed_source() -> units::start_tests::TestResult {
    use crate::service::units::{
        completion_tests::{launch_with, transition},
        start_tests::{Fixture, failure, service},
    };

    let fixture = Fixture::new()?;
    let service = service(&fixture.0).await?;
    let started = launch_with(&service, "sample", None, 41, |_| {}).await?;
    let saved = unit(&service, &started.id).await.map_err(failure)?;
    assert_eq!(move_root(&service, &saved).await.map_err(failure)?.pid, 41);
    airship_engine::units::request(
        &service.writer,
        airship_engine::units::Request::Transition {
            unit: saved.id.clone(),
            operation: saved.operation_id.clone(),
            phase: "live".into(),
            diagnostic: Some("changed".into()),
        },
    )
    .await?;
    assert_eq!(move_root(&service, &saved).await.map_err(failure)?.pid, 41);
    let current = unit(&service, &started.id).await.map_err(failure)?;
    let mut changed = current.clone();
    changed.conversation_revision += 1;
    assert_eq!(
        move_root(&service, &changed).await.map_err(failure)?.pid,
        41
    );
    let other = launch_with(&service, "other", None, 42, |_| {}).await?;
    let mut stale = current.clone();
    stale.launch_id = other.launch_id;
    assert!(
        move_root(&service, &stale)
            .await
            .is_err_and(|error| error.code == "preflight_failed")
    );
    transition(&service, &current, "closed").await?;
    assert!(
        move_root(&service, &current)
            .await
            .is_err_and(|error| error.code == "preflight_failed")
    );
    Ok(())
}

#[tokio::test]
async fn abort_freezes_when_a_closed_launch_has_no_matching_current_unit()
-> units::start_tests::TestResult {
    use crate::service::units::{
        completion_tests::{begin, transition},
        start_tests::{Fixture, service},
    };

    let fixture = Fixture::new()?;
    let service = service(&fixture.0).await?;
    let old = begin(&service, "sample", None, |_| {}).await?;
    transition(&service, &old, "closed").await?;
    let current = begin(&service, "sample", None, |_| {}).await?;
    let mut destination = record(State::Starting);
    destination.binding.unit = current.id;
    destination.destination_launch = Some(old.launch_id);
    assert!(
        abort_local(&service, &destination)
            .await
            .is_err_and(|error| error.code == "move_frozen")
    );
    Ok(())
}
