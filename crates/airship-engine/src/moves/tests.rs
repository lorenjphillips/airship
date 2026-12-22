#[path = "continuation_tests.rs"]
mod continuation;

#[path = "trust_tests.rs"]
mod trust;

use super::*;
use crate::moves::recovery::{Action, Peer};
use rusqlite::{Connection, params};
use serde_json::json;

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

#[test]
fn move_readiness_preserves_draft_after_authenticated_rollout_turn_end() -> TestResult {
    use crate::host::process::{NativeStartIdentity, ProcessIdentity};
    use crate::runtimes::{OpenFile, ReadAdapter, ReadInput};
    use std::os::unix::fs::MetadataExt;

    let root = std::env::temp_dir().join(format!(
        "airship-move-rollout-{}",
        crate::operations::random_hex(8)?
    ));
    std::fs::create_dir_all(root.join("sessions"))?;
    let root = root.canonicalize()?;
    let session = "87654321-4321-4321-8321-123456789abc";
    let transcript = root
        .join("sessions")
        .join(format!("rollout-{session}.jsonl"));
    let records = [
        json!({"type":"session_meta","payload":{"id":session,"cwd":root,"source":"cli"}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Synthetic turn ended"}}),
    ];
    std::fs::write(&transcript, format!("{}\n{}\n", records[0], records[1]))?;
    let metadata = std::fs::metadata(&transcript)?;
    let processes = [ProcessIdentity {
        boot_id: "synthetic-boot".into(),
        pid: 77,
        start: NativeStartIdentity::LinuxTicks(1),
        uid: 1000,
    }];
    let opened = [OpenFile {
        process: processes[0].clone(),
        path: transcript,
        device: metadata.dev(),
        inode: metadata.ino(),
    }];
    let input = ReadInput {
        config: &root,
        cwd: &root,
        launch: "synthetic-launch",
        pane: "%1",
        pane_pid: 77,
        processes: &processes,
        opened: &opened,
        expected_session: Some(session),
        frame: "› \u{1b}[2mTry a synthetic prompt\u{1b}[0m",
        running: true,
        recent: true,
        now: 1000,
        state: &Value::Null,
    };
    let mut reader = ReadAdapter::Codex.reader(Some(session));
    let turn = reader.poll(&input);
    assert!(turn.complete && !turn.reconciliation);
    assert_eq!(turn.observation.session_id.as_deref(), Some(session));
    assert_eq!(turn.observation.turn_active, Some(false));
    let state = json!({"complete":turn.complete,"observation":turn.observation});
    let input = ReadInput {
        state: &state,
        ..input
    };
    assert_eq!(
        ReadAdapter::Codex.session_ref(&input)?.id.as_deref(),
        Some(session)
    );
    for frame in [
        input.frame,
        "› \x1b[2mAsk Codex to do anything\x1b[0m\n\n  fixture-model xhigh · /fixture/workspace\n  ? for shortcuts",
        "\x1b[1m›\x1b[0m \x1b[2mAsk Codex to do anything\x1b[0m\n\n  \x1b[38;5;223mfixture-model xhigh\x1b[39m · \x1b[38;5;151m~/workspace\x1b[39m · \x1b[38;5;225mReturn FIXTURE…\n\x1b[39m  \x1b[1m?\x1b[0m for shortcuts     ⚠ \x1b[38;5;179m3 warnings\x1b[39m · \x1b[1mf2\x1b[0m to view",
        "› \x1b[2mTry a synthetic prompt\n› continued placeholder\x1b[0m\n\n  ? for shortcuts",
    ] {
        assert!(ReadAdapter::Codex.move_ready(&ReadInput { frame, ..input })?);
    }
    for frame in [
        "› unsent draft",
        "› \n  unsent continuation\n? for shortcuts",
        "› Ask Codex to do anything\n\n  fixture-model xhigh · /fixture/workspace\n  ? for shortcuts",
        "› \x1b[2mAsk Codex to do anything\x1b[0m\n  unsent continuation\n\n  fixture-model xhigh · /fixture/workspace\n  ? for shortcuts",
        "› unsent draft\n\n  fixture-model xhigh · ~/workspace · Return FIXTURE…\n  ? for shortcuts     ⚠ 3 warnings · f2 to view",
        "› \n  fixture-model xhigh · ~/workspace · Return FIXTURE…\n  ? for shortcuts\n\n  fixture-model xhigh · ~/workspace · Return FIXTURE…\n  ? for shortcuts     ⚠ 3 warnings · f2 to view",
    ] {
        let failure = ReadAdapter::Codex
            .move_ready(&ReadInput { frame, ..input })
            .err()
            .ok_or("authenticated turn end must retain the unsent composer draft")?;
        assert_eq!(
            failure.message,
            "move waits for unsent text in the runtime input box"
        );
        assert_eq!(failure.code, "draft_in_input");
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn move_readiness_uses_bound_native_idle_and_retains_busy_draft_and_dialog_gates() -> TestResult {
    use crate::host::process::{NativeStartIdentity, ProcessIdentity};
    use crate::runtimes::{ReadAdapter, ReadInput};
    use std::path::Path;

    let root = std::env::temp_dir().join(format!(
        "airship-move-readiness-{}",
        crate::operations::random_hex(8)?
    ));
    std::fs::create_dir(&root)?;
    std::fs::create_dir(root.join("sessions"))?;
    let processes = [
        ProcessIdentity {
            boot_id: "synthetic-boot".into(),
            pid: 77,
            start: NativeStartIdentity::LinuxTicks(1),
            uid: 1000,
        },
        ProcessIdentity {
            boot_id: "synthetic-boot".into(),
            pid: 78,
            start: NativeStartIdentity::LinuxTicks(2),
            uid: 1000,
        },
    ];
    let session = "87654321-4321-4321-8321-123456789abc";
    let path = root.join("sessions/77.json");
    std::fs::write(
        root.join("sessions/78.json"),
        serde_json::to_vec(
            &json!({"pid":78,"sessionId":"synthetic-subagent","status":"busy","tmux":{"pane":"%1"}}),
        )?,
    )?;
    let mut record = json!({"pid":77,"sessionId":session,"status":"idle","tmux":{"pane":"%1"}});
    let ready = |frame: &str| {
        ReadAdapter::Claude.move_ready(&ReadInput {
            config: &root,
            cwd: Path::new("synthetic-workspace"),
            launch: "synthetic-launch",
            pane: "%1",
            pane_pid: 77,
            processes: &processes,
            opened: &[],
            expected_session: Some(session),
            frame,
            running: true,
            recent: true,
            now: 1000,
            state: &Value::Null,
        })
    };
    let frame =
        "❯ earlier input\n• Working (esc to interrupt)\n❯ \x1b[2mTry a synthetic prompt\x1b[0m";
    assert!(!ready(frame)?);
    std::fs::write(&path, serde_json::to_vec(&record)?)?;
    assert!(!ready(frame)?);
    let project = root
        .join("projects")
        .join(crate::runtimes::claude::session::project_key(&root).ok_or("fixture project")?);
    std::fs::create_dir_all(&project)?;
    let transcript = project.join(format!("{session}.jsonl"));
    std::fs::write(
        &transcript,
        format!(
            "{}\n",
            json!({"sessionId":session,"type":"assistant","message":{"stop_reason":"end_turn"}})
        ),
    )?;
    let state = json!({"observation":{"transcript":transcript}});
    let input = ReadInput {
        config: &root,
        cwd: &root,
        launch: "synthetic-launch",
        pane: "%1",
        pane_pid: 77,
        processes: &processes,
        opened: &[],
        expected_session: Some(session),
        frame,
        running: true,
        recent: true,
        now: 1000,
        state: &state,
    };
    let reference = ReadAdapter::Claude.session_ref(&input)?;
    assert_eq!(reference.id.as_deref(), Some(session));
    assert!(!ReadAdapter::Claude.move_ready(&input)?);
    for frame in [
        "❯ \x1b[2mTry a synthetic prompt\x1b[0m",
        "❯ \x1b[2mTry a synthetic prompt\x1b[0m\n────────────\n? for shortcuts",
        "❯ \x1b[2mTry a synthetic prompt\x1b[0m\n────────────\n  ● high · /effort",
        "❯ \x1b[2mTry a synthetic prompt\n❯ continued placeholder\x1b[0m\n────────────\n? for shortcuts",
    ] {
        assert!(ReadAdapter::Claude.move_ready(&ReadInput { frame, ..input })?);
    }
    for frame in [
        "❯ unsent draft",
        "❯ \n  unsent continuation\n? for shortcuts",
        "❯ Try a synthetic prompt\n────────────\n? for shortcuts",
        "❯ \x1b[2mTry a synthetic prompt\x1b[0m\n  unsent continuation\n────────────\n? for shortcuts",
        "❯ \n  fixture-model xhigh · ~/workspace · Return FIXTURE…\n  ? for shortcuts     ⚠ 3 warnings · f2 to view\n────────────\n? for shortcuts",
    ] {
        let failure = ReadAdapter::Claude
            .move_ready(&ReadInput { frame, ..input })
            .err()
            .ok_or("authenticated idle must retain the unsent composer draft")?;
        assert_eq!(
            failure.message,
            "move waits for unsent text in the runtime input box"
        );
        assert_eq!(failure.code, "draft_in_input");
    }
    std::fs::write(
        &transcript,
        format!(
            "{}\n",
            json!({"sessionId":session,"type":"user","message":{"content":"continue"}})
        ),
    )?;
    assert!(!ReadAdapter::Claude.move_ready(&input)?);
    assert!(ready("❯ unsent draft").is_err());
    assert!(ready("Do you want to proceed?\n❯ 1. Yes, proceed\n  2. No, cancel\nEnter to confirm · Esc to cancel").is_err());
    record["status"] = json!("busy");
    std::fs::write(&path, serde_json::to_vec(&record)?)?;
    assert!(!ready(frame)?);
    assert!(!ready("❯")?);
    record["status"] = json!("idle");
    record["sessionId"] = json!("12345678-1234-4234-8234-123456789abc");
    std::fs::write(&path, serde_json::to_vec(&record)?)?;
    assert!(!ready(frame)?);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

fn database() -> Result<Connection> {
    let connection = Connection::open_in_memory()?;
    connection.execute_batch("PRAGMA foreign_keys=ON")?;
    connection.execute_batch(storage::SCHEMA)?;
    connection.execute_batch(crate::notifications::SCHEMA)?;
    connection.execute_batch(crate::units::store::SCHEMA)?;
    connection.execute_batch(crate::delivery::store::SCHEMA)?;
    connection.execute_batch(crate::observations::store::SCHEMA)?;
    connection.execute_batch(store::SCHEMA)?;
    connection.execute(
        "INSERT INTO meta VALUES(1,2,'host-test','generation-test',0,0,1,0,0)",
        [],
    )?;
    connection.execute("INSERT INTO units VALUES('u-sample','sample','host-test','{}','launch-source','session-test',NULL,'live',NULL,1,100,NULL,'op-sample')", [])?;
    Ok(connection)
}

fn driver() -> Driver {
    Driver {
        host: "host-test".into(),
        operation: "op-move".into(),
        service_generation: "service-test".into(),
        epoch: 1,
        beat: 0,
    }
}

fn create(role: Role) -> Create {
    Create {
        binding: Binding {
            id: "mv-20300101T000000-sample-abcd".into(),
            unit: "u-sample".into(),
            source: "host-test".into(),
            destination: "host-test".into(),
            source_generation: "generation-test".into(),
            destination_generation: "generation-test".into(),
            source_launch: "launch-source".into(),
        },
        role,
        driver: driver(),
        spec: json!({"session_id":"session-test"}),
        report: json!({"verdict":"ok"}),
        expected_unit_revision: Some(1),
        destination_name: "sample-moved".into(),
        weight: None,
        slots: 10,
        heavy_slots: 2,
    }
}

fn record(connection: &Connection, role: Role) -> Result<Record> {
    store::authoritative(connection, &create(role).binding.id, role)
}

fn setup(connection: &mut Connection) -> Result<()> {
    for role in [Role::Source, Role::Destination] {
        store::apply(connection, Request::Create(Box::new(create(role))), 1000)?;
    }
    Ok(())
}

fn step(
    connection: &Connection,
    role: Role,
    phase: Phase,
    to: State,
    evidence: Evidence,
) -> Result<Step> {
    let record = record(connection, role)?;
    Ok(Step {
        key: StepKey {
            move_id: record.binding.id.clone(),
            role,
            phase,
            phase_epoch: record.revision,
        },
        driver: record.driver,
        expected_revision: record.revision,
        to,
        launch_id: (to == State::Starting).then(|| "launch-destination".into()),
        evidence,
    })
}

fn intent(connection: &mut Connection, step: &Step) -> Result<Attempt> {
    match store::apply(connection, Request::Intent(Box::new(step.clone())), 1001)? {
        Reply::Attempt { attempt, .. } => Ok(*attempt),
        _ => Err(Error::Closed),
    }
}

fn resolve(
    connection: &mut Connection,
    step: &Step,
    outcome: Outcome,
    evidence: Evidence,
) -> Result<Attempt> {
    let driver = record(connection, step.key.role)?.driver;
    match store::apply(
        connection,
        Request::Resolve {
            key: step.key.clone(),
            driver,
            outcome,
            failure: None,
            evidence: Box::new(evidence),
        },
        1002,
    )? {
        Reply::Attempt { attempt, .. } => Ok(*attempt),
        _ => Err(Error::Closed),
    }
}

fn advance(
    connection: &mut Connection,
    role: Role,
    phase: Phase,
    to: State,
    evidence: Evidence,
) -> Result<Record> {
    let step = step(connection, role, phase, to, evidence.clone())?;
    intent(connection, &step)?;
    Ok(resolve(connection, &step, Outcome::Completed, evidence)?.record)
}

fn freeze() -> FreezeProof {
    FreezeProof {
        launch: "launch-source".into(),
        process_identity: "boot-test:ticks:17".into(),
        source_stopped_at: 1000,
        session_quiescent_at: 1001,
        stopped_processes: vec![],
    }
}

#[test]
fn stopped_background_children_travel_in_durable_freeze_and_resume_prompt() -> TestResult {
    let mut connection = database()?;
    setup(&mut connection)?;
    advance(
        &mut connection,
        Role::Source,
        Phase::Quiesce,
        State::Quiescing,
        Evidence::None,
    )?;
    let mut proof = freeze();
    proof.stopped_processes = vec!["watcher (pid 77)".into(), "subagent (pid 78)".into()];
    advance(
        &mut connection,
        Role::Source,
        Phase::Freeze,
        State::Frozen,
        Evidence::Frozen(proof.clone()),
    )?;
    let source = record(&connection, Role::Source)?;
    assert_eq!(source.freeze.as_ref(), Some(&proof));
    let text = options::continuation(&source, "/fixture/work", None);
    assert!(text.contains("These processes were stopped: watcher (pid 77), subagent (pid 78)."));
    let legacy = json!({"launch":"launch-source","process_identity":"boot-test:ticks:17","source_stopped_at":1000,"session_quiescent_at":1001});
    assert!(
        serde_json::from_value::<FreezeProof>(legacy)?
            .stopped_processes
            .is_empty()
    );
    Ok(())
}

fn snapshot(connection: &mut Connection) -> Result<()> {
    advance(
        connection,
        Role::Source,
        Phase::Quiesce,
        State::Quiescing,
        Evidence::None,
    )?;
    advance(
        connection,
        Role::Source,
        Phase::Freeze,
        State::Frozen,
        Evidence::Frozen(freeze()),
    )?;
    advance(
        connection,
        Role::Source,
        Phase::Snapshot,
        State::Snapshotted,
        Evidence::Manifest {
            sha256: "a".repeat(64),
            freeze: freeze(),
        },
    )?;
    Ok(())
}

fn prepare(connection: &mut Connection) -> Result<()> {
    advance(
        connection,
        Role::Destination,
        Phase::Transfer,
        State::Staged,
        Evidence::Manifest {
            sha256: "a".repeat(64),
            freeze: freeze(),
        },
    )?;
    advance(
        connection,
        Role::Destination,
        Phase::Prepare,
        State::Prepared,
        Evidence::Prepared {
            workspace_digest: "b".repeat(64),
            created: vec![],
        },
    )?;
    Ok(())
}

fn start(connection: &mut Connection) -> Result<()> {
    let source = advance(
        connection,
        Role::Source,
        Phase::Fence,
        State::Committing,
        Evidence::None,
    )?;
    advance(
        connection,
        Role::Destination,
        Phase::Start,
        State::Starting,
        Evidence::Fence(source.fence.ok_or(Error::Refused)?),
    )?;
    Ok(())
}

#[test]
fn transitions_cover_all_states_and_forbid_commit_reversal() {
    let states = [
        State::Leased,
        State::Quiescing,
        State::Frozen,
        State::Snapshotted,
        State::Committing,
        State::Released,
        State::Cancelled,
        State::RollingBack,
        State::RolledBack,
        State::Reserved,
        State::Staged,
        State::Prepared,
        State::Starting,
        State::Verified,
        State::Live,
        State::Committed,
        State::Aborted,
        State::Expired,
    ];
    let mut edges = 0;
    for from in states {
        for to in states {
            if from.permits(to) {
                edges += 1;
                assert_eq!(from.role(), to.role());
                assert!(!from.terminal());
                assert_ne!(from, to);
            }
        }
    }
    assert_eq!(edges, 24);
    assert!(!State::Verified.permits(State::Aborted));
    assert!(!State::RolledBack.permits(State::Committing));
    assert!(!State::Starting.permits(State::Expired));
}

#[test]
fn creation_replays_and_claims_source_revision_atomically() -> TestResult {
    let mut connection = database()?;
    let request = Request::Create(Box::new(create(Role::Source)));
    store::apply(&mut connection, request.clone(), 1000)?;
    store::apply(&mut connection, request, 1001)?;
    let (revision, leases, events): (u64,u64,u64) = connection.query_row(
        "SELECT revision,(SELECT count(*) FROM move_unit_leases),(SELECT count(*) FROM events) FROM units",
        [], |row| Ok((storage::unsigned(row,0)?,storage::unsigned(row,1)?,storage::unsigned(row,2)?)),
    )?;
    assert_eq!((revision, leases, events), (2, 1, 1));
    let mut conflicting = create(Role::Source);
    conflicting.spec = json!({"session_id":"another-session"});
    assert!(matches!(
        store::apply(
            &mut connection,
            Request::Create(Box::new(conflicting)),
            1002
        ),
        Err(Error::IdempotencyConflict(_))
    ));
    let mut second = create(Role::Source);
    second.binding.id.push_str("-other");
    second.expected_unit_revision = Some(2);
    assert!(store::apply(&mut connection, Request::Create(Box::new(second)), 1003).is_err());
    Ok(())
}

#[test]
fn unknown_effect_is_fenced_and_never_becomes_a_new_attempt() -> TestResult {
    let mut connection = database()?;
    setup(&mut connection)?;
    let step = step(
        &connection,
        Role::Source,
        Phase::Quiesce,
        State::Quiescing,
        Evidence::None,
    )?;
    let first = intent(&mut connection, &step)?;
    let retry = intent(&mut connection, &step)?;
    assert_eq!(first, retry);
    let unknown = resolve(&mut connection, &step, Outcome::Unknown, Evidence::None)?;
    assert_eq!(unknown.record.state, State::Leased);
    for _ in 0..100 {
        assert_eq!(
            resolve(&mut connection, &step, Outcome::Unknown, Evidence::None)?,
            unknown
        );
    }
    assert_eq!(
        record(&connection, Role::Source)?.revision,
        unknown.record.revision
    );
    assert_eq!(intent(&mut connection, &step)?.outcome, Outcome::Unknown);
    let different = step_for_cancel(&connection)?;
    assert!(intent(&mut connection, &different).is_err());
    let completed = resolve(&mut connection, &step, Outcome::Completed, Evidence::None)?;
    assert_eq!(completed.record.state, State::Quiescing);
    assert_eq!(
        resolve(&mut connection, &step, Outcome::Completed, Evidence::None)?,
        completed
    );
    assert!(resolve(&mut connection, &step, Outcome::Failed, Evidence::None).is_err());
    Ok(())
}

fn step_for_cancel(connection: &Connection) -> Result<Step> {
    step(
        connection,
        Role::Source,
        Phase::Quiesce,
        State::Cancelled,
        Evidence::None,
    )
}

#[test]
fn failed_transaction_keeps_record_intent_and_event_together() -> TestResult {
    let mut connection = database()?;
    setup(&mut connection)?;
    connection.execute_batch("CREATE TRIGGER reject_move_event BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT,'test fault'); END")?;
    let before = record(&connection, Role::Source)?;
    let step = step_for_cancel(&connection)?;
    assert!(intent(&mut connection, &step).is_err());
    assert_eq!(record(&connection, Role::Source)?, before);
    let attempts: u64 = connection.query_row(
        "SELECT count(*) FROM move_steps WHERE phase!='create'",
        [],
        |row| storage::unsigned(row, 0),
    )?;
    assert_eq!(attempts, 0);
    Ok(())
}

#[test]
fn missing_or_wrong_stop_proof_cannot_publish_a_snapshot() -> TestResult {
    let mut connection = database()?;
    setup(&mut connection)?;
    advance(
        &mut connection,
        Role::Source,
        Phase::Quiesce,
        State::Quiescing,
        Evidence::None,
    )?;
    let freeze_step = step(
        &connection,
        Role::Source,
        Phase::Freeze,
        State::Frozen,
        Evidence::None,
    )?;
    intent(&mut connection, &freeze_step)?;
    assert!(
        resolve(
            &mut connection,
            &freeze_step,
            Outcome::Completed,
            Evidence::None
        )
        .is_err()
    );
    let mut wrong = freeze();
    wrong.launch = "stale-launch".into();
    assert!(
        resolve(
            &mut connection,
            &freeze_step,
            Outcome::Completed,
            Evidence::Frozen(wrong)
        )
        .is_err()
    );
    resolve(
        &mut connection,
        &freeze_step,
        Outcome::Completed,
        Evidence::Frozen(freeze()),
    )?;
    let mut absent = freeze();
    absent.source_stopped_at = 0;
    let manifest = Evidence::Manifest {
        sha256: "a".repeat(64),
        freeze: absent,
    };
    let stage = step(
        &connection,
        Role::Destination,
        Phase::Transfer,
        State::Staged,
        Evidence::None,
    )?;
    intent(&mut connection, &stage)?;
    assert!(resolve(&mut connection, &stage, Outcome::Completed, manifest).is_err());
    assert_eq!(
        record(&connection, Role::Destination)?.state,
        State::Reserved
    );
    Ok(())
}

#[test]
fn abort_wins_start_race_and_fence_wins_source_self_heal_race() -> TestResult {
    let mut connection = database()?;
    setup(&mut connection)?;
    snapshot(&mut connection)?;
    prepare(&mut connection)?;
    let stale_rollback = step(
        &connection,
        Role::Source,
        Phase::Freeze,
        State::RollingBack,
        Evidence::None,
    )?;
    let source = advance(
        &mut connection,
        Role::Source,
        Phase::Fence,
        State::Committing,
        Evidence::None,
    )?;
    assert!(intent(&mut connection, &stale_rollback).is_err());
    let start = step(
        &connection,
        Role::Destination,
        Phase::Start,
        State::Starting,
        Evidence::Fence(source.fence.ok_or(Error::Refused)?),
    )?;
    advance(
        &mut connection,
        Role::Destination,
        Phase::Prepare,
        State::Aborted,
        Evidence::None,
    )?;
    assert!(intent(&mut connection, &start).is_err());
    assert_eq!(
        record(&connection, Role::Destination)?.state,
        State::Aborted
    );
    let rollback = step(
        &connection,
        Role::Source,
        Phase::Freeze,
        State::RollingBack,
        Evidence::None,
    )?;
    assert!(intent(&mut connection, &rollback).is_err());
    Ok(())
}

#[test]
fn self_heal_wins_fence_race_and_start_wins_abort_race() -> TestResult {
    let mut connection = database()?;
    setup(&mut connection)?;
    snapshot(&mut connection)?;
    prepare(&mut connection)?;
    let stale_fence = step(
        &connection,
        Role::Source,
        Phase::Fence,
        State::Committing,
        Evidence::None,
    )?;
    advance(
        &mut connection,
        Role::Source,
        Phase::Freeze,
        State::RollingBack,
        Evidence::None,
    )?;
    assert!(intent(&mut connection, &stale_fence).is_err());
    let mut second = database()?;
    setup(&mut second)?;
    snapshot(&mut second)?;
    prepare(&mut second)?;
    let abort = step(
        &second,
        Role::Destination,
        Phase::Prepare,
        State::Aborted,
        Evidence::None,
    )?;
    start(&mut second)?;
    assert!(intent(&mut second, &abort).is_err());
    let abort = step(
        &second,
        Role::Destination,
        Phase::Prepare,
        State::Aborted,
        Evidence::None,
    )?;
    intent(&mut second, &abort)?;
    assert!(resolve(&mut second, &abort, Outcome::Completed, Evidence::None).is_err());
    resolve(
        &mut second,
        &abort,
        Outcome::Completed,
        Evidence::Stopped {
            launch: "launch-destination".into(),
            process_identity: "boot-test:ticks:22".into(),
        },
    )?;
    Ok(())
}

#[test]
fn verified_is_irreversible_and_source_release_needs_bound_destination_proof() -> TestResult {
    let mut connection = database()?;
    setup(&mut connection)?;
    snapshot(&mut connection)?;
    prepare(&mut connection)?;
    start(&mut connection)?;
    let verify = step(
        &connection,
        Role::Destination,
        Phase::Verify,
        State::Verified,
        Evidence::None,
    )?;
    intent(&mut connection, &verify)?;
    assert!(
        resolve(
            &mut connection,
            &verify,
            Outcome::Completed,
            Evidence::Verified {
                launch: "launch-destination".into(),
                session_id: Some("wrong-session".into()),
                receipt: "native-test".into()
            }
        )
        .is_err()
    );
    let destination = resolve(
        &mut connection,
        &verify,
        Outcome::Completed,
        Evidence::Verified {
            launch: "launch-destination".into(),
            session_id: Some("session-test".into()),
            receipt: "native-test".into(),
        },
    )?
    .record;
    let abort = step(
        &connection,
        Role::Destination,
        Phase::Verify,
        State::Aborted,
        Evidence::None,
    )?;
    assert!(intent(&mut connection, &abort).is_err());
    let mut proof = DestinationProof {
        binding: destination.binding.clone(),
        manifest_sha256: "a".repeat(64),
        destination_revision: destination.revision,
        state: State::Verified,
        process_stopped: false,
    };
    proof.manifest_sha256 = "c".repeat(64);
    let release = step(
        &connection,
        Role::Source,
        Phase::Release,
        State::Released,
        Evidence::Destination(proof.clone()),
    )?;
    assert!(intent(&mut connection, &release).is_err());
    proof.manifest_sha256 = "a".repeat(64);
    advance(
        &mut connection,
        Role::Source,
        Phase::Release,
        State::Released,
        Evidence::Destination(proof),
    )?;
    let leases: u64 = connection.query_row("SELECT count(*) FROM move_unit_leases", [], |row| {
        storage::unsigned(row, 0)
    })?;
    assert_eq!(leases, 0);
    Ok(())
}

#[test]
fn reservation_counts_pending_imports_and_failed_create_has_no_effects() -> TestResult {
    let mut connection = database()?;
    let mut first = create(Role::Destination);
    first.slots = 1;
    store::apply(&mut connection, Request::Create(Box::new(first)), 1000)?;
    let mut second = create(Role::Destination);
    second.binding.id.push_str("-second");
    second.destination_name = "second".into();
    second.slots = 1;
    assert!(matches!(
        store::apply(&mut connection, Request::Create(Box::new(second)), 1000),
        Err(Error::InvalidRequest("no_capacity"))
    ));
    let (records, events): (u64, u64) = connection.query_row(
        "SELECT (SELECT count(*) FROM move_records),(SELECT count(*) FROM events)",
        [],
        |row| Ok((storage::unsigned(row, 0)?, storage::unsigned(row, 1)?)),
    )?;
    assert_eq!((records, events), (1, 1));
    Ok(())
}

#[test]
fn wait_reason_clears_and_stale_driver_cannot_advance_after_takeover() -> TestResult {
    let mut connection = database()?;
    setup(&mut connection)?;
    let source = record(&connection, Role::Source)?;
    store::apply(
        &mut connection,
        Request::Wait {
            id: source.binding.id.clone(),
            expected_revision: source.revision,
            driver: source.driver.clone(),
            reason: Some("recorded turn is active".into()),
        },
        1001,
    )?;
    let stale = step(
        &connection,
        Role::Source,
        Phase::Quiesce,
        State::Quiescing,
        Evidence::None,
    )?;
    let source = record(&connection, Role::Source)?;
    let mut replacement = source.driver.clone();
    replacement.epoch += 1;
    replacement.service_generation = "service-restarted".into();
    let claim = Request::Claim {
        id: source.binding.id,
        role: Role::Source,
        expected_revision: source.revision,
        driver: replacement,
        take_over: true,
    };
    assert!(store::apply(&mut connection, claim.clone(), 1100).is_err());
    store::apply(&mut connection, claim, 1121)?;
    assert!(intent(&mut connection, &stale).is_err());
    let source = advance(
        &mut connection,
        Role::Source,
        Phase::Quiesce,
        State::Quiescing,
        Evidence::None,
    )?;
    assert_eq!(source.wait_reason, None);
    Ok(())
}

#[test]
fn recovery_table_never_rolls_back_unknown_post_fence_or_aborts_verified() {
    for exhausted in [false, true] {
        assert_eq!(
            recovery::next(
                State::Committing,
                Peer::Unreachable {
                    window_exhausted: exhausted
                },
                false
            ),
            if exhausted {
                Action::Frozen
            } else {
                Action::Retry
            }
        );
    }
    assert_eq!(
        recovery::next(
            State::Snapshotted,
            Peer::Unreachable {
                window_exhausted: true
            },
            false
        ),
        Action::Rollback
    );
    assert_eq!(
        recovery::next(State::Committing, Peer::State(State::Verified), false),
        Action::Go
    );
    assert_eq!(
        recovery::next(State::Committing, Peer::State(State::Live), false),
        Action::Release
    );
    assert_eq!(
        recovery::next(State::RolledBack, Peer::State(State::Live), false),
        Action::Anomaly
    );
    assert_eq!(
        recovery::next(State::RolledBack, Peer::State(State::Live), true),
        Action::Reconcile
    );
    assert_eq!(
        recovery::next(State::Released, Peer::State(State::Aborted), false),
        Action::Anomaly
    );
}

#[test]
fn durable_intent_survives_database_reopen_without_reissuing_effects() -> TestResult {
    let root = std::env::temp_dir().join(format!(
        "airship-move-test-{}",
        crate::operations::random_hex(12)?
    ));
    std::fs::create_dir(&root)?;
    let result = (|| -> TestResult {
        let mut source = database()?;
        setup(&mut source)?;
        let step = step_for_cancel(&source)?;
        let before = intent(&mut source, &step)?;
        source.backup(
            "main",
            root.join("control.sqlite3"),
            rusqlite::backup::NO_PROGRESS,
        )?;
        drop(source);
        let mut reopened = Connection::open(root.join("control.sqlite3"))?;
        assert_eq!(intent(&mut reopened, &step)?, before);
        let row: u64 = reopened.query_row(
            "SELECT count(*) FROM move_steps WHERE phase=?1",
            params![serde_json::to_string(&Phase::Quiesce)?],
            |row| storage::unsigned(row, 0),
        )?;
        assert_eq!(row, 1);
        Ok(())
    })();
    std::fs::remove_dir_all(root)?;
    result
}

#[test]
fn failed_pre_freeze_step_is_terminal_and_inspection_preserves_its_cause() -> TestResult {
    let mut connection = database()?;
    setup(&mut connection)?;
    advance(
        &mut connection,
        Role::Source,
        Phase::Quiesce,
        State::Quiescing,
        Evidence::None,
    )?;
    let export = step(
        &connection,
        Role::Source,
        Phase::Freeze,
        State::Frozen,
        Evidence::None,
    )?;
    assert!(matches!(
        store::apply(
            &mut connection,
            Request::Intent(Box::new(export.clone())),
            1001
        )?,
        Reply::Attempt { replay: false, .. }
    ));
    assert!(matches!(
        store::apply(
            &mut connection,
            Request::Intent(Box::new(export.clone())),
            1001
        )?,
        Reply::Attempt { replay: true, .. }
    ));
    store::apply(
        &mut connection,
        Request::Resolve {
            key: export.key.clone(),
            driver: export.driver.clone(),
            outcome: Outcome::Failed,
            failure: Some("session export failed before stop".into()),
            evidence: Box::new(Evidence::None),
        },
        1002,
    )?;
    let retry = step(
        &connection,
        Role::Source,
        Phase::Freeze,
        State::Frozen,
        Evidence::None,
    )?;
    assert!(intent(&mut connection, &retry).is_err());
    let id = export.key.move_id;
    let Reply::View(view) =
        store::apply(&mut connection, Request::Inspect { id: id.clone() }, 1003)?
    else {
        return Err("missing move view".into());
    };
    let source = view.source.ok_or("missing source")?;
    assert_eq!(source.state, State::Quiescing);
    assert_eq!(
        source.error.as_deref(),
        Some("session export failed before stop")
    );
    assert_eq!(
        view.attempts
            .iter()
            .filter(|attempt| attempt.outcome == Outcome::Failed)
            .count(),
        1
    );
    assert!(!view.events.is_empty());
    let cancelled = advance(
        &mut connection,
        Role::Source,
        Phase::Quiesce,
        State::Cancelled,
        Evidence::None,
    )?;
    assert_eq!(cancelled.error, source.error);
    assert_eq!(cancelled.failed_phase, source.failed_phase);
    assert_eq!(cancelled.hint, source.hint);
    assert!(matches!(
        store::apply(&mut connection, Request::Active, 1003)?,
        Reply::Active(true)
    ));
    advance(
        &mut connection,
        Role::Destination,
        Phase::Reserve,
        State::Aborted,
        Evidence::None,
    )?;
    assert!(matches!(
        store::apply(&mut connection, Request::Active, 1003)?,
        Reply::Active(false)
    ));
    Ok(())
}

#[test]
fn unknown_go_is_not_reissued_after_takeover_and_can_only_complete_with_receipt() -> TestResult {
    let mut connection = database()?;
    setup(&mut connection)?;
    snapshot(&mut connection)?;
    prepare(&mut connection)?;
    start(&mut connection)?;
    advance(
        &mut connection,
        Role::Destination,
        Phase::Verify,
        State::Verified,
        Evidence::Verified {
            launch: "launch-destination".into(),
            session_id: Some("session-test".into()),
            receipt: "native-verify".into(),
        },
    )?;
    let go = step(
        &connection,
        Role::Destination,
        Phase::Go,
        State::Live,
        Evidence::None,
    )?;
    intent(&mut connection, &go)?;
    resolve(&mut connection, &go, Outcome::Unknown, Evidence::None)?;
    let destination = record(&connection, Role::Destination)?;
    let mut replacement = destination.driver;
    replacement.epoch += 1;
    replacement.service_generation = "service-restarted".into();
    store::apply(
        &mut connection,
        Request::Claim {
            id: destination.binding.id,
            role: Role::Destination,
            expected_revision: destination.revision,
            driver: replacement,
            take_over: true,
        },
        1200,
    )?;
    let repeated = step(
        &connection,
        Role::Destination,
        Phase::Go,
        State::Live,
        Evidence::None,
    )?;
    assert!(intent(&mut connection, &repeated).is_err());
    assert!(resolve(&mut connection, &go, Outcome::Completed, Evidence::None).is_err());
    assert_eq!(
        resolve(
            &mut connection,
            &go,
            Outcome::Completed,
            Evidence::Delivered {
                attempt: "input-attempt-test".into(),
                receipt: "exact-native-receipt".into()
            }
        )?
        .record
        .state,
        State::Live
    );
    Ok(())
}

#[test]
fn start_requires_current_source_fence_and_unexpired_destination_reservation() -> TestResult {
    let mut connection = database()?;
    setup(&mut connection)?;
    snapshot(&mut connection)?;
    prepare(&mut connection)?;
    let source = advance(
        &mut connection,
        Role::Source,
        Phase::Fence,
        State::Committing,
        Evidence::None,
    )?;
    let proof = source.fence.ok_or(Error::Refused)?;
    let mut changed = proof.clone();
    changed.binding.destination_generation = "stale-generation".into();
    let start = step(
        &connection,
        Role::Destination,
        Phase::Start,
        State::Starting,
        Evidence::Fence(changed),
    )?;
    assert!(intent(&mut connection, &start).is_err());
    connection.execute("UPDATE move_reservations SET expires_at=900", [])?;
    let start = step(
        &connection,
        Role::Destination,
        Phase::Start,
        State::Starting,
        Evidence::Fence(proof),
    )?;
    assert!(intent(&mut connection, &start).is_err());
    Ok(())
}

#[test]
fn source_launch_replacement_cannot_reuse_a_move_lease() -> TestResult {
    let mut connection = database()?;
    setup(&mut connection)?;
    let step = step_for_cancel(&connection)?;
    connection.execute("UPDATE units SET launch_id='replacement-launch'", [])?;
    assert!(intent(&mut connection, &step).is_err());
    Ok(())
}

#[test]
fn single_writer_installs_move_tables_and_preserves_records_across_restart() -> TestResult {
    use std::os::unix::fs::MetadataExt;
    use std::sync::Arc;
    let root = std::env::temp_dir().join(format!(
        "airship-move-writer-{}",
        crate::operations::random_hex(12)?
    ));
    std::fs::create_dir(&root)?;
    let result = (|| -> TestResult {
        let paths =
            crate::paths::Paths::resolve(&root.join("home"), std::fs::metadata(&root)?.uid())?;
        let open = || {
            storage::Writer::open(
                paths.clone(),
                "host-test".into(),
                Arc::new(storage::SystemClock),
                crate::decisions::DecisionLimits::default(),
            )
        };
        let writer = open()?;
        let storage::DbReply::Status(status) =
            writer.submit_blocking(storage::DbRequest::ReadStatus)?
        else {
            return Err("missing status".into());
        };
        let mut request = create(Role::Destination);
        request.binding.destination_generation = status.cursor.generation;
        let id = request.binding.id.clone();
        writer.submit_blocking(storage::DbRequest::Moves(Request::Create(Box::new(
            request,
        ))))?;
        drop(writer);
        let writer = open()?;
        let storage::DbReply::Moves(Reply::View(view)) =
            writer.submit_blocking(storage::DbRequest::Moves(Request::Inspect { id }))?
        else {
            return Err("missing durable view".into());
        };
        assert_eq!(
            view.destination.map(|record| record.state),
            Some(State::Reserved)
        );
        assert!(view.source.is_none());
        assert_eq!(view.events.len(), 1);
        Ok(())
    })();
    std::fs::remove_dir_all(root)?;
    result
}

#[test]
fn same_service_reservation_reuses_the_source_name_and_capacity() -> TestResult {
    let mut connection = database()?;
    connection.execute(
        "INSERT INTO unit_reservations VALUES('u-sample','heavy',1000)",
        [],
    )?;
    let mut source = create(Role::Source);
    source.destination_name = "sample".into();
    source.weight = Some("heavy".into());
    source.slots = 1;
    source.heavy_slots = 1;
    store::apply(
        &mut connection,
        Request::Create(Box::new(source.clone())),
        1000,
    )?;
    source.role = Role::Destination;
    store::apply(&mut connection, Request::Create(Box::new(source)), 1001)?;
    assert_eq!(record(&connection, Role::Destination)?.name, "sample");
    assert_eq!(
        crate::units::move_hooks::lease(&connection, "u-sample")?.as_deref(),
        Some("mv-20300101T000000-sample-abcd")
    );
    Ok(())
}

fn cutover_step(connection: &Connection, index: usize) -> Result<Step> {
    let (role, phase, to, evidence) = match index {
        0 => (
            Role::Source,
            Phase::Quiesce,
            State::Quiescing,
            Evidence::None,
        ),
        1 => (
            Role::Source,
            Phase::Freeze,
            State::Frozen,
            Evidence::Frozen(freeze()),
        ),
        2 => (
            Role::Source,
            Phase::Snapshot,
            State::Snapshotted,
            Evidence::Manifest {
                sha256: "a".repeat(64),
                freeze: freeze(),
            },
        ),
        3 => (
            Role::Destination,
            Phase::Transfer,
            State::Staged,
            Evidence::Manifest {
                sha256: "a".repeat(64),
                freeze: freeze(),
            },
        ),
        4 => (
            Role::Destination,
            Phase::Prepare,
            State::Prepared,
            Evidence::Prepared {
                workspace_digest: "b".repeat(64),
                created: vec![json!({"kind":"workspace","path":"workspace"})],
            },
        ),
        5 => (
            Role::Source,
            Phase::Fence,
            State::Committing,
            Evidence::None,
        ),
        6 => (
            Role::Destination,
            Phase::Start,
            State::Starting,
            Evidence::Fence(
                record(connection, Role::Source)?
                    .fence
                    .ok_or(Error::Refused)?,
            ),
        ),
        7 => (
            Role::Destination,
            Phase::Verify,
            State::Verified,
            Evidence::Verified {
                launch: "launch-destination".into(),
                session_id: Some("session-test".into()),
                receipt: "native-receipt".into(),
            },
        ),
        8 => (
            Role::Destination,
            Phase::Go,
            State::Live,
            Evidence::Delivered {
                attempt: "go-attempt".into(),
                receipt: "native-user-receipt".into(),
            },
        ),
        9 => {
            let destination = record(connection, Role::Destination)?;
            (
                Role::Source,
                Phase::Release,
                State::Released,
                Evidence::Destination(DestinationProof {
                    binding: destination.binding,
                    manifest_sha256: destination.manifest_sha256.ok_or(Error::Refused)?,
                    destination_revision: destination.revision,
                    state: destination.state,
                    process_stopped: false,
                }),
            )
        }
        10 => (
            Role::Destination,
            Phase::Finalize,
            State::Committed,
            Evidence::None,
        ),
        _ => return Err(Error::InvalidRequest("matrix_phase")),
    };
    step(connection, role, phase, to, evidence)
}

#[test]
fn every_cutover_transition_retains_unknown_intent_across_database_reopen() -> TestResult {
    let root = std::env::temp_dir().canonicalize()?.join(format!(
        "airship-move-recovery-{}",
        crate::operations::random_hex(8)?
    ));
    std::fs::create_dir(&root)?;
    for cut in 0..11 {
        for after_receipt in [false, true] {
            let mut connection = database()?;
            setup(&mut connection)?;
            for index in 0..cut {
                let step = cutover_step(&connection, index)?;
                intent(&mut connection, &step)?;
                resolve(
                    &mut connection,
                    &step,
                    Outcome::Completed,
                    step.evidence.clone(),
                )?;
            }
            let step = cutover_step(&connection, cut)?;
            intent(&mut connection, &step)?;
            if after_receipt {
                resolve(
                    &mut connection,
                    &step,
                    Outcome::Completed,
                    step.evidence.clone(),
                )?;
            } else {
                resolve(&mut connection, &step, Outcome::Unknown, Evidence::None)?;
            }
            let path = root.join(format!("phase-{cut}-{after_receipt}.sqlite"));
            connection.backup("main", &path, rusqlite::backup::NO_PROGRESS)?;
            drop(connection);
            let mut reopened = Connection::open(&path)?;
            reopened.execute_batch("PRAGMA foreign_keys=ON")?;
            let persisted = intent(&mut reopened, &step)?;
            assert_eq!(
                persisted.outcome,
                if after_receipt {
                    Outcome::Completed
                } else {
                    Outcome::Unknown
                }
            );
            resolve(
                &mut reopened,
                &step,
                Outcome::Completed,
                step.evidence.clone(),
            )?;
            for index in cut + 1..11 {
                let next = cutover_step(&reopened, index)?;
                intent(&mut reopened, &next)?;
                resolve(
                    &mut reopened,
                    &next,
                    Outcome::Completed,
                    next.evidence.clone(),
                )?;
            }
            assert_eq!(record(&reopened, Role::Source)?.state, State::Released);
            assert_eq!(
                record(&reopened, Role::Destination)?.state,
                State::Committed
            );
            assert!(crate::units::move_hooks::lease(&reopened, "u-sample")?.is_none());
            let attempts: u64 = reopened.query_row(
                "SELECT count(*) FROM move_steps WHERE phase!='create'",
                [],
                |row| storage::unsigned(row, 0),
            )?;
            assert_eq!(attempts, 11);
        }
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn authenticated_peer_receipts_are_separate_monotonic_and_binding_scoped() -> Result<()> {
    let mut connection = database()?;
    let mut request = create(Role::Source);
    request.binding.destination = "host-peer".into();
    request.binding.destination_generation = "generation-peer".into();
    let Reply::Record(source) =
        store::apply(&mut connection, Request::Create(Box::new(request)), 1000)?
    else {
        return Err(Error::Closed);
    };
    let mut peer = (*source).clone();
    peer.role = Role::Destination;
    peer.state = State::Reserved;
    store::apply(&mut connection, Request::Peer(Box::new(peer.clone())), 1001)?;
    assert!(matches!(
        store::read(&connection, &peer.binding.id, Role::Destination),
        Err(Error::NotFound)
    ));
    assert_eq!(
        store::authoritative(&connection, &peer.binding.id, Role::Destination)?,
        peer
    );
    let mut changed = peer.clone();
    changed.error = Some("changed at the same revision".into());
    assert!(store::apply(&mut connection, Request::Peer(Box::new(changed)), 1002).is_err());
    peer.revision += 1;
    store::apply(&mut connection, Request::Peer(Box::new(peer.clone())), 1003)?;
    let receipts: u64 = connection.query_row(
        "SELECT count(*) FROM move_steps WHERE move_id=?1 AND role='source' AND phase='peer' AND phase_epoch=?2 AND json_extract(payload,'$.role')='destination'",
        params![peer.binding.id, storage::db(peer.revision)?],
        |row| storage::unsigned(row, 0),
    )?;
    assert_eq!(receipts, 1);
    let mut stale = peer.clone();
    stale.revision -= 1;
    assert!(store::apply(&mut connection, Request::Peer(Box::new(stale)), 1004).is_err());
    peer.binding.destination_generation = "restored-peer".into();
    assert!(store::apply(&mut connection, Request::Peer(Box::new(peer)), 1005).is_err());
    Ok(())
}

#[test]
fn source_self_heal_wins_atomically_against_a_late_fence() -> Result<()> {
    let mut connection = database()?;
    setup(&mut connection)?;
    for index in 0..5 {
        let step = cutover_step(&connection, index)?;
        intent(&mut connection, &step)?;
        resolve(
            &mut connection,
            &step,
            Outcome::Completed,
            step.evidence.clone(),
        )?;
    }
    let fence = cutover_step(&connection, 5)?;
    intent(&mut connection, &fence)?;
    let source = record(&connection, Role::Source)?;
    assert!(
        store::apply(
            &mut connection,
            Request::SelfHeal {
                id: source.binding.id.clone(),
                revision: source.revision,
                stale_before: 0
            },
            3000
        )
        .is_err()
    );
    store::apply(
        &mut connection,
        Request::SelfHeal {
            id: source.binding.id.clone(),
            revision: source.revision,
            stale_before: 2000,
        },
        3000,
    )?;
    assert_eq!(record(&connection, Role::Source)?.state, State::RollingBack);
    assert!(
        resolve(
            &mut connection,
            &fence,
            Outcome::Completed,
            fence.evidence.clone()
        )
        .is_err()
    );
    assert_eq!(record(&connection, Role::Source)?.state, State::RollingBack);
    Ok(())
}

#[test]
fn thirteen_phase_fault_matrix_preserves_single_live_copy_and_source_bytes() -> TestResult {
    let root = std::env::temp_dir().canonicalize()?.join(format!(
        "airship-move-matrix-{}",
        crate::operations::random_hex(8)?
    ));
    std::fs::create_dir(&root)?;
    let workspace = root.join("source-work");
    let original = b"Synthetic source bytes retained through every move fault\n";
    std::fs::write(&workspace, original)?;
    let faults = [
        "refuse",
        "fail",
        "short_unknown",
        "unknown_window",
        "driver_before",
        "driver_after",
        "source_reboot",
        "destination_reboot",
        "forced_rollback",
        "second_driver",
        "controller_sleep",
    ];
    for phase in 1usize..13 {
        for &fault in &faults[..if phase == 1 { 1 } else { faults.len() }] {
            let mut connection = database()?;
            setup(&mut connection)?;
            let cut = phase.saturating_sub(2);
            let mut source_live = true;
            let mut destination_live = false;
            for index in 0..cut {
                let step = cutover_step(&connection, index)?;
                intent(&mut connection, &step)?;
                if index == 1 {
                    source_live = false;
                }
                if index == 6 {
                    destination_live = true;
                }
                assert!(usize::from(source_live) + usize::from(destination_live) <= 1);
                resolve(
                    &mut connection,
                    &step,
                    Outcome::Completed,
                    step.evidence.clone(),
                )?;
            }
            let pending = if phase >= 2 {
                let step = cutover_step(&connection, cut)?;
                if fault == "second_driver" {
                    let mut other = step.clone();
                    other.driver.epoch += 1;
                    other.driver.operation = "op-second-driver".into();
                    assert!(intent(&mut connection, &other).is_err());
                }
                if !matches!(fault, "refuse" | "fail") {
                    intent(&mut connection, &step)?;
                    if fault != "driver_before" {
                        if cut == 1 {
                            source_live = false;
                        }
                        if cut == 6 {
                            destination_live = true;
                        }
                    }
                    if matches!(
                        fault,
                        "short_unknown" | "unknown_window" | "controller_sleep"
                    ) {
                        resolve(&mut connection, &step, Outcome::Unknown, Evidence::None)?;
                    }
                    if matches!(fault, "driver_after" | "destination_reboot") {
                        if cut == 1 {
                            source_live = false;
                        }
                        if cut == 6 {
                            destination_live = true;
                        }
                        resolve(
                            &mut connection,
                            &step,
                            Outcome::Completed,
                            step.evidence.clone(),
                        )?;
                    }
                }
                Some(step)
            } else {
                None
            };
            assert!(usize::from(source_live) + usize::from(destination_live) <= 1);
            let database_path = root.join(format!("phase-{phase}-{fault}.sqlite"));
            connection.backup("main", &database_path, rusqlite::backup::NO_PROGRESS)?;
            drop(connection);
            let mut reopened = Connection::open(&database_path)?;
            reopened.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=OFF")?;
            let source = record(&reopened, Role::Source)?;
            if matches!(fault, "unknown_window" | "controller_sleep")
                && matches!(source.state, State::Frozen | State::Snapshotted)
            {
                store::apply(
                    &mut reopened,
                    Request::SelfHeal {
                        id: source.binding.id.clone(),
                        revision: source.revision,
                        stale_before: 2000,
                    },
                    4000,
                )?;
                assert!(!destination_live);
                let Reply::View(view) = store::apply(
                    &mut reopened,
                    Request::Inspect {
                        id: source.binding.id.clone(),
                    },
                    4001,
                )?
                else {
                    return Err("matrix move view missing".into());
                };
                for pending in view.attempts.into_iter().filter(|attempt| {
                    attempt.step.key.role == Role::Destination
                        && matches!(attempt.outcome, Outcome::Intended | Outcome::Unknown)
                }) {
                    resolve(
                        &mut reopened,
                        &pending.step,
                        Outcome::Failed,
                        Evidence::None,
                    )?;
                }
                let destination = record(&reopened, Role::Destination)?;
                let abort = step(
                    &reopened,
                    Role::Destination,
                    Phase::Finalize,
                    State::Aborted,
                    Evidence::None,
                )?;
                intent(&mut reopened, &abort)?;
                resolve(
                    &mut reopened,
                    &abort,
                    Outcome::Completed,
                    abort.evidence.clone(),
                )?;
                assert!(!matches!(
                    destination.state,
                    State::Starting | State::Verified | State::Live
                ));
                let restored = step(
                    &reopened,
                    Role::Source,
                    Phase::Finalize,
                    State::RolledBack,
                    Evidence::Restored {
                        launch: "launch-restored".into(),
                        receipt: "native-restored".into(),
                    },
                )?;
                intent(&mut reopened, &restored)?;
                source_live = true;
                resolve(
                    &mut reopened,
                    &restored,
                    Outcome::Completed,
                    restored.evidence.clone(),
                )?;
                assert_eq!(record(&reopened, Role::Source)?.state, State::RolledBack);
                assert_eq!(std::fs::read(&workspace)?, original);
                assert!(source_live && !destination_live);
                continue;
            }
            if fault == "forced_rollback"
                && matches!(
                    record(&reopened, Role::Destination)?.state,
                    State::Verified | State::Live | State::Committed
                )
            {
                let abort = step(
                    &reopened,
                    Role::Destination,
                    Phase::Finalize,
                    State::Aborted,
                    Evidence::None,
                )?;
                assert!(intent(&mut reopened, &abort).is_err());
            }
            if let Some(pending) = pending {
                intent(&mut reopened, &pending)?;
                if cut == 1 {
                    source_live = false;
                }
                if cut == 6 {
                    destination_live = true;
                }
                assert!(usize::from(source_live) + usize::from(destination_live) <= 1);
                resolve(
                    &mut reopened,
                    &pending,
                    Outcome::Completed,
                    pending.evidence.clone(),
                )?;
            }
            for index in if phase >= 2 { cut + 1 } else { 0 }..11 {
                let step = cutover_step(&reopened, index)?;
                intent(&mut reopened, &step)?;
                if index == 1 {
                    source_live = false;
                }
                if index == 6 {
                    destination_live = true;
                }
                assert!(usize::from(source_live) + usize::from(destination_live) <= 1);
                assert_eq!(std::fs::read(&workspace)?, original);
                resolve(
                    &mut reopened,
                    &step,
                    Outcome::Completed,
                    step.evidence.clone(),
                )?;
            }
            assert_eq!(record(&reopened, Role::Source)?.state, State::Released);
            assert_eq!(
                record(&reopened, Role::Destination)?.state,
                State::Committed
            );
            let source = record(&reopened, Role::Source)?;
            let destination = record(&reopened, Role::Destination)?;
            let decision = recovery::next(source.state, Peer::State(destination.state), false);
            assert_eq!(decision, Action::Done);
            assert_eq!(record(&reopened, Role::Source)?, source);
            assert_eq!(record(&reopened, Role::Destination)?, destination);
            assert!(!source_live && destination_live);
            assert_eq!(std::fs::read(&workspace)?, original);
        }
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn separate_host_databases_recover_every_phase_with_authenticated_peer_receipts() -> TestResult {
    fn exchange(source: &mut Connection, destination: &mut Connection) -> Result<()> {
        let source_record = record(source, Role::Source)?;
        let destination_record = record(destination, Role::Destination)?;
        store::apply(source, Request::Peer(Box::new(destination_record)), 1003)?;
        store::apply(destination, Request::Peer(Box::new(source_record)), 1003)?;
        Ok(())
    }
    fn complete(
        source: &mut Connection,
        destination: &mut Connection,
        index: usize,
        source_live: &mut bool,
        destination_live: &mut bool,
    ) -> Result<()> {
        exchange(source, destination)?;
        let connection = if matches!(index, 0 | 1 | 2 | 5 | 9) {
            source
        } else {
            destination
        };
        let step = cutover_step(connection, index)?;
        intent(connection, &step)?;
        if index == 1 {
            *source_live = false;
        }
        if index == 6 {
            *destination_live = true;
        }
        assert!(usize::from(*source_live) + usize::from(*destination_live) <= 1);
        resolve(connection, &step, Outcome::Completed, step.evidence.clone())?;
        Ok(())
    }
    let root = std::env::temp_dir().canonicalize()?.join(format!(
        "airship-move-hosts-{}",
        crate::operations::random_hex(8)?
    ));
    std::fs::create_dir(&root)?;
    for phase in 0usize..13 {
        for after in [false, true] {
            let mut source = database()?;
            source.execute(
                "UPDATE meta SET host_identity='host-source',generation='generation-source'",
                [],
            )?;
            source.execute("UPDATE units SET host='host-source',spec=?1",[json!({"role":"sample","runtime":"synthetic","cwd":"/fixture/work","model":null,"tags":{}}).to_string()])?;
            source.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) VALUES('generation-source','op-sample','sample',1,'external:fixture','hash','start','succeeded','confirmed',1,'{}',1,1,1)",[])?;
            source.execute("INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at) VALUES('launch-source','op-sample','u-sample','released',1)",[])?;
            let mut destination = database()?;
            destination.execute("DELETE FROM units", [])?;
            destination.execute("UPDATE meta SET host_identity='host-destination',generation='generation-destination'",[])?;
            let mut create = create(Role::Source);
            create.binding.source = "host-source".into();
            create.binding.destination = "host-destination".into();
            create.binding.source_generation = "generation-source".into();
            create.binding.destination_generation = "generation-destination".into();
            create.driver.host = "host-source".into();
            create.driver.service_generation = "generation-source".into();
            store::apply(&mut source, Request::Create(Box::new(create.clone())), 1000)?;
            create.role = Role::Destination;
            store::apply(&mut destination, Request::Create(Box::new(create)), 1000)?;
            exchange(&mut source, &mut destination)?;
            let cut = phase.saturating_sub(2);
            let mut source_live = true;
            let mut destination_live = false;
            for index in 0..cut {
                complete(
                    &mut source,
                    &mut destination,
                    index,
                    &mut source_live,
                    &mut destination_live,
                )?;
            }
            exchange(&mut source, &mut destination)?;
            let pending = if phase >= 2 {
                let connection = if matches!(cut, 0 | 1 | 2 | 5 | 9) {
                    &mut source
                } else {
                    &mut destination
                };
                let step = cutover_step(connection, cut)?;
                intent(connection, &step)?;
                if cut == 1 {
                    source_live = false;
                }
                if cut == 6 {
                    destination_live = true;
                }
                if after {
                    resolve(connection, &step, Outcome::Completed, step.evidence.clone())?;
                }
                Some(step)
            } else {
                None
            };
            assert!(usize::from(source_live) + usize::from(destination_live) <= 1);
            let source_path = root.join(format!("source-{phase}-{after}.sqlite"));
            let destination_path = root.join(format!("destination-{phase}-{after}.sqlite"));
            source.backup("main", &source_path, rusqlite::backup::NO_PROGRESS)?;
            destination.backup("main", &destination_path, rusqlite::backup::NO_PROGRESS)?;
            drop(source);
            drop(destination);
            let mut source = Connection::open(source_path)?;
            let mut destination = Connection::open(destination_path)?;
            source.execute_batch("PRAGMA foreign_keys=ON")?;
            destination.execute_batch("PRAGMA foreign_keys=ON")?;
            if let Some(pending) = pending {
                let connection = if pending.key.role == Role::Source {
                    &mut source
                } else {
                    &mut destination
                };
                intent(connection, &pending)?;
                resolve(
                    connection,
                    &pending,
                    Outcome::Completed,
                    pending.evidence.clone(),
                )?;
            }
            for index in if phase >= 2 { cut + 1 } else { 0 }..11 {
                complete(
                    &mut source,
                    &mut destination,
                    index,
                    &mut source_live,
                    &mut destination_live,
                )?;
            }
            exchange(&mut source, &mut destination)?;
            assert_eq!(record(&source, Role::Source)?.state, State::Released);
            assert_eq!(
                record(&destination, Role::Destination)?.state,
                State::Committed
            );
            assert_eq!(
                recovery::next(
                    record(&source, Role::Source)?.state,
                    Peer::State(record(&source, Role::Destination)?.state),
                    false
                ),
                Action::Done
            );
            assert!(!source_live && destination_live);
        }
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}

fn rollback_hosts(through: usize) -> Result<(Connection, Connection)> {
    let mut source = database()?;
    source.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) VALUES('generation-test','op-sample','sample',1,'external:fixture','hash','start','succeeded','confirmed',1,'{}',1,1,1)",[])?;
    source.execute("INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at) VALUES('launch-source','op-sample','u-sample','released',1)",[])?;
    source.execute(
        "INSERT INTO unit_conversation_facts VALUES('launch-source',0,0,1,1,1)",
        [],
    )?;
    let mut destination = database()?;
    destination.execute(
        "UPDATE meta SET host_identity='host-peer',generation='generation-peer'",
        [],
    )?;
    let mut request = create(Role::Source);
    request.binding.destination = "host-peer".into();
    request.binding.destination_generation = "generation-peer".into();
    store::apply(
        &mut source,
        Request::Create(Box::new(request.clone())),
        1000,
    )?;
    request.role = Role::Destination;
    store::apply(&mut destination, Request::Create(Box::new(request)), 1000)?;
    for index in 0..through {
        exchange_rollback_hosts(&mut source, &mut destination)?;
        let connection = if matches!(index, 0 | 1 | 2 | 5 | 9) {
            &mut source
        } else {
            &mut destination
        };
        let next = cutover_step(connection, index)?;
        intent(connection, &next)?;
        resolve(connection, &next, Outcome::Completed, next.evidence.clone())?;
    }
    Ok((source, destination))
}

fn exchange_rollback_hosts(source: &mut Connection, destination: &mut Connection) -> Result<()> {
    let controller = record(source, Role::Source)?;
    store::apply(destination, Request::Peer(Box::new(controller)), 1003)?;
    let peer = record(destination, Role::Destination)?;
    store::apply(source, Request::Peer(Box::new(peer)), 1003)?;
    Ok(())
}

fn force_rollback(source: &mut Connection) -> Result<Record> {
    advance(
        source,
        Role::Source,
        Phase::Freeze,
        State::RollingBack,
        Evidence::ForcedDestinationDown {
            host: "host-peer".into(),
        },
    )?;
    advance(
        source,
        Role::Source,
        Phase::Finalize,
        State::RolledBack,
        Evidence::Restored {
            launch: "launch-restored".into(),
            receipt: "restored-receipt".into(),
        },
    )
}

#[test]
fn destination_down_rollback_persists_fence_without_destination_contact() -> TestResult {
    let (mut source, _) = rollback_hosts(6)?;
    let before = record(&source, Role::Source)?;
    let wrong = step(
        &source,
        Role::Source,
        Phase::Freeze,
        State::RollingBack,
        Evidence::ForcedDestinationDown {
            host: "wrong-host".into(),
        },
    )?;
    assert!(intent(&mut source, &wrong).is_err());
    assert_eq!(record(&source, Role::Source)?, before);
    let restored = force_rollback(&mut source)?;
    assert_eq!(restored.state, State::RolledBack);
    assert_eq!(restored.report["forced_dest_down"], "host-peer");
    assert_eq!(restored.report["losing_copy"], "host-peer");
    assert_eq!(restored.report["reconciliation"]["status"], "pending");
    assert!(crate::units::move_hooks::lease(&source, "u-sample")?.is_none());
    let saved: Record = serde_json::from_str(&source.query_row(
        "SELECT payload FROM move_records WHERE role='source'",
        [],
        |row| row.get::<_, String>(0),
    )?)?;
    assert_eq!(saved, restored);
    Ok(())
}

#[test]
fn returning_prepared_copy_is_quarantined_and_cannot_start_or_mutate() -> TestResult {
    let (mut source, mut destination) = rollback_hosts(6)?;
    exchange_rollback_hosts(&mut source, &mut destination)?;
    let late_start = cutover_step(&destination, 6)?;
    force_rollback(&mut source)?;
    exchange_rollback_hosts(&mut source, &mut destination)?;
    let peer = record(&destination, Role::Destination)?;
    assert!(rollback::quarantined(&peer));
    assert_eq!(peer.state, State::Prepared);
    assert!(intent(&mut destination, &late_start).is_err());
    assert!(crate::units::move_hooks::require_input_available(&destination, "u-sample").is_err());
    assert!(crate::units::move_hooks::require_available(&destination, "u-sample").is_err());
    assert_eq!(
        record(&source, Role::Source)?.report["reconciliation"]["status"],
        "complete"
    );
    let decisions: i64 =
        source.query_row("SELECT count(*) FROM decisions", [], |row| row.get(0))?;
    assert_eq!(decisions, 0);
    Ok(())
}

#[test]
fn live_destination_reconciliation_preserves_both_copies_until_salvaged_choice() -> TestResult {
    for winner in ["host-test", "host-peer"] {
        let (mut source, mut destination) = rollback_hosts(9)?;
        force_rollback(&mut source)?;
        exchange_rollback_hosts(&mut source, &mut destination)?;
        let peer = record(&destination, Role::Destination)?;
        assert_eq!(peer.state, State::Live);
        assert!(rollback::quarantined(&peer));
        assert!(
            crate::units::move_hooks::require_runner_available(&destination, "u-sample").is_err()
        );
        let controller = record(&source, Role::Source)?;
        let decision = controller.report["reconciliation"]["decision"]
            .as_str()
            .ok_or("decision missing")?;
        let count: i64 =
            source.query_row("SELECT count(*) FROM decisions", [], |row| row.get(0))?;
        exchange_rollback_hosts(&mut source, &mut destination)?;
        assert_eq!(
            source.query_row("SELECT count(*) FROM decisions", [], |row| row
                .get::<_, i64>(0))?,
            count
        );
        assert_eq!(count, 1);
        let asker: String = source.query_row(
            "SELECT asker FROM decisions WHERE id=?1",
            [decision],
            |row| row.get(0),
        )?;
        assert_eq!(
            serde_json::from_str::<Value>(&asker)?,
            json!({"kind":"core","label":"moves"})
        );
        let decisions = storage::read_decisions(&source, std::time::Instant::now(), 1024 * 1024)?;
        assert_eq!(
            serde_json::to_value(&decisions[0].input.asker)?,
            json!({"kind":"core","label":"moves"})
        );
        source.execute(
            "UPDATE decisions SET status='answered',answer=?2,answered_at=1004 WHERE id=?1",
            params![decision, format!("Keep {winner}")],
        )?;
        store::apply(
            &mut source,
            Request::Reconcile {
                id: controller.binding.id.clone(),
            },
            1005,
        )?;
        let controller = record(&source, Role::Source)?;
        let loser_role = if winner == "host-test" {
            Role::Destination
        } else {
            Role::Source
        };
        exchange_rollback_hosts(&mut source, &mut destination)?;
        let loser = if loser_role == Role::Source {
            &mut source
        } else {
            &mut destination
        };
        assert!(
            store::apply(
                loser,
                Request::Reconciled {
                    id: controller.binding.id.clone(),
                    role: loser_role,
                    salvage: None,
                    stopped: true,
                },
                1006
            )
            .is_err()
        );
        store::apply(
            loser,
            Request::Reconciled {
                id: controller.binding.id.clone(),
                role: loser_role,
                salvage: Some("synthetic-salvage-receipt".into()),
                stopped: true,
            },
            1007,
        )?;
        exchange_rollback_hosts(&mut source, &mut destination)?;
        let winner_role = if winner == "host-test" {
            Role::Source
        } else {
            Role::Destination
        };
        let connection = if winner_role == Role::Source {
            &mut source
        } else {
            &mut destination
        };
        store::apply(
            connection,
            Request::Reconciled {
                id: controller.binding.id.clone(),
                role: winner_role,
                salvage: None,
                stopped: false,
            },
            1008,
        )?;
        exchange_rollback_hosts(&mut source, &mut destination)?;
        if loser_role == Role::Source {
            store::apply(
                &mut source,
                Request::Reconciled {
                    id: controller.binding.id.clone(),
                    role: Role::Source,
                    salvage: Some("synthetic-salvage-receipt".into()),
                    stopped: true,
                },
                1009,
            )?;
        }
        assert_eq!(
            record(&source, Role::Source)?.report["reconciliation"]["status"],
            "complete"
        );
        let loser = if loser_role == Role::Source {
            &source
        } else {
            &destination
        };
        assert!(rollback::quarantined(&record(loser, loser_role)?));
        assert!(crate::units::move_hooks::require_input_available(loser, "u-sample").is_err());
        let winner = if winner_role == Role::Source {
            &source
        } else {
            &destination
        };
        assert!(!rollback::quarantined(&record(winner, winner_role)?));
        assert!(crate::units::move_hooks::lease(winner, "u-sample")?.is_none());
    }
    Ok(())
}

#[test]
fn destination_down_rollback_restores_source_launch_without_abort_receipt() -> TestResult {
    let (mut source, _) = rollback_hosts(6)?;
    let restored = advance(
        &mut source,
        Role::Source,
        Phase::Freeze,
        State::RollingBack,
        Evidence::ForcedDestinationDown {
            host: "host-peer".into(),
        },
    )?;
    let spec: crate::units::Spec = serde_json::from_value(json!({
        "role":"sample","runtime":"synthetic","cwd":"/fixture/work","permissions":"ask",
        "framework":"none","tags":{},"capabilities":[],"oneshot":false,
        "launch":{"unit":"sample","cwd":"/fixture/work","unit_dir":"/fixture/unit",
            "mode":"interactive","permission":"ask","allow":[],"session_id":"session-test",
            "resume_id":"session-test","extra_dirs":[],"env":{}}
    }))?;
    source.execute(
        "UPDATE units SET phase='stopped',spec=?1",
        [serde_json::to_string(&spec)?],
    )?;
    source.execute("DELETE FROM move_steps WHERE phase='peer'", [])?;
    let Reply::Launch { unit, launch } = store::apply(
        &mut source,
        Request::UnitLaunch {
            id: restored.binding.id.clone(),
            driver: restored.driver.clone(),
            launch: "a123456789abcdef0123456789abcdef".into(),
            rollback: true,
            spec: Box::new(spec),
        },
        1004,
    )?
    else {
        return Err("missing source restore intent".into());
    };
    assert_eq!(unit.host, "host-test");
    assert_eq!(unit.session_id.as_deref(), Some("session-test"));
    assert_eq!(unit.spec.permissions, "ask");
    assert_eq!(launch.phase, "intent");
    assert_eq!(record(&source, Role::Source)?.state, State::RollingBack);
    Ok(())
}

#[test]
fn destination_contact_fences_unknown_continuation_without_replaying_it() -> TestResult {
    let (mut source, mut destination) = rollback_hosts(8)?;
    let go = cutover_step(&destination, 8)?;
    intent(&mut destination, &go)?;
    resolve(&mut destination, &go, Outcome::Unknown, Evidence::None)?;
    force_rollback(&mut source)?;
    exchange_rollback_hosts(&mut source, &mut destination)?;
    assert!(
        resolve(
            &mut destination,
            &go,
            Outcome::Completed,
            go.evidence.clone()
        )
        .is_err()
    );
    assert!(intent(&mut destination, &go).is_err());
    let Reply::View(view) = store::apply(
        &mut destination,
        Request::Inspect {
            id: go.key.move_id.clone(),
        },
        1005,
    )?
    else {
        return Err("missing view".into());
    };
    assert!(
        view.attempts
            .iter()
            .any(|attempt| attempt.step.key == go.key && attempt.outcome == Outcome::Unknown)
    );
    assert_eq!(
        record(&destination, Role::Destination)?.state,
        State::Verified
    );
    Ok(())
}

#[test]
fn returning_unknown_start_requires_reconciliation_before_any_launch_recovery() -> TestResult {
    let (mut source, mut destination) = rollback_hosts(6)?;
    exchange_rollback_hosts(&mut source, &mut destination)?;
    let start = cutover_step(&destination, 6)?;
    intent(&mut destination, &start)?;
    assert_eq!(
        record(&destination, Role::Destination)?.state,
        State::Prepared
    );
    assert!(
        record(&destination, Role::Destination)?
            .destination_launch
            .is_some()
    );
    force_rollback(&mut source)?;
    exchange_rollback_hosts(&mut source, &mut destination)?;
    assert!(rollback::quarantined(&record(
        &destination,
        Role::Destination
    )?));
    assert!(record(&source, Role::Source)?.report["reconciliation"]["decision"].is_string());
    assert!(
        resolve(
            &mut destination,
            &start,
            Outcome::Completed,
            start.evidence.clone()
        )
        .is_err()
    );
    assert!(intent(&mut destination, &start).is_err());
    Ok(())
}

#[test]
fn destination_failure_reason_survives_abort_and_source_restoration() -> TestResult {
    let mut connection = database()?;
    setup(&mut connection)?;
    for index in 0..7 {
        let step = cutover_step(&connection, index)?;
        intent(&mut connection, &step)?;
        resolve(
            &mut connection,
            &step,
            Outcome::Completed,
            step.evidence.clone(),
        )?;
    }
    let verify = cutover_step(&connection, 7)?;
    intent(&mut connection, &verify)?;
    let driver = record(&connection, Role::Destination)?.driver;
    store::apply(
        &mut connection,
        Request::Resolve {
            key: verify.key,
            driver,
            outcome: Outcome::Failed,
            failure: Some("resumed session is blocked by trust".into()),
            evidence: Box::new(Evidence::None),
        },
        1003,
    )?;
    let destination = advance(
        &mut connection,
        Role::Destination,
        Phase::Finalize,
        State::Aborted,
        Evidence::Stopped {
            launch: "launch-destination".into(),
            process_identity: "verified-stopped-process".into(),
        },
    )?;
    let reason = Some("resumed session is blocked by trust");
    assert_eq!(destination.failed_phase, Some(Phase::Verify));
    assert_eq!(destination.error.as_deref(), reason);
    assert!(matches!(
        crate::units::move_hooks::require_available(&connection, "u-sample"),
        Err(Error::InvalidRequest("unit_moving"))
    ));
    advance(
        &mut connection,
        Role::Source,
        Phase::Freeze,
        State::RollingBack,
        Evidence::Destination(DestinationProof {
            binding: destination.binding,
            manifest_sha256: destination.manifest_sha256.ok_or(Error::Refused)?,
            destination_revision: destination.revision,
            state: State::Aborted,
            process_stopped: true,
        }),
    )?;
    let source = advance(
        &mut connection,
        Role::Source,
        Phase::Finalize,
        State::RolledBack,
        Evidence::Restored {
            launch: "restored-source".into(),
            receipt: "verified-native-receipt".into(),
        },
    )?;
    crate::units::move_hooks::require_available(&connection, "u-sample")?;
    assert_eq!(source.failed_phase, Some(Phase::Verify));
    assert_eq!(source.error.as_deref(), reason);
    Ok(())
}

#[test]
fn source_move_preserves_unsettled_queue_before_lease() -> TestResult {
    for status in ["pending", "delivering"] {
        let mut connection = database()?;
        let payload =
            json!({"messages":[{"id":"message-fixture","text":"exact input","status":status}]})
                .to_string();
        connection.execute(
            "INSERT INTO delivery_queues VALUES('u-sample',1,?1)",
            [&payload],
        )?;
        assert!(matches!(
            store::apply(
                &mut connection,
                Request::Create(Box::new(create(Role::Source))),
                1000
            ),
            Err(storage::Error::DeliveryCode("busy"))
        ));
        let stored: String =
            connection.query_row("SELECT payload FROM delivery_queues", [], |row| row.get(0))?;
        assert_eq!(stored, payload);
        let leases: i64 =
            connection.query_row("SELECT count(*) FROM move_unit_leases", [], |row| {
                row.get(0)
            })?;
        assert_eq!(leases, 0);
        let revision: i64 =
            connection.query_row("SELECT revision FROM units", [], |row| row.get(0))?;
        assert_eq!(revision, 1);
    }
    Ok(())
}

#[test]
fn destination_trust_receipt_requires_current_unfrozen_reservation_authority() -> TestResult {
    let mut connection = database()?;
    setup(&mut connection)?;
    let destination = record(&connection, Role::Destination)?;
    for mismatch in ["driver", "revision", "unowned", "kind"] {
        let mut driver = destination.driver.clone();
        let mut revision = destination.revision;
        let mut created = vec![json!({"kind":"trust","path":"/fixture/destination"})];
        if mismatch == "driver" {
            driver.epoch += 1;
        }
        if mismatch == "revision" {
            revision += 1;
        }
        if mismatch == "kind" {
            created[0]["kind"] = json!("other");
        }
        assert!(
            store::apply(
                &mut connection,
                Request::DestinationTrust {
                    id: destination.binding.id.clone(),
                    driver,
                    revision,
                    created,
                    workspace_created: mismatch != "unowned",
                    runtime_dialog: false,
                },
                1001
            )
            .is_err()
        );
        assert_eq!(
            record(&connection, Role::Destination)?.revision,
            destination.revision
        );
    }
    store::apply(
        &mut connection,
        Request::DestinationTrust {
            id: destination.binding.id.clone(),
            driver: destination.driver.clone(),
            revision: destination.revision,
            created: vec![json!({"kind":"trust","path":"/fixture/destination"})],
            workspace_created: true,
            runtime_dialog: false,
        },
        1001,
    )?;
    let prepared = record(&connection, Role::Destination)?;
    assert_eq!(prepared.report["trust_prepared"], true);
    assert_eq!(prepared.report["created"][0]["kind"], "trust");
    assert!(record(&connection, Role::Source)?.freeze.is_none());
    advance(
        &mut connection,
        Role::Source,
        Phase::Quiesce,
        State::Quiescing,
        Evidence::None,
    )?;
    advance(
        &mut connection,
        Role::Source,
        Phase::Freeze,
        State::Frozen,
        Evidence::Frozen(freeze()),
    )?;
    assert!(
        store::apply(
            &mut connection,
            Request::DestinationTrust {
                id: prepared.binding.id,
                driver: prepared.driver,
                revision: prepared.revision,
                created: vec![],
                workspace_created: true,
                runtime_dialog: true,
            },
            1003
        )
        .is_err()
    );
    Ok(())
}
