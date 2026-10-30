#[path = "../src/runtimes/mod.rs"]
pub mod runtimes;

use std::fs;
use std::path::PathBuf;

use runtimes::claude::{
    Claude, EffortSource, hook_response, hook_settings, normalize_hook, screen, session,
    transcript, usage,
};
use runtimes::{LaunchSpec, Runtime};
use serde_json::{Value, json};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/runtimes")
}
fn cases(name: &str) -> Result<Vec<Value>> {
    Ok(serde_json::from_slice(&fs::read(
        fixtures().join(format!("{name}/claude.json")),
    )?)?)
}
fn adapter(case: &Value) -> Result<Claude> {
    Ok(Claude {
        capabilities: serde_json::from_value(case["injected_capabilities"].clone())?,
        efforts: case["injected_efforts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect(),
        effort_source: EffortSource::Explicit,
        hook_command: vec![
            "/fixture/bin/airship".into(),
            "hook".into(),
            "claude".into(),
        ],
        statusline_settings: json!({}),
    })
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Result<Self> {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random)?;
        let path =
            std::env::temp_dir().join(format!("as-claude-{:x}", u128::from_le_bytes(random)));
        fs::create_dir(&path)?;
        Ok(Self(fs::canonicalize(path)?))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn claude_launch_fixture_parity() -> Result {
    for case in cases("launch")? {
        let claude = adapter(&case)?;
        let expected = &case["expected"];
        if let Some(unsupported) = expected.get("unsupported") {
            let result = claude.permission_argv("auto", case["input"]["unit_mode"] != "tui");
            assert_eq!(
                json!(result.err().ok_or("expected refusal")?.message),
                *unsupported,
                "{}",
                case["id"]
            );
            continue;
        }
        let spec: LaunchSpec = serde_json::from_value(case["input"].clone())?;
        let result = if spec.resume_id.is_some() {
            claude.resume(&spec)
        } else {
            claude.launch(&spec)
        };
        if spec.provider.is_some() {
            assert_eq!(
                result.err().ok_or("expected provider refusal")?.code,
                "provider_unsupported",
                "{}",
                case["id"]
            );
            continue;
        }
        if let Some(error) = expected.get("error") {
            assert_eq!(
                serde_json::to_value(result.err().ok_or("expected invalid effort")?)?,
                *error,
                "{}",
                case["id"]
            );
        } else {
            let plan = result?;
            let mut actual = serde_json::to_value(&plan)?;
            let mut expected_plan = expected["plan"].clone();
            for files in [&mut actual["files"], &mut expected_plan["files"]] {
                let map = files.as_object_mut().ok_or("files map")?;
                for (path, content) in map.iter_mut() {
                    if path.ends_with("settings.json") {
                        *content = serde_json::from_str(content.as_str().ok_or("settings text")?)?;
                    }
                }
            }
            assert_eq!(actual, expected_plan, "{}", case["id"]);
            if let Some(names) = expected.get("environment_names") {
                assert_eq!(json!(plan.env.keys().collect::<Vec<_>>()), *names);
            }
            let observed = claude.parse_observed(&plan.argv);
            assert_eq!(observed["model"], case["input"]["model"]);
            assert_eq!(observed["permission"], case["input"]["permission"]);
        }
    }
    Ok(())
}

#[test]
fn claude_hook_fixture_parity() -> Result {
    for case in cases("hooks")? {
        let event = case["native_event"].as_str().unwrap_or_default();
        if case.get("hook_command").is_some() {
            let command = serde_json::from_value::<Vec<String>>(case["hook_command"].clone())?;
            assert_eq!(
                hook_settings(
                    case["input"]["permission"].as_str().ok_or("permission")?,
                    &command,
                    &case["injected_statusline_settings"]
                ),
                case["expected"],
                "{}",
                case["id"]
            );
        } else {
            let fallback = if let Some(path) = case["transcript_input"].as_str() {
                session::last_assistant_text(&session::tail_records(&fixtures().join(path)))
            } else {
                String::new()
            };
            let normalized = normalize_hook(event, &case["stdin_json"], &fallback);
            let expected = &case["expected"];
            assert_eq!(
                json!(normalized),
                expected.get("normalized").unwrap_or(expected).clone(),
                "{}",
                case["id"]
            );
            if expected.is_object() {
                assert_eq!(
                    json!(hook_response(event, &case["result"])),
                    expected["response"],
                    "{}",
                    case["id"]
                );
            }
        }
    }
    Ok(())
}

#[test]
fn claude_screen_fixture_parity() -> Result {
    for case in cases("screens")? {
        let frame: Value = serde_json::from_slice(&fs::read(
            fixtures().join(case["screen_file"].as_str().ok_or("screen path")?),
        )?)?;
        let frame = frame["screen"].as_str().ok_or("screen text")?;
        let evidence = screen::PaneEvidence {
            frame,
            running: true,
            record: None,
            records: &[],
            recent: false,
            now: 1792000000,
        };
        let observation = screen::observe(&evidence, &case["state"]);
        assert_eq!(
            serde_json::to_value(&observation)?,
            case["expected"]["observation"],
            "{}",
            case["id"]
        );
        assert_eq!(
            screen::ready_reason(&observation, true),
            case["expected"]["ready_reason"]
        );
        assert_eq!(
            screen::idle_reason(&observation, true),
            case["expected"]["idle_reason"]
        );
        let keys: Vec<_> = [1, 2, 0, 9]
            .map(|choice| screen::dialog_key(frame, choice))
            .into();
        assert_eq!(json!(keys), case["expected"]["dialog_keys"]);
    }
    Ok(())
}

#[test]
fn claude_transcript_fixture_parity() -> Result {
    let scratch = Scratch::new()?;
    let path = scratch.0.join("session.jsonl");
    let mut reader = transcript::Reader::new("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
    for case in cases("transcripts")? {
        let bytes = fs::read(fixtures().join(case["bytes_file"].as_str().ok_or("bytes file")?))?;
        match case["operation"].as_str().ok_or("operation")? {
            "unchanged" => {}
            "append" => {
                use std::io::Write;
                fs::OpenOptions::new()
                    .append(true)
                    .open(&path)?
                    .write_all(&bytes)?;
            }
            "rotate" => {
                fs::rename(&path, scratch.0.join("old.jsonl"))?;
                fs::write(&path, bytes)?;
            }
            _ => fs::write(&path, bytes)?,
        }
        let batch = reader.read(&path);
        let actual = json!({"reset": batch.reset, "events": batch.events, "offset": reader.offset, "snapshot": reader.parser.events});
        assert_eq!(actual, case["expected"], "{}", case["id"]);
    }
    Ok(())
}

#[test]
fn claude_exec_fixture_parity() -> Result {
    let claude = adapter(&json!({"injected_capabilities": {}}))?;
    for case in cases("exec")? {
        assert_eq!(
            json!(claude.parse_exec_line(case["line"].as_str().ok_or("line")?)),
            case["expected"],
            "{}",
            case["id"]
        );
    }
    Ok(())
}

#[test]
fn claude_statusline_fixture_parity() -> Result {
    for case in cases("statusline")? {
        let state = &case["state"];
        let valid = state["launch_id"] == case["launch_id"]
            && state["in_place"] != true
            && state.get("move").is_none();
        let observation = if valid {
            usage::statusline(
                &serde_json::to_vec(&case["stdin_json"])?,
                state["session_id"].as_str().ok_or("session")?,
                1792000000,
            )
        } else {
            usage::StatusLineObservation::default()
        };
        let mut actual = state.clone();
        if let Some(snapshot) = observation.usage_snapshot {
            actual["usage_snapshot"] = serde_json::to_value(snapshot)?;
        }
        if let Some(snapshot) = observation.context_snapshot {
            actual["context_snapshot"] = serde_json::to_value(snapshot)?;
        }
        assert_eq!(actual, case["expected"]["state"], "{}", case["id"]);
    }
    Ok(())
}

#[test]
fn claude_exact_session_identity() -> Result {
    let scratch = Scratch::new()?;
    let config = scratch.0.join("config");
    let cwd = scratch.0.join("workspace");
    fs::create_dir_all(config.join("sessions"))?;
    fs::create_dir(&cwd)?;
    let record = config.join("sessions/42.json");
    fs::write(
        &record,
        serde_json::to_vec(&json!({"pid": 41, "sessionId": "wrong", "tmux": {"pane": "%1"}}))?,
    )?;
    assert!(session::pid_session(&config, 42, "%1").is_none());
    fs::write(
        &record,
        serde_json::to_vec(&json!({"pid": 42, "sessionId": "exact", "tmux": {"pane": "%10"}}))?,
    )?;
    assert!(session::pid_session(&config, 42, "%1").is_none());
    fs::write(
        &record,
        serde_json::to_vec(&json!({"pid": 42, "sessionId": "exact", "tmux": "fixture:%10"}))?,
    )?;
    assert!(session::pid_session(&config, 42, "%1").is_none());
    assert_eq!(
        session::discover_session(&config, &[42], "%10", None).as_deref(),
        Some("exact")
    );
    fs::write(
        config.join("sessions/43.json"),
        serde_json::to_vec(&json!({"pid": 43, "sessionId": "other"}))?,
    )?;
    assert!(session::discover_session(&config, &[42, 43], "%10", Some("saved")).is_none());
    let project = config
        .join("projects")
        .join(session::project_key(&cwd).ok_or("slug")?);
    fs::create_dir_all(&project)?;
    let transcript = project.join("exact.jsonl");
    fs::write(&transcript, "")?;
    assert_eq!(
        session::transcript(&config, "exact", &cwd, None),
        Some(transcript)
    );
    assert!(session::transcript(&config, "../other", &cwd, None).is_none());
    assert_eq!(
        session::discover_session(&config, &[], "%1", Some("saved")).as_deref(),
        Some("saved")
    );
    Ok(())
}

#[test]
fn claude_derived_effort_and_usage() -> Result {
    let mut case = cases("launch")?.remove(0);
    case["input"]["effort"] = json!("xhigh");
    let spec: LaunchSpec = serde_json::from_value(case["input"].clone())?;
    let mut claude = adapter(&case)?;
    assert!(claude.launch(&spec).is_err());
    claude.effort_source = EffortSource::Derived;
    let plan = claude.launch(&spec)?;
    assert_eq!(plan.notes, ["effort_clamped"]);
    assert!(plan.argv.windows(2).any(|w| w == ["--effort", "high"]));
    let mut tokens = usage::TokenUsage::default();
    let mut record = json!({"type": "assistant", "requestId": "request", "message": {"id": "message", "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 3, "cache_creation_input_tokens": 2}}});
    tokens.consume(&record);
    tokens.consume(&record);
    assert_eq!(tokens.tokens(), Some(20));
    record["message"]["usage"]["output_tokens"] = json!(7);
    tokens.consume(&record);
    assert_eq!(tokens.tokens(), Some(22));
    record["message"]["usage"]["output_tokens"] = json!(-1);
    tokens.consume(&record);
    assert_eq!(tokens.tokens(), Some(22));
    assert_eq!(session::ctx_tokens(&[record]), Some(15));
    let snapshot = usage::statusline(br#"{"session_id":"exact","context_window":{"context_window_size":320000},"context_window_used_percentage":100,"secret":"discard"}"#, "exact", 1);
    assert!(snapshot.usage_snapshot.is_none());
    let context = snapshot.context_snapshot.ok_or("context")?;
    assert_eq!(usage::observed_window(&context, "other"), None);
    assert_eq!(usage::observed_window(&context, "exact"), Some(320000));
    Ok(())
}

#[test]
fn claude_live_composer_supersedes_stale_dialogs() {
    let frame = "Trust this folder?\n❯ 1. Yes\n  2. No\nEsc to cancel\nAll done.\n❯ \u{1b}[2mTry a task\u{1b}[0m\n";
    assert!(screen::detect(frame, 1).is_none());
    let observation = screen::observe(
        &screen::PaneEvidence {
            frame,
            running: true,
            record: None,
            records: &[],
            recent: false,
            now: 1,
        },
        &json!({"state": "waiting", "notify_type": "permission_prompt", "blocked": {"kind": "permission"}}),
    );
    assert!(observation.blocked.is_none());
    assert_eq!(screen::ready_reason(&observation, true), "");
    let wrapped =
        "Allow command?\n❯ 1. Run a long\n   command with arguments\n  2. Cancel\nEsc to cancel\n";
    let dialog = screen::detect(wrapped, 1);
    assert_eq!(
        dialog.map(|d| d.options),
        Some(vec![
            "Run a long command with arguments".into(),
            "Cancel".into()
        ])
    );
}

#[test]
fn claude_statusline_missing_and_invalid_values() {
    let payload = br#"{"session_id":"exact","rate_limits":{"five_hour":{"used_percentage":null,"resets_at":"2000-01-02T00:00:00Z"},"seven_day":{"used_percentage":101}},"context_window":{"context_window_size":true},"plan_type":"fixture-plan"}"#;
    let parsed = usage::statusline(payload, "exact", 1);
    assert!(parsed.context_snapshot.is_none());
    assert_eq!(
        parsed
            .usage_snapshot
            .map(|s| (s.windows.len(), s.windows[0].used_percent.clone())),
        Some((1, None))
    );
    assert!(
        usage::statusline(payload, "other", 1)
            .usage_snapshot
            .is_none()
    );
    assert_eq!(
        usage::epoch(&json!("2000-01-02T01:00:00+01:00")),
        Some(946771200.0)
    );
    for date in [
        "2001-02-29T00:00:00Z",
        "999999999999999999-01-01T00:00:00Z",
        "2000-01-01T00:00:NaNZ",
    ] {
        assert!(usage::epoch(&json!(date)).is_none());
    }
}
