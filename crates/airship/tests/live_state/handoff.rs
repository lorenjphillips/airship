use super::{
    composer::{reached, received, send, until},
    refresh::{conversation_with_environment, conversation_with_prompt},
    *,
};
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const RESUME: &str = "Context was refreshed by";

fn seconds() -> TestResult<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn clears(fixture: &Fixture) -> TestResult<u64> {
    let state = std::fs::read(fixture.root.join("home/units/probe/stub-state.json"))?;
    let state: Value = serde_json::from_slice(&state)?;
    Ok(state["clear_count"].as_u64().unwrap_or(0))
}

fn resumed(fixture: &Fixture) -> usize {
    let texts = received(fixture);
    texts.iter().filter(|text| text.contains(RESUME)).count()
}

fn asked(fixture: &Fixture) -> usize {
    let texts = received(fixture);
    let request = |text: &&String| text.contains("handoff.md") && !text.contains(RESUME);
    texts.iter().filter(request).count()
}

fn ticked(fixture: &Fixture, met: impl Fn(&Value) -> bool) -> TestResult<Value> {
    until(fixture, |row| {
        met(row) || {
            fixture.run(&["tick", "--fast"]);
            false
        }
    })
}

fn stopped(row: &Value) -> bool {
    row["refresh"]["failure"].is_string() && row["refresh"]["phase"] == ""
}

fn marker(fixture: &Fixture, name: &str) -> std::path::PathBuf {
    fixture.root.join("home/units/probe").join(name)
}

fn requested(label: &str, markers: &[&str]) -> TestResult<(Fixture, Value)> {
    let (fixture, row) = conversation_with_prompt(label, "claude", "", "Review notes")?;
    assert_eq!(row["caps"]["refresh"], true, "{row}");
    for name in markers {
        std::fs::write(marker(&fixture, name), "")?;
    }
    let reply = fixture
        .run(&["refresh", "probe", "--queue"])
        .ok_or("refresh")?;
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["data"]["mode"], "handoff");
    Ok((fixture, row))
}

#[test]
fn refresh_clears_once_and_resumes_only_the_new_conversation() -> TestResult {
    let (fixture, before) = requested("handoff", &["write-handoff"])?;
    let after = ticked(&fixture, |row| {
        row["refresh"]["phase"] == "" && resumed(&fixture) == 1
    })?;
    assert_ne!(after["session_id"], before["session_id"]);
    for key in ["unit_id", "launch_id", "pane_id"] {
        assert_eq!(after[key], before[key], "{key}");
    }
    assert!(after["refresh"]["failure"].is_null(), "{after}");
    assert_eq!((clears(&fixture)?, asked(&fixture)), (1, 1));
    let messages = after["queue"]["messages"].as_array().ok_or("queue")?;
    let resume = messages
        .iter()
        .find(|message| {
            message["text"]
                .as_str()
                .is_some_and(|text| text.contains(RESUME))
        })
        .ok_or("resume message")?;
    assert_eq!(resume["session_id"], after["session_id"]);
    Ok(())
}

#[test]
fn a_cleared_session_is_observed_again_after_its_first_observations_are_lost() -> TestResult {
    let (fixture, before) =
        conversation_with_environment("safe-c", "claude", "", "Review notes", |root| {
            let home = root.join("user/h").display().to_string();
            vec![
                ("AIRSHIP_HOME".into(), home),
                ("AIRSHIP_TEST_OBSERVATION_FAULT".into(), "1".into()),
            ]
        })?;
    std::fs::write(fixture.root.join("observation-release"), "")?;
    let fault = json!({"unit":before["unit_id"],"phase":"clear","mode":"once","publish":true});
    std::fs::write(
        fixture.root.join("observation-fault.json"),
        fault.to_string(),
    )?;
    until(&fixture, |row| row["observation_complete"] == true)?;
    let pane = before["pane_id"].as_str().ok_or("pane")?;
    for keys in [["-l", "/clear"], ["-H", "0d"]] {
        fixture
            .tmux(&["send-keys", "-t", pane, keys[0], keys[1]])
            .ok_or("send keys")?;
    }
    until(&fixture, |row| {
        row["session_id"].is_string() && row["session_id"] != before["session_id"]
    })?;
    let bound = Instant::now();
    send(&fixture, "Continue the synthetic task.")?;
    until(&fixture, |row| {
        reached(row, "Continue the synthetic task.", "delivered")
    })?;
    assert!(
        bound.elapsed() < Duration::from_secs(10),
        "{:?}",
        bound.elapsed()
    );
    assert!(fixture.root.join("observation-sampled").exists());
    Ok(())
}

#[test]
fn refresh_never_clears_without_a_current_handoff() -> TestResult {
    let (fixture, before) = requested("no-handoff", &["hold-prompt-hook"])?;
    until(&fixture, |_| asked(&fixture) == 1)?;
    std::fs::write(marker(&fixture, "handoff.md"), "Continue the task.")?;
    let written = seconds()?;
    send(&fixture, "Later work")?;
    until(&fixture, |_| seconds().is_ok_and(|now| now > written))?;
    std::fs::remove_file(marker(&fixture, "hold-prompt-hook"))?;
    until(&fixture, |row| {
        reached(row, "Later work", "delivered") && row["activity"] == "idle"
    })?;
    let after = ticked(&fixture, stopped)?;
    let failure = after["refresh"]["failure"].as_str().ok_or("failure")?;
    assert!(failure.contains("was not written"), "{failure}");
    assert_eq!(after["session_id"], before["session_id"]);
    assert_eq!((clears(&fixture)?, resumed(&fixture)), (0, 0));
    assert_eq!(asked(&fixture), 3);
    Ok(())
}

#[test]
fn an_unconfirmed_clear_holds_the_resume_text() -> TestResult {
    let markers = ["write-handoff", "clear-intervening-user"];
    let (fixture, _) = requested("unconfirmed", &markers)?;
    let after = ticked(&fixture, stopped)?;
    let failure = after["refresh"]["failure"].as_str().ok_or("failure")?;
    assert!(failure.contains("could not confirm"), "{failure}");
    for _ in 0..3 {
        fixture.run(&["tick", "--fast"]);
    }
    assert_eq!((clears(&fixture)?, resumed(&fixture)), (1, 0));
    assert!(!unit(&fixture)["queue"].to_string().contains(RESUME));
    let status = fixture.run(&["status"]).ok_or("status")?;
    let events = status["data"]["hosts"][0]["events"]
        .as_array()
        .ok_or("events")?;
    let notice = events
        .iter()
        .find(|event| event["type"] == "refresh_giveup")
        .ok_or("notice")?;
    assert_eq!(notice["attention"], "needs_you", "{notice}");
    assert_eq!(notice["body"], failure);
    Ok(())
}

fn restart_during(fixture: &mut Fixture, cycle: Value) -> TestResult {
    let service = fixture.children.last_mut().ok_or("service")?;
    service.kill()?;
    service.wait()?;
    let state = json!({"disabled":false,"in_place":false,"origin":null,"refresh":cycle});
    rusqlite::Connection::open(fixture.root.join("home/state/control.sqlite3"))?.execute(
        "INSERT INTO unit_session_state SELECT id,?1 FROM units WHERE closed IS NULL ON CONFLICT(unit) DO UPDATE SET payload=excluded.payload",
        [state.to_string()],
    )?;
    fixture.serve()?;
    ticked(fixture, |row| {
        row["refresh"]["phase"] == "" && resumed(fixture) == 1
    })?;
    for _ in 0..3 {
        fixture.run(&["tick", "--fast"]);
    }
    assert_eq!((clears(fixture)?, resumed(fixture)), (1, 1));
    Ok(())
}

#[test]
fn a_restart_after_the_clear_sends_the_resume_text_once() -> TestResult {
    let (mut fixture, before) =
        conversation_with_prompt("resume-once", "claude", "", "Review notes")?;
    send(&fixture, "/clear")?;
    let after = until(&fixture, |row| {
        reached(row, "/clear", "delivered")
            && row["session_id"].is_string()
            && row["session_id"] != before["session_id"]
    })?;
    let messages = after["queue"]["messages"].as_array().ok_or("queue")?;
    let clear = messages
        .iter()
        .find(|message| message["text"] == "/clear")
        .ok_or("clear message")?;
    let mut cycle = json!({
        "id":"synthetic-cycle","launch":after["launch_id"],"session":before["session_id"],
        "phase":"clearing","started":seconds()?,"operation":clear["operation"],
        "handoff":fixture.root.join("home/units/probe/handoff.md"),"asks":0,"sends":1,
        "sent_at":seconds()?
    });
    restart_during(&mut fixture, cycle.clone())?;
    cycle["phase"] = json!("resuming_intent");
    cycle["session"] = after["session_id"].clone();
    cycle["operation"] = Value::Null;
    cycle["sends"] = json!(2);
    restart_during(&mut fixture, cycle)
}
