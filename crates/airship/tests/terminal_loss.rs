use crate::support::Fixture;
use serde_json::Value;
use std::time::{Duration, Instant};

fn activity(fixture: &Fixture) -> Option<String> {
    fixture.run(&["ls", "--all"])?["data"]["units"]
        .as_array()?
        .iter()
        .find(|unit| unit["name"] == "probe")?["activity"]
        .as_str()
        .map(String::from)
}

fn wait_for(
    fixture: &Fixture,
    accepted: impl Fn(&str) -> bool,
) -> Result<String, Box<dyn std::error::Error>> {
    let started = Instant::now();
    loop {
        let current = activity(fixture).unwrap_or_default();
        if accepted(&current) {
            return Ok(current);
        }
        if started.elapsed() > crate::support::HANG_GUARD {
            return Err(format!("unit stayed {current:?}").into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn hosted(fixture: &Fixture) -> bool {
    fixture
        .tmux(&["list-sessions", "-F", "#{session_name}"])
        .is_some_and(|output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .any(|name| name == "probe")
        })
}

fn succeeded(step: &str, reply: Option<Value>) -> Result<(), Box<dyn std::error::Error>> {
    let reply = reply.ok_or_else(|| format!("{step}: command produced no envelope"))?;
    if reply["ok"] == true {
        Ok(())
    } else {
        Err(format!("{step}: {}", reply["error"]).into())
    }
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn units_recover_after_their_terminal_server_dies() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::start("term", "20")?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    assert_eq!(
        fixture.gauges().ok_or("service stopped answering")?["jobs"],
        3,
        "checkpoint, title and helper workers are the only persistent jobs"
    );
    let work = fixture.root.join("work");
    let work = work.to_str().ok_or("temporary path is not text")?;
    let start = [
        "start",
        "probe",
        "--runtime",
        "stub",
        "--cwd",
        work,
        "--idle",
    ];
    succeeded("first start", fixture.run(&start))?;
    wait_for(&fixture, |activity| activity == "idle")?;
    assert!(hosted(&fixture));

    fixture.tmux(&["kill-server"]).ok_or("tmux unavailable")?;
    wait_for(&fixture, |activity| activity == "stopped")?;
    succeeded(
        "restart after the loss was observed",
        fixture.run(&["restart", "probe"]),
    )?;
    wait_for(&fixture, |activity| activity == "idle")?;
    assert!(hosted(&fixture));

    fixture.tmux(&["kill-server"]).ok_or("tmux unavailable")?;
    succeeded(
        "restart before the loss was observed",
        fixture.run(&["restart", "probe"]),
    )?;
    wait_for(&fixture, |activity| activity == "idle")?;
    assert!(hosted(&fixture));

    fixture.tmux(&["kill-server"]).ok_or("tmux unavailable")?;
    succeeded("stop after the loss", fixture.run(&["stop", "probe"]))?;
    assert_eq!(
        wait_for(&fixture, |activity| activity == "stopped")?,
        "stopped"
    );
    assert_eq!(
        fixture.gauges().ok_or("service stopped answering")?["jobs"],
        3,
        "terminal recovery must return to the checkpoint, title and helper workers"
    );
    Ok(())
}
