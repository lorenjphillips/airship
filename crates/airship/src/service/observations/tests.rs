use super::*;
use crate::service::units::start_tests::{Fixture, TestResult};

fn units() -> Result<Vec<Unit>, Box<dyn std::error::Error>> {
    (0..20)
        .map(|index| {
            let launch = json!({"unit":"fixture","cwd":"/fixture","unit_dir":"/fixture",
                "mode":"tui","model":null,"effort":null,"permission":"ask",
                "allow":[],"brief":null,"prompt":null,"session_id":null,
                "resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}});
            Ok(serde_json::from_value(json!({
                "id":format!("unit-{index}"),"name":format!("unit-{index}"),
                "host":"fixture","launch_id":format!("launch-{index}"),
                "session_id":null,"pane":null,"phase":"live","diagnostic":null,
                "revision":1,"started":1,"closed":null,"operation_id":"fixture",
                "spec":{"role":"fixture","runtime":"stub","cwd":"/fixture",
                    "tier":null,"model":null,"effort":null,
                    "permissions":"ask","framework":"none","parent":null,
                    "tags":{},"capabilities":[],"oneshot":false,
                    "launch":launch}
            }))?)
        })
        .collect()
}

#[test]
fn child_churn_preserves_completed_sibling_file_discovery() {
    use airship_engine::host::process::{NativeStartIdentity, ProcessIdentity};
    use airship_engine::runtimes::OpenFile;
    let process = |pid| ProcessIdentity {
        boot_id: "fixture".into(),
        pid,
        start: NativeStartIdentity::LinuxTicks(u64::from(pid)),
        uid: 1000,
    };
    let file = |process| OpenFile {
        process,
        path: "/fixture/session.jsonl".into(),
        device: 1,
        inode: 1,
    };
    let mut pending = Discovery {
        launch: "fixture".into(),
        pane: "%1".into(),
        session: None,
        revision: 1,
        processes: vec![process(1), process(2), process(3), process(4)],
        tree: observations::process::DescendantDiscovery::default(),
        tree_ready: true,
        opened: vec![file(process(1)), file(process(2)), file(process(3))],
        next: 3,
        verification: None,
    };
    for pid in 5..25 {
        pending.reconcile_processes(vec![process(1), process(pid), process(2), process(4)]);
        assert_eq!(pending.next, 2);
        assert_eq!(pending.processes[..2], [process(1), process(2)]);
        assert_eq!(pending.opened, vec![file(process(1)), file(process(2))]);
    }
}

#[test]
fn startup_hook_cannot_publish_idle_before_complete_native_observation() {
    let mut data = json!({"state":"idle"});
    assert_eq!(hook_activity(&data), "unknown");
    data["complete"] = json!(false);
    assert_eq!(hook_activity(&data), "unknown");
    data["complete"] = json!(true);
    assert_eq!(hook_activity(&data), "idle");
    data["continuation"] = json!(true);
    assert_eq!(hook_activity(&data), "unknown");
    data["state"] = json!("working");
    assert_eq!(hook_activity(&data), "working");
    data["state"] = json!("waiting");
    assert_eq!(hook_activity(&data), "needs_you");
    data["state"] = json!("ended");
    assert_eq!(hook_activity(&data), "stopped");
}

#[test]
fn startup_hook_preserves_verified_first_input_without_inventing_transcript() {
    let mut data = json!({"state":"idle","complete":false,"reconciliation":true,"first_input_ready":true,"transcript":"/fixture/expected.jsonl","observation":{"activity":"idle","reason":"Ready for first message","session_id":"fixture","transcript":null,"turn_active":false,"blocked":null,"draft":"","last_message":""}});
    assert_eq!(
        hook_observation("SessionStart", &data, "fixture", 1),
        data["observation"]
    );
    data["first_input_ready"] = json!(false);
    assert_eq!(
        hook_observation("SessionStart", &data, "fixture", 1)["activity"],
        "unknown"
    );
    data["first_input_ready"] = json!(true);
    for state in ["working", "waiting", "ended"] {
        data["state"] = json!(state);
        assert_ne!(
            hook_observation("SessionStart", &data, "fixture", 1)["activity"],
            "idle"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn hook_keeps_the_last_read_draft_until_a_prompt_is_submitted() -> Result<(), ErrorRecord> {
    let mut data = json!({"state":"idle","complete":true,
        "observation":{"activity":"idle","session_id":"fixture","draft":"typed by a person"}});
    for event in ["Notification", "Stop", "StopFailure", "PreCompact"] {
        let observed = hook_observation(event, &data, "fixture", 1);
        assert_eq!(observed["draft"], "typed by a person", "{event}");
    }
    let adapter = airship_engine::runtimes::ReadAdapter::Claude;
    let event = "UserPromptSubmit";
    for (prompt, complete, reads, draft) in [
        ("older prompt", true, 1, "typed by a person"),
        ("typed by a person", false, 1, "typed by a person"),
        ("typed by a person", true, 0, ""),
    ] {
        let payload = json!({"session_id":"fixture","prompt":prompt});
        let mut submitted = adapter
            .hook(event, &payload, "fixture", 2)
            .ok_or_else(|| error("internal", "fixture hook rejected"))?;
        submitted["complete"] = json!(complete);
        submitted["observation"] = data["observation"].clone();
        let mut captures = 0;
        hooks::observe_hook(adapter, event, &payload, &mut submitted, "fixture", async {
            captures += 1;
            Ok(Some("❯ typed by a person".into()))
        })
        .await?;
        let observed = &submitted["observation"];
        assert_eq!(observed["turn_active"], true);
        assert_eq!((captures, observed["draft"].as_str()), (reads, Some(draft)));
    }
    data["observation"] = Value::Null;
    assert_eq!(hook_observation("Stop", &data, "fixture", 1)["draft"], "");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn duplicate_file_notifications_do_not_repeat_observation_work()
-> Result<(), Box<dyn std::error::Error>> {
    let units = units()?;
    let live = vec![&units[0]];
    let root = std::env::temp_dir().join(airship_engine::units::new_launch_id()?);
    std::fs::create_dir(&root)?;
    let path = root.join("session.jsonl");
    std::fs::write(&path, b"first")?;
    let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
    files.watcher = None;
    files.set_transcript(units[0].launch_id.clone(), path.clone());
    assert_eq!(files.select(&live, 0, None), Some(0));
    files
        .changes
        .lock()
        .map_err(|_| "changes lock")?
        .paths
        .insert(path.clone());
    assert_eq!(files.select(&live, 0, None), None);
    std::fs::write(&path, b"changed content")?;
    files
        .changes
        .lock()
        .map_err(|_| "changes lock")?
        .paths
        .insert(path);
    assert_eq!(files.select(&live, 0, None), Some(0));
    assert!(files.fresh);
    let launch = &units[0].launch_id;
    files.working.insert(launch.clone());
    files.dirty.insert(launch.clone());
    assert_eq!(files.select(&live, 0, None), None);
    assert!(
        files.retry_soon(),
        "a held change must keep the observer awake"
    );
    tokio::time::advance(TRANSCRIPT_FLOOR).await;
    assert_eq!(files.select(&live, 0, None), Some(0));
    assert!(files.fresh);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn registration_reuses_paths_and_rearms_replacements_and_rescans()
-> Result<(), Box<dyn std::error::Error>> {
    let units = units()?;
    let live = vec![&units[0]];
    let launch = &units[0].launch_id;
    let root = std::env::temp_dir().join(airship_engine::units::new_launch_id()?);
    std::fs::create_dir(&root)?;
    let first = root.join("first.jsonl");
    let second = root.join("second.jsonl");
    std::fs::write(&first, b"first")?;
    std::fs::write(&second, b"second")?;
    let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
    files.watcher.as_ref().ok_or("native watcher unavailable")?;
    files.set_transcript(launch.clone(), first.clone());
    assert_eq!(files.select(&live, 0, None), Some(0));
    assert!(
        files
            .roots
            .contains(watch_root(&first).ok_or("watch root")?)
    );
    let cached = files
        .wanted
        .first()
        .ok_or("registered path")?
        .as_os_str()
        .as_encoded_bytes()
        .as_ptr();
    files.select(&live, 0, None);
    assert_eq!(
        cached,
        files
            .wanted
            .first()
            .ok_or("registered path")?
            .as_os_str()
            .as_encoded_bytes()
            .as_ptr()
    );
    files.set_transcript(launch.clone(), second.clone());
    files.checked.remove(launch);
    assert_eq!(files.select(&live, 0, None), Some(0));
    assert!(
        files
            .wanted
            .contains(watch_root(&second).ok_or("watch root")?)
    );
    assert!(
        files
            .roots
            .contains(watch_root(&second).ok_or("watch root")?)
    );
    files.changes.lock().map_err(|_| "changes lock")?.rescan = true;
    assert_eq!(files.select(&live, 0, None), Some(0));
    assert!(
        files
            .roots
            .contains(watch_root(&second).ok_or("watch root")?)
    );
    assert_eq!(files.select(&[], 0, None), None);
    assert!(files.checked.is_empty());
    assert!(files.stamps.is_empty());
    assert!(files.transcripts.is_empty());
    assert!(files.active.is_empty());
    assert!(files.roots.is_empty());
    drop(files);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn directory_change_schedules_every_transcript() -> Result<(), Box<dyn std::error::Error>> {
    let units = units()?;
    let live: Vec<_> = units.iter().collect();
    let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
    files.watcher = None;
    for unit in &units {
        files.set_transcript(
            unit.launch_id.clone(),
            PathBuf::from(format!("/fixture/{}.jsonl", unit.id)),
        );
        files
            .checked
            .insert(unit.launch_id.clone(), tokio::time::Instant::now());
    }
    files
        .changes
        .lock()
        .map_err(|_| "changes lock")?
        .paths
        .insert("/fixture".into());
    let mut selected = BTreeSet::new();
    for index in 0..units.len() {
        selected.insert(
            files
                .select(&live, index, None)
                .ok_or("lost directory change")?,
        );
    }
    assert_eq!(selected.len(), units.len());
    assert_eq!(files.select(&live, 0, None), None);
    Ok(())
}

#[tokio::test]
async fn native_file_changes_refresh_transcript_observations() -> TestResult {
    async fn refresh(
        changed: &tokio::sync::Notify,
        files: &mut FileWatches,
        live: &[&Unit],
    ) -> Result<(), tokio::time::error::Elapsed> {
        tokio::time::timeout(crate::service::tests::HANG_GUARD, async {
            loop {
                changed.notified().await;
                if files.select(live, 0, None) == Some(0) {
                    assert!(files.fresh);
                    return;
                }
            }
        })
        .await
    }

    let fixture = Fixture::new()?;
    let root = fixture.0.canonicalize()?;
    let path = root.join("session.jsonl");
    let renamed = root.join("renamed.jsonl");
    let units = units().map_err(|error| std::io::Error::other(error.to_string()))?;
    let live = [&units[0]];
    let launch = &units[0].launch_id;
    let changed = Arc::new(tokio::sync::Notify::new());
    let mut files = FileWatches::new(changed.clone());
    files.watcher.as_ref().ok_or("native watcher unavailable")?;
    files.set_transcript(launch.clone(), path.clone());
    assert_eq!(files.select(&live, 0, None), Some(0));

    std::fs::write(&path, b"first")?;
    if cfg!(target_os = "macos") {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(files.select(&live, 0, None), Some(0));
        assert!(files.fresh);
        tokio::time::resume();
    } else {
        refresh(&changed, &mut files, &live)
            .await
            .map_err(|_| "creation did not refresh the observation")?;
    }

    std::fs::rename(&path, &renamed)?;
    refresh(&changed, &mut files, &live)
        .await
        .map_err(|_| "rename did not refresh the observation")?;
    files.set_transcript(launch.clone(), renamed.clone());
    assert_eq!(files.select(&live, 0, Some(launch)), Some(0));
    std::fs::remove_file(renamed)?;
    refresh(&changed, &mut files, &live)
        .await
        .map_err(|_| "removal did not refresh the observation")?;
    Ok(())
}

#[test]
fn discovery_continuation_observes_current_screen() -> Result<(), Box<dyn std::error::Error>> {
    use airship_engine::runtimes::ReadAdapter;
    let unit = units()?.remove(0);
    let frame = "Quick safety check: Is this a project you created or one you trust?\n❯ No, exit\n  Yes, I trust this folder\nEnter to confirm · Esc to cancel";
    let turn = deferred(&unit, &json!({}), ReadAdapter::Claude, frame);
    assert_eq!(turn.observation.activity, "needs_you");
    assert_eq!(
        turn.observation
            .blocked
            .as_ref()
            .map(|block| block.kind.as_str()),
        Some("trust")
    );
    let state = json!({"observation":turn.observation});
    let cleared = deferred(&unit, &state, ReadAdapter::Claude, "❯ ");
    assert!(cleared.observation.blocked.is_none());
    assert_eq!(cleared.observation.activity, "unknown");
    let working = deferred(
        &unit,
        &state,
        ReadAdapter::Codex,
        "• Working (esc to interrupt)\n❯ ",
    );
    assert_eq!(working.observation.activity, "working");
    assert_eq!(working.observation.turn_active, Some(true));
    assert!(working.continuation && !working.complete && !working.first_input_ready);
    Ok(())
}

#[test]
fn unchanged_reread_keeps_the_settled_projection_during_verification()
-> Result<(), Box<dyn std::error::Error>> {
    let unit = units()?.remove(0);
    let previous = json!({
        "complete": true, "degraded": null, "offset": 64,
        "observation": {"activity":"idle","reason":"","since":7,"blocked":null,"draft":"",
            "turn_active":false,"session_id":"session","transcript":"/fixture/rollout.jsonl",
            "ctx_tokens":12,"last_message":"done","model_seen":"synthetic-model"},
    });
    let mut turn = deferred(
        &unit,
        &previous,
        airship_engine::runtimes::ReadAdapter::Codex,
        "",
    );
    turn.observation = serde_json::from_value(previous["observation"].clone())?;
    turn.continuation = false;
    turn.complete = true;
    turn.offset = 64;
    assert!(settled(&previous, &turn));
    turn.offset = 96;
    assert!(!settled(&previous, &turn));
    turn.offset = 64;
    turn.observation.activity = "working".into();
    assert!(!settled(&previous, &turn));
    turn.observation.activity = "idle".into();
    let mut unverified = previous.clone();
    unverified["complete"] = json!(false);
    assert!(!settled(&unverified, &turn));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn shared_pane_snapshot_does_not_extend_fallback_deadline()
-> Result<(), Box<dyn std::error::Error>> {
    let units = units()?;
    let live = vec![&units[0]];
    let launch = &units[0].launch_id;
    let path = PathBuf::from("/fixture/transcript.jsonl");
    let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
    files.watcher = None;
    files.set_transcript(launch.clone(), path.clone());
    files
        .roots
        .insert(watch_root(&path).ok_or("watch root missing")?.to_path_buf());
    let now = tokio::time::Instant::now();
    files
        .checked
        .insert(launch.clone(), now - Duration::from_secs(29));
    assert_eq!(files.select(&live, 0, None), None);
    files.observed_terminal(launch, now - Duration::from_secs(31));
    assert_eq!(files.select(&live, 0, None), Some(0));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn blocked_screen_is_polled_before_watched_transcript_deadline()
-> Result<(), Box<dyn std::error::Error>> {
    let units = units()?;
    let live = vec![&units[0]];
    let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
    files.watcher = None;
    files.set_transcript(
        units[0].launch_id.clone(),
        "/fixture/transcript.jsonl".into(),
    );
    files.roots.insert(
        watch_root(Path::new("/fixture/transcript.jsonl"))
            .ok_or("watch root missing")?
            .to_path_buf(),
    );
    files.checked.insert(
        units[0].launch_id.clone(),
        tokio::time::Instant::now() - Duration::from_secs(2),
    );
    assert_eq!(files.select(&live, 0, None), None);
    files.attention.insert(units[0].launch_id.clone());
    assert_eq!(files.select(&live, 0, None), Some(0));
    assert_eq!(files.select(&live, 0, None), None);
    files.attention.clear();
    files.checked.insert(
        units[0].launch_id.clone(),
        tokio::time::Instant::now() - Duration::from_secs(2),
    );
    assert_eq!(files.select(&live, 0, None), None);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn stalled_reconciliation_keeps_the_one_second_screen_poll()
-> Result<(), Box<dyn std::error::Error>> {
    let units = units()?;
    let live = vec![&units[0]];
    let launch = units[0].launch_id.clone();
    let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
    files.watcher = None;
    assert_eq!(files.select(&live, 0, None), Some(0));
    for _ in 0..8 {
        files.followup(&launch, true, false);
    }
    assert!(
        files
            .retry
            .get(&launch)
            .is_some_and(|at| *at > tokio::time::Instant::now() + Duration::from_secs(4))
    );
    assert_eq!(files.select(&live, 0, None), None);
    files.checked.insert(
        launch.clone(),
        tokio::time::Instant::now() - Duration::from_secs(1),
    );
    assert_eq!(files.select(&live, 0, None), Some(0));
    assert_eq!(files.select(&live, 0, None), None);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn due_input_attention_precedes_retained_unit_fallback()
-> Result<(), Box<dyn std::error::Error>> {
    let mut units = units()?;
    for unit in &mut units[..19] {
        unit.phase = "stopped".into();
    }
    let live: Vec<_> = units.iter().collect();
    let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
    files.watcher = None;
    for unit in &units {
        files.checked.insert(
            unit.launch_id.clone(),
            tokio::time::Instant::now() - Duration::from_secs(2),
        );
    }
    files.attention.insert(units[19].launch_id.clone());
    assert_eq!(files.select(&live, 0, None), Some(19));
    assert_eq!(files.select(&live, 0, None), Some(0));
    Ok(())
}

#[test]
fn unobserved_live_launch_precedes_retained_unit_fallback() -> Result<(), Box<dyn std::error::Error>>
{
    let mut units = units()?;
    for unit in &mut units[..19] {
        unit.phase = "stopped".into();
    }
    let live: Vec<_> = units.iter().collect();
    let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
    files.watcher = None;
    assert_eq!(files.select(&live, 0, None), Some(19));
    assert_eq!(files.select(&live, 0, None), Some(0));
    Ok(())
}

#[test]
fn discovery_continuation_precedes_other_due_units() -> Result<(), Box<dyn std::error::Error>> {
    let units = units()?;
    let live: Vec<_> = units.iter().collect();
    let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
    assert_eq!(files.select(&live, 0, Some(&units[19].launch_id)), Some(19));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn codex_discovery_resumes_after_verification_budget_expires()
-> Result<(), Box<dyn std::error::Error>> {
    let unit = units()?.remove(0);
    let root = std::env::temp_dir().join(format!(
        "airship-discovery-{}",
        airship_engine::operations::random_hex(8)?
    ));
    std::fs::create_dir(&root)?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        use airship_engine::{
            host::process::{NativeStartIdentity, ProcessIdentity},
            runtimes::{OpenFile, ReadAdapter},
        };
        let root = root.canonicalize()?;
        let directory = root.join("sessions/2000/01/01");
        std::fs::create_dir_all(&directory)?;
        let session = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let path = directory.join(format!("rollout-2000-01-01T00-00-00-{session}.jsonl"));
        std::fs::write(
            &path,
            format!(
                "{}\n",
                json!({
                    "type":"session_meta", "payload":{"id":session,"cwd":root,"source":"cli"}
                })
            ),
        )?;
        let process = ProcessIdentity {
            pid: 900001,
            uid: 501,
            boot_id: "fixture-boot".into(),
            start: NativeStartIdentity::LinuxTicks(123),
        };
        let identity = airship_engine::runtimes::codex::session::FileIdentity::at(&path)?;
        let opened = vec![OpenFile {
            process: process.clone(),
            path: path.clone(),
            device: identity.device,
            inode: identity.inode,
        }];
        let pending = Discovery {
            launch: unit.launch_id.clone(),
            pane: "%1".into(),
            session: None,
            revision: unit.revision,
            processes: vec![process],
            tree: observations::process::DescendantDiscovery::default(),
            tree_ready: true,
            opened: vec![],
            next: 1,
            verification: None,
        };
        let discovery = std::sync::Mutex::new(None);
        let turn = defer_discovery(
            &discovery,
            pending,
            opened,
            &unit,
            &json!({}),
            ReadAdapter::Codex,
            "❯ ",
        )
        .map_err(|failure| failure.message)?;
        assert!(turn.continuation && !turn.complete);
        let resumed = discovery
            .lock()
            .map_err(|_| "discovery lock")?
            .take()
            .ok_or("lost discovery continuation")?;
        assert_eq!(resumed.next, resumed.processes.len());
        assert!(resumed.verification.is_none());
        let adapter = ReadAdapter::Codex;
        let mut reader = adapter.reader(None);
        let turn = reader.poll(&ReadInput {
            config: &root,
            cwd: &root,
            launch: &resumed.launch,
            pane: &resumed.pane,
            pane_pid: 900001,
            processes: &resumed.processes,
            opened: &resumed.opened,
            expected_session: None,
            frame: "❯ ",
            running: true,
            recent: false,
            now: 946684800,
            state: &json!({}),
        });
        assert!(turn.complete);
        assert_eq!(turn.observation.activity, "idle");
        assert_eq!(turn.observation.session_id.as_deref(), Some(session));
        assert_eq!(turn.observation.transcript.as_deref(), path.to_str());
        let verification = Verification {
            turn,
            path: path.display().to_string(),
            stamp: reader.verification_stamp(&path).ok_or("missing stamp")?,
            opened: resumed.opened.clone(),
            frame: "❯ ".into(),
            activity_at: 1,
        };
        assert!(verification.matches(&reader, "❯ ", 1, &resumed.opened));
        assert!(!verification.matches(&reader, "❯ draft", 1, &resumed.opened));
        assert!(!verification.matches(&reader, "❯ ", 2, &resumed.opened));
        assert!(!verification.matches(&reader, "❯ ", 1, &[]));
        let other = OpenFile {
            path: directory.join("rollout-11111111-2222-3333-4444-555555555555.jsonl"),
            ..resumed.opened[0].clone()
        };
        assert!(!verification.matches(&reader, "❯ ", 1, &[resumed.opened[0].clone(), other]));
        assert!(adapter.observation_candidate(&root, &path));
        for name in ["trace.log", "state.db", "sessions/log.jsonl"] {
            assert!(!adapter.observation_candidate(&root, &root.join(name)));
        }
        let mut changed = resumed.opened.clone();
        changed[0].process.pid += 1;
        let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
        let before = reader.read_position();
        for _ in 0..2 {
            assert_eq!(files.select(&[&unit], 0, Some(&unit.launch_id)), Some(0));
            assert!(!verification.matches(&reader, "❯ ", 1, &changed));
            let progress = followup_progress(&reader, before, true, true);
            files.followup(&unit.launch_id, true, progress);
            assert_eq!(files.select(&[&unit], 0, None), None);
        }
        assert_eq!(files.stalls.get(&unit.launch_id), Some(&2));
        let original = std::fs::read_to_string(&path)?;
        std::fs::write(&path, original.replace("cli", "api"))?;
        std::fs::File::options()
            .write(true)
            .open(&path)?
            .set_modified(std::time::SystemTime::UNIX_EPOCH)?;
        assert_eq!(std::fs::metadata(&path)?.len(), verification.turn.offset);
        assert!(reader.verification_stamp(&path).is_none());
        assert!(!verification.matches(&reader, "❯ ", 1, &resumed.opened));
        Ok(())
    })();
    std::fs::remove_dir_all(&root)?;
    result
}

#[test]
fn codex_open_rollout_accepts_shared_file_and_rejects_conflicting_identity()
-> Result<(), Box<dyn std::error::Error>> {
    use airship_engine::{
        host::process::{NativeStartIdentity, ProcessIdentity},
        runtimes::{OpenFile, codex::session::FileIdentity},
    };
    let root = std::env::temp_dir().join(format!(
        "airship-open-rollout-{}",
        airship_engine::operations::random_hex(8)?
    ));
    std::fs::create_dir(&root)?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let path = root.join("rollout-time-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.jsonl");
        std::fs::write(&path, b"synthetic rollout\n")?;
        let identity = FileIdentity::at(&path)?;
        let first = OpenFile {
            process: ProcessIdentity {
                pid: 900001,
                uid: 501,
                boot_id: "fixture-boot".into(),
                start: NativeStartIdentity::LinuxTicks(123),
            },
            path: path.clone(),
            device: identity.device,
            inode: identity.inode,
        };
        let second = OpenFile {
            process: ProcessIdentity {
                pid: 900002,
                start: NativeStartIdentity::LinuxTicks(456),
                ..first.process.clone()
            },
            ..first.clone()
        };
        verify_open_rollout(&path, &[first.clone(), second.clone()])
            .map_err(|failure| failure.message)?;
        assert!(verify_open_rollout(&path, &[]).is_err());
        for conflicting in [
            OpenFile {
                device: second.device.wrapping_add(1),
                ..second.clone()
            },
            OpenFile {
                inode: second.inode.wrapping_add(1),
                ..second.clone()
            },
        ] {
            assert!(verify_open_rollout(&path, &[first.clone(), conflicting]).is_err());
        }
        let other = root.join("rollout-time-11111111-2222-3333-4444-555555555555.jsonl");
        std::fs::write(&other, b"different rollout\n")?;
        assert!(verify_open_rollout(&other, &[first.clone(), second.clone()]).is_err());
        std::fs::rename(&path, root.join("previous.jsonl"))?;
        std::fs::write(&path, b"replaced rollout\n")?;
        assert!(verify_open_rollout(&path, &[first, second]).is_err());
        Ok(())
    })();
    std::fs::remove_dir_all(&root)?;
    result
}

#[tokio::test(start_paused = true)]
async fn stalled_follow_up_backs_off_instead_of_spinning() -> Result<(), Box<dyn std::error::Error>>
{
    let units = units()?;
    let live = vec![&units[0]];
    let launch = units[0].launch_id.clone();
    let path = PathBuf::from("/fixture/transcript.jsonl");
    let mut files = FileWatches::new(Arc::new(tokio::sync::Notify::new()));
    files.watcher = None;
    files.set_transcript(launch.clone(), path.clone());
    files
        .roots
        .insert(watch_root(&path).ok_or("watch root missing")?.to_path_buf());
    assert_eq!(files.select(&live, 0, None), Some(0));
    files.followup(&launch, true, true);
    assert_eq!(files.select(&live, 0, None), Some(0));
    for stall in 1..=8 {
        let before = tokio::time::Instant::now();
        files.followup(&launch, true, false);
        assert_eq!(files.select(&live, 0, None), None);
        assert!(!files.retry_soon() || stall <= 3);
        let due = *files.retry.get(&launch).ok_or("retry missing")?;
        assert!(due >= before + retry_delay(stall));
        files.retry.insert(launch.clone(), before);
        assert_eq!(files.select(&live, 0, None), Some(0));
        assert!(files.retry.is_empty());
    }
    assert_eq!(retry_delay(1), Duration::from_millis(250));
    assert_eq!(retry_delay(u32::MAX), Duration::from_secs(8));
    files.followup(&launch, true, false);
    files.dirty.insert(launch.clone());
    assert_eq!(files.select(&live, 0, None), Some(0));
    files.followup(&launch, true, false);
    files.followup(&launch, false, false);
    assert!(files.retry.is_empty() && files.stalls.is_empty());
    Ok(())
}
