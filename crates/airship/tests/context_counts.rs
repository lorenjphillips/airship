use crate::support::Fixture;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn home(fixture: &Fixture) -> PathBuf {
    fixture.root.join("user/h")
}

fn runtime_dir(fixture: &Fixture) -> PathBuf {
    home(fixture).join("units/probe")
}

fn request(fixture: &Fixture, args: &[&str]) -> Outcome<Value> {
    let reply = fixture.run(args).ok_or("missing response")?;
    assert_eq!(reply["ok"], true, "{reply}");
    Ok(reply["data"].clone())
}

fn row(fixture: &Fixture) -> Outcome<Value> {
    let listed = request(fixture, &["ls"])?;
    listed["units"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["name"] == "probe"))
        .cloned()
        .ok_or("unit missing".into())
}

fn until(fixture: &Fixture, met: impl Fn(&Value) -> bool) -> Outcome<Value> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let row = row(fixture)?;
        if met(&row) {
            return Ok(row);
        }
        if Instant::now() >= deadline {
            return Err(format!("condition not reached: {row}").into());
        }
    }
}

fn start(label: &str, cap: &str) -> Outcome<Fixture> {
    let fixture = Fixture::start_with(label, "60000", |root| {
        std::fs::create_dir_all(root.join("user"))?;
        Ok(vec![
            ("HOME".into(), root.join("user").display().to_string()),
            (
                "AIRSHIP_HOME".into(),
                root.join("user/h").display().to_string(),
            ),
            ("AIRSHIP_TEST_OBSERVATION_FAULT".into(), "1".into()),
        ])
    })?;
    request(
        &fixture,
        &[
            "start",
            "probe",
            "--runtime",
            "stub",
            "--cwd",
            fixture.root.join("work").to_str().ok_or("path")?,
            &format!("--cap={cap}"),
            "--ctx-limit",
            "100k",
            "--prompt",
            "@tokens 73000",
        ],
    )?;
    until(&fixture, |row| {
        row["ctx_tokens"] == 73000 && row["activity"] == "idle"
    })?;
    Ok(fixture)
}

fn queued(fixture: &Fixture) -> Outcome<Vec<Value>> {
    Ok(request(fixture, &["queue", "ls", "probe"])?["messages"]
        .as_array()
        .ok_or("messages")?
        .clone())
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn hook_preserves_polled_context_in_list_and_refresh_request() -> Outcome {
    let fixture = start("safe-h", "+refresh")?;
    let before = row(&fixture)?;
    std::fs::write(
        fixture.root.join("observation-fault.json"),
        json!({
            "unit":before["unit_id"], "mode":"once"
        })
        .to_string(),
    )?;
    std::fs::write(fixture.root.join("observation-sampled"), "")?;
    request(
        &fixture,
        &[
            "send",
            "probe",
            "--text",
            "@await-end release-context",
            "--queue",
        ],
    )?;
    until(&fixture, |row| {
        let state = std::fs::read(runtime_dir(&fixture).join("stub-state.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .unwrap_or_default();
        row["activity"] == "working" && state["await_end"] == "release-context"
    })?;
    let state: Value = serde_json::from_slice(&std::fs::read(
        runtime_dir(&fixture).join("stub-state.json"),
    )?)?;
    assert!(
        state["hook_successes"]["UserPromptSubmit"]
            .as_u64()
            .unwrap_or(0)
            >= 2,
        "{state}"
    );
    request(&fixture, &["refresh", "probe", "--queue"])?;
    let messages = queued(&fixture)?;
    let refresh = messages
        .iter()
        .find(|message| {
            message["text"]
                .as_str()
                .is_some_and(|text| text.contains("handoff.md"))
        })
        .ok_or("refresh request missing")?;
    assert!(
        refresh["text"]
            .as_str()
            .ok_or("refresh text")?
            .contains("Context 73 / 100."),
        "{refresh}"
    );
    assert_eq!(row(&fixture)?["ctx_tokens"], 73000);
    Ok(())
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn polled_context_limit_requests_once_and_respects_capability_and_cooldown() -> Outcome {
    for (suffix, cap, tokens) in [
        ("e", "+refresh", 100000),
        ("o", "+refresh", 101000),
        ("n", "-refresh", 101000),
    ] {
        let fixture = start(&format!("safe-{suffix}"), cap)?;
        std::fs::write(runtime_dir(&fixture).join("write-handoff"), "")?;
        request(
            &fixture,
            &[
                "send",
                "probe",
                "--text",
                &format!("@tokens {tokens}"),
                "--queue",
            ],
        )?;
        until(&fixture, |row| {
            row["ctx_tokens"] == tokens && row["activity"] == "idle"
        })?;
        request(&fixture, &["tick"])?;
        if cap == "-refresh" {
            assert!(
                row(&fixture)?["refresh"]["phase"]
                    .as_str()
                    .unwrap_or_default()
                    .is_empty()
            );
            assert!(!queued(&fixture)?.iter().any(|message| {
                message["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("handoff.md"))
            }));
            continue;
        }
        assert!(
            !row(&fixture)?["refresh"]["phase"]
                .as_str()
                .unwrap_or_default()
                .is_empty(),
            "health did not request refresh"
        );
        until(&fixture, |row| {
            let _ = fixture.run(&["tick", "--fast"]);
            row["refresh"]["cooldown_until"]
                .as_u64()
                .is_some_and(|until| until > 0)
                && row["refresh"]["phase"] == ""
        })?;
        request(
            &fixture,
            &[
                "send",
                "probe",
                "--text",
                &format!("@tokens {tokens}"),
                "--queue",
            ],
        )?;
        until(&fixture, |row| {
            row["ctx_tokens"] == tokens && row["activity"] == "idle"
        })?;
        for _ in 0..2 {
            request(&fixture, &["tick"])?;
        }
        let asks = queued(&fixture)?
            .iter()
            .filter(|message| {
                message["text"].as_str().is_some_and(|text| {
                    text.contains("handoff.md") && !text.contains("Context was refreshed")
                })
            })
            .count();
        assert_eq!(asks, 1);
        assert_eq!(row(&fixture)?["refresh"]["phase"], "");
    }
    Ok(())
}
