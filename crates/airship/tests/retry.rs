use crate::support::Fixture;
use serde_json::Value;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

const WORKERS: usize = 4;
const CALLS: usize = 18;
const RESTARTS: usize = 2;

fn wait_for_idle(
    fixture: &Fixture,
    name: &str,
    previous_launch: Option<&str>,
) -> Result<Value, Box<dyn std::error::Error>> {
    wait_for_activity(fixture, name, "idle", None, previous_launch)
}

fn wait_for_activity(
    fixture: &Fixture,
    name: &str,
    activity: &str,
    reason: Option<&str>,
    previous_launch: Option<&str>,
) -> Result<Value, Box<dyn std::error::Error>> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let reply = fixture
            .run(&["show", name])
            .ok_or("show produced no envelope")?;
        assert_eq!(reply["ok"], true, "{reply}");
        let unit = &reply["data"]["unit"];
        if unit["phase"] == "live"
            && unit["activity"] == activity
            && reason.is_none_or(|reason| unit["reason"] == reason)
            && (activity != "idle" || unit["observation_complete"] == true)
            && unit["launch_id"]
                .as_str()
                .is_some_and(|id| Some(id) != previous_launch)
        {
            return Ok(unit.clone());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "{name} did not reach {activity} {reason:?} after {previous_launch:?}: {unit}"
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn lane_restarts_accept_cli_and_live_settings_guards() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::start("lane-restart", "250")?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let work = fixture.root.join("work");
    let started = fixture
        .run(&[
            "start",
            "probe",
            "--role",
            "lane",
            "--runtime",
            "stub",
            "--idle",
            "--cwd",
            work.to_str().ok_or("path")?,
        ])
        .ok_or("start")?;
    assert_eq!(started["ok"], true, "{started}");
    let first = wait_for_idle(&fixture, "probe", None)?;
    assert_eq!(first["role"], "lane", "{first}");
    let restart = fixture
        .run(&[
            "restart",
            "probe",
            "--launch-id",
            first["launch_id"].as_str().ok_or("launch")?,
        ])
        .ok_or("CLI restart")?;
    assert_eq!(restart["ok"], true, "{restart}");
    let next = wait_for_idle(&fixture, "probe", first["launch_id"].as_str())?;
    let account = fixture
        .run(&["accounts", "add", "stub", "spare"])
        .ok_or("account")?;
    assert_eq!(account["ok"], true, "{account}");
    let target = format!(
        "{}:{}",
        next["host"].as_str().ok_or("host")?,
        next["unit_id"].as_str().ok_or("id")?
    );
    let restart = fixture
        .run(&[
            "restart",
            &target,
            "--launch-id",
            next["launch_id"].as_str().ok_or("launch")?,
            "--conversation-revision",
            &next["conversation_revision"].to_string(),
            "--account",
            "stub:spare",
        ])
        .ok_or("live settings restart")?;
    assert_eq!(restart["ok"], true, "{restart}");
    let switched = wait_for_idle(&fixture, "probe", next["launch_id"].as_str())?;
    assert_eq!(switched["account"], "stub:spare", "{switched}");
    Ok(())
}

#[test]
fn guarded_set_and_restart_refuse_to_discard_pending_settings()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::start("guarded-policy", "250")?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let work = fixture.root.join("work");
    let started = fixture
        .run(&[
            "start",
            "probe",
            "--runtime",
            "stub",
            "--cwd",
            work.to_str().ok_or("path")?,
            "--idle",
        ])
        .ok_or("start")?;
    assert_eq!(started["ok"], true, "{started}");
    let unit = wait_for_idle(&fixture, "probe", None)?;
    let revision = unit["conversation_revision"].as_u64().ok_or("revision")?;
    let stale = fixture
        .run(&[
            "set",
            "probe",
            "--effort",
            "low",
            "--conversation-revision",
            &(revision + 1).to_string(),
        ])
        .ok_or("stale set")?;
    assert_eq!(stale["error"]["code"], "busy", "{stale}");
    assert_eq!(
        stale["error"]["message"],
        "The live conversation changed. Review the session again."
    );
    let interrupt = |revision: u64, dry_run| {
        let revision = revision.to_string();
        let mut args = vec!["interrupt", "probe", "--conversation-revision", &revision];
        if dry_run {
            args.push("--dry-run");
        }
        fixture.run(&args).ok_or("interrupt")
    };
    let stale = interrupt(revision + 1, false)?;
    assert_eq!(stale["error"]["code"], "busy", "{stale}");
    for dry_run in [false, true] {
        let idle = interrupt(revision, dry_run)?;
        assert_eq!(idle["data"]["result"], "not_working", "{idle}");
    }
    let queued = fixture
        .run(&[
            "set",
            "probe",
            "--effort",
            "high",
            "--apply",
            "next-restart",
        ])
        .ok_or("set")?;
    assert_eq!(queued["ok"], true, "{queued}");
    let revision = revision.to_string();
    let set = fixture
        .run(&[
            "set",
            "probe",
            "--effort",
            "low",
            "--conversation-revision",
            &revision,
        ])
        .ok_or("guarded set")?;
    assert_eq!(set["error"]["code"], "busy", "{set}");
    assert_eq!(
        set["error"]["message"],
        "Review pending settings before changing them."
    );
    let restart = fixture
        .run(&["restart", "probe", "--conversation-revision", &revision])
        .ok_or("guarded restart")?;
    assert_eq!(restart["error"]["code"], "busy", "{restart}");
    assert_eq!(
        restart["error"]["message"],
        "Review pending settings before restarting."
    );
    let after = fixture
        .run(&["show", "probe"])
        .ok_or("show pending settings")?;
    assert_eq!(
        after["data"]["unit"]["pending"]["effort"], "high",
        "{after}"
    );
    assert_eq!(after["data"]["unit"]["launch_id"], unit["launch_id"]);
    fixture
        .tmux(&["send-keys", "-R", "-t", "probe"])
        .ok_or("clear screen")?;
    std::fs::remove_file(unit["transcript"].as_str().ok_or("transcript")?)?;
    wait_for_activity(
        &fixture,
        "probe",
        "unknown",
        Some("waiting for input box"),
        None,
    )?;
    let revision = unit["conversation_revision"].as_u64().ok_or("revision")?;
    for dry_run in [false, true] {
        let unknown = interrupt(revision, dry_run)?;
        assert_eq!(unknown["error"]["code"], "busy", "{unknown}");
        assert_eq!(
            unknown["error"]["message"],
            "No working turn could be verified."
        );
    }
    Ok(())
}

#[test]
fn policy_changes_and_dialog_reads_absorb_background_unit_writes()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::start("retry", "20")?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let work = fixture.root.join("work");
    let work = work.to_str().ok_or("temporary path is not text")?;
    let reply = fixture
        .run(&[
            "start",
            "base",
            "--runtime",
            "stub",
            "--cwd",
            work,
            "--idle",
        ])
        .ok_or("start produced no envelope")?;
    assert_eq!(reply["ok"], true, "{}", reply["error"]);
    wait_for_idle(&fixture, "base", None)?;
    let conflicts = Mutex::new(Vec::new());
    let accepted = Mutex::new(0usize);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..RESTARTS {
                let _ = fixture.run(&["restart", "base"]);
            }
        });
        for worker in 0..WORKERS {
            let fixture = &fixture;
            let conflicts = &conflicts;
            let accepted = &accepted;
            scope.spawn(move || {
                for call in 0..CALLS {
                    let effort = ["low", "medium", "high"][(worker + call) % 3];
                    let (label, reply) = match (worker + call) % 3 {
                        0 => ("dialog", fixture.run(&["dialog", "base"])),
                        1 => ("show", fixture.run(&["show", "base"])),
                        _ => (
                            "set",
                            fixture.run(&[
                                "set",
                                "base",
                                "--effort",
                                effort,
                                "--apply",
                                "next-restart",
                            ]),
                        ),
                    };
                    let Some(reply) = reply else {
                        if let Ok(mut conflicts) = conflicts.lock() {
                            conflicts.push(format!("{label}: no envelope"));
                        }
                        continue;
                    };
                    let code = reply["error"]["code"].as_str().unwrap_or_default();
                    let message = reply["error"]["message"].as_str().unwrap_or_default();
                    if matches!(code, "store_busy" | "internal")
                        || message.contains("RevisionChanged")
                        || message.contains("kept changing")
                    {
                        if let Ok(mut conflicts) = conflicts.lock() {
                            conflicts.push(format!("{label}: {code} {message}"));
                        }
                    } else if label == "set"
                        && reply["ok"] == true
                        && let Ok(mut accepted) = accepted.lock()
                    {
                        *accepted += 1;
                    }
                }
            });
        }
    });
    let conflicts = conflicts.into_inner().map_err(|_| "worker panicked")?;
    assert!(
        conflicts.is_empty(),
        "{} internal races surfaced: {:?}",
        conflicts.len(),
        &conflicts[..conflicts.len().min(5)]
    );
    assert!(accepted.into_inner().map_err(|_| "worker panicked")? > 0);
    Ok(())
}
