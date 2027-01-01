use airship_engine::runtimes;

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

fn paused_clock() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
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
            let settings = actual["files"].as_object_mut().ok_or("files map")?;
            for (_, settings) in settings
                .iter_mut()
                .filter(|(path, _)| path.ends_with("settings.json"))
            {
                take_live_hooks(settings)?;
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

fn take_live_hooks(settings: &mut Value) -> Result {
    let hooks = settings["hooks"].as_object_mut().ok_or("hooks")?;
    let ended = hooks["SessionEnd"][0]["hooks"][0]["command"].clone();
    let command = ended.as_str().and_then(|c| c.strip_suffix("SessionEnd"));
    for event in ["PreToolUse", "MessageDisplay"] {
        let silent = format!(
            "{}{event} >/dev/null 2>&1 || true",
            command.ok_or("command")?
        );
        assert_eq!(
            hooks.remove(event),
            Some(json!([{"hooks":[{"type":"command","command":silent,"timeout":5,"async":true}]}]))
        );
    }
    Ok(())
}

#[test]
fn claude_hook_fixture_parity() -> Result {
    for case in cases("hooks")? {
        let event = case["native_event"].as_str().unwrap_or_default();
        if case.get("hook_command").is_some() {
            let command = serde_json::from_value::<Vec<String>>(case["hook_command"].clone())?;
            let mut settings = hook_settings(
                case["input"]["permission"].as_str().ok_or("permission")?,
                &command,
                &case["injected_statusline_settings"],
            );
            take_live_hooks(&mut settings)?;
            assert_eq!(settings, case["expected"], "{}", case["id"]);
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
    let clock = paused_clock()?;
    let _clock = clock.enter();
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
    let parse = |line: Value| {
        claude
            .parse_exec_line(&line.to_string())
            .ok_or("missing event")
    };
    let complete = parse(json!({
        "type":"result", "subtype":"success", "is_error":false, "result":"finished",
        "terminal_reason":"completed", "stop_reason":"end_turn"
    }))?;
    assert_eq!(complete.kind, "done");
    assert_eq!(complete.text, "finished");
    let failure = parse(json!({
        "type":"result", "subtype":"error_max_turns", "is_error":false,
        "errors":["Turn limit reached"], "session_id":"session-a",
        "usage":{"input_tokens":5,"cache_read_input_tokens":7,"output_tokens":2}
    }))?;
    assert_eq!(failure.kind, "error");
    assert_eq!(failure.text, "Turn limit reached");
    assert_eq!(failure.session_id.as_deref(), Some("session-a"));
    assert_eq!(failure.tokens, Some(12));
    for line in [
        json!({"type":"result","subtype":"success","is_error":false,"terminal_reason":"aborted_streaming","result":"partial"}),
        json!({"type":"result","subtype":"success","is_error":true,"terminal_reason":"aborted_tools","result":"partial"}),
        json!({"type":"result","subtype":"success","is_error":false,"api_error_status":429,"result":"partial"}),
        json!({"type":"result","subtype":"success","is_error":false,"num_turns":0,"result":"partial"}),
        json!({"type":"result","subtype":"success","result":"partial"}),
        json!({"type":"result","is_error":false,"errors":[{}],"result":"partial"}),
        json!({"type":"result","subtype":"success","stop_reason":"max_tokens","result":"partial"}),
        json!({"type":"result","subtype":"error_during_execution","result":"partial"}),
        json!({"type":"result","subtype":"success","result":{}}),
        json!({"type":"result","is_error":"false","result":"partial"}),
        json!({"type":"result"}),
        json!({"type":"assistant","error":"rate_limit","message":{"content":[{"type":"text","text":"partial"}]}}),
        json!({"type":"error","error":{"message":"Disconnected"}}),
    ] {
        let event = parse(line)?;
        assert_eq!(event.kind, "error");
        assert!(!event.text.trim().is_empty() && event.text != "partial");
    }
    let denied = parse(json!({
        "type":"result","is_error":true,"permission_denials":[{"tool_name":"Edit"}]
    }))?;
    assert_eq!(denied.kind, "denied");
    assert!(denied.text.contains("Edit"));
    assert_eq!(denied.outcome.map(|o| o.0), Some("error"));
    Ok(())
}

#[test]
fn claude_stream_requires_the_current_turn_to_finish() -> Result {
    use runtimes::claude::exec::{Phase, Stream, Terminal};

    let session = "session-a";
    let init = json!({"type":"system","subtype":"init","session_id":session}).to_string();
    let mixed = json!({
        "type":"assistant","session_id":session,"message":{"id":"msg-1","content":[
            {"type":"text","text":"checking"},
            {"type":"tool_use","name":"Read","id":"a","input":{"file_path":"private"}},
            {"type":"tool_use","name":"Edit","id":"b"}
        ],"usage":{"input_tokens":2,"cache_creation_input_tokens":3,"cache_read_input_tokens":4,"output_tokens":5}}
    }).to_string();
    let progress =
        json!({"type":"tool_progress","session_id":session,"tool_use_id":"a","tool_name":"Read"})
            .to_string();
    let results = json!({"type":"user","session_id":session,"message":{"content":[
        {"type":"tool_result","tool_use_id":"b","is_error":true,"content":"private"},
        {"type":"tool_result","tool_use_id":"a","content":"private"}
    ]}})
    .to_string();
    let done = json!({"type":"result","session_id":session,"subtype":"success","is_error":false,
        "stop_reason":"end_turn","result":"complete","usage":{"input_tokens":23,"output_tokens":7}
    })
    .to_string();
    let mut stream = Stream::new(session);
    stream.observe(&init)?;
    let frame = stream.observe(&mixed)?.ok_or("missing message")?;
    assert_eq!(frame.event.text, "checking");
    assert_eq!(frame.event.tokens, Some(9));
    assert_eq!(stream.turn_tokens(), Some(14));
    assert_eq!(frame.tools.len(), 2);
    stream.observe(&mixed)?;
    assert_eq!(stream.turn_tokens(), Some(14));
    let running = stream.observe(&progress)?.ok_or("missing tool progress")?;
    let ended = stream.observe(&results)?.ok_or("missing tool results")?;
    assert_eq!(frame.tools[0].phase, Phase::Started);
    assert_eq!(frame.tools[0].call_id, running.tools[0].call_id);
    assert_eq!(running.tools[0].phase, Phase::Progress);
    assert_eq!(running.tools[0].call_id, ended.tools[1].call_id);
    assert_eq!(ended.tools[1].phase, Phase::Succeeded);
    assert_eq!(frame.tools[1].call_id, ended.tools[0].call_id);
    assert_eq!(ended.tools[0].phase, Phase::Failed);
    assert_eq!(ended.terminal, None);
    let runtime = adapter(&json!({"injected_capabilities":{}}))?;
    let event = runtime.parse_exec_line(&results).ok_or("missing tools")?;
    assert_eq!(event.kind, "tool");
    assert!(!event.text.contains("private"));
    assert_eq!(
        serde_json::from_str::<Value>(&event.text)?[0]["call_id"],
        "b"
    );
    let nested = json!({"type":"assistant","session_id":session,"parent_tool_use_id":"a",
        "message":{"content":[{"type":"text","text":"nested"}]}})
    .to_string();
    assert!(stream.observe(&nested)?.is_none());
    let answer = stream.observe(&done)?.ok_or("missing result")?;
    assert_eq!(answer.event.tokens, Some(23));
    assert_eq!(answer.event.text, "complete");
    stream.observe(
        &json!({"type":"system","subtype":"task_notification","session_id":session,
        "status":"failed","usage":{"total_tokens":3}})
        .to_string(),
    )?;
    assert_eq!(stream.turn_tokens(), Some(30));
    assert_eq!(stream.finish(0), Terminal::Completed);

    let mut cancelled = Stream::new(session);
    cancelled.observe(&mixed)?;
    let aborted = json!({"type":"result","session_id":session,"subtype":"success","is_error":true,
        "terminal_reason":"aborted_tools","permission_denials":[{"tool_name":"Edit","tool_use_id":"b"}],
        "usage":{"service_tier":"standard"},"result":"partial"}).to_string();
    let denial = cancelled.observe(&aborted)?.ok_or("missing denial")?;
    assert_eq!(denial.event.kind, "denied");
    assert_eq!(
        denial.event.outcome,
        Some(("error", "aborted_tools".into()))
    );
    cancelled.observe(&done)?;
    assert_eq!(cancelled.turn_tokens(), Some(14));
    assert_eq!(cancelled.finish(0), Terminal::Cancelled);

    let failed =
        json!({"type":"result","session_id":session,"subtype":"error_max_turns","is_error":true})
            .to_string();
    let limited = json!({"type":"assistant","session_id":session,"error":"rate_limit"}).to_string();
    for (lines, exit, expected) in [
        (vec![&init, &mixed, &results], 0, Terminal::Incomplete),
        (vec![&done, &mixed], 0, Terminal::Incomplete),
        (vec![&limited], 0, Terminal::Failed),
        (vec![&done, &aborted], 0, Terminal::Completed),
        (vec![&failed, &aborted], 0, Terminal::Failed),
        (vec![&mixed], 130, Terminal::Cancelled),
        (vec![&mixed], 143, Terminal::Cancelled),
        (vec![&done], 1, Terminal::Failed),
    ] {
        let mut stream = Stream::new(session);
        for line in lines {
            stream.observe(line)?;
        }
        assert_eq!(stream.finish(exit), expected);
    }
    let mut other = Stream::new("session-b");
    assert!(other.observe(&done).is_err());
    assert_eq!(other.finish(0), Terminal::Failed);
    for invalid in [
        r#"{"type":"result","session_id":"session-a","result":"partial"}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"result":"partial"}"#,
        r#"{"type":"result""#,
    ] {
        let mut stream = Stream::new(session);
        stream.observe(&done)?;
        assert!(stream.observe(invalid).is_err());
        assert_eq!(stream.finish(0), Terminal::Failed);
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
fn session_record_left_by_an_earlier_process_with_the_same_id_is_ignored() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    use airship_engine::host::process::{NativeStartIdentity, ProcessIdentity};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    let scratch = Scratch::new()?;
    fs::create_dir(scratch.0.join("sessions"))?;
    let record = scratch.0.join("sessions/42.json");
    fs::write(&record, br#"{"pid":42,"sessionId":"earlier"}"#)?;
    let process = ProcessIdentity {
        boot_id: "fixture-boot".into(),
        pid: 42,
        start: NativeStartIdentity::MacOs {
            seconds: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            microseconds: 0,
        },
        uid: 501,
    };
    assert!(session::process_session(&scratch.0, &process, "%1").is_some());
    fs::File::options()
        .write(true)
        .open(&record)?
        .set_modified(SystemTime::now() - Duration::from_secs(3600))?;
    assert!(session::process_session(&scratch.0, &process, "%1").is_none());
    Ok(())
}

#[test]
fn claude_exact_session_identity() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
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
    for id in ["a", "b"] {
        tokens.consume(&json!({"type":"assistant","requestId":id,
            "message":{"id":"x".repeat(1024 * 1024),"usage":{"input_tokens":10}}}));
    }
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
    let wrapped = "Bash command\n  cargo test\nAllow command?\n❯ 1. Run a long\n   command with arguments\n  2. Cancel\nEsc to cancel\n";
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

#[test]
fn claude_oversized_record_progress() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    use std::io::Write;
    let scratch = Scratch::new()?;
    let path = scratch.0.join("session.jsonl");
    for size in [1024 * 1024 + 1, 9 * 1024 * 1024] {
        let mut file = fs::File::create(&path)?;
        file.write_all(&vec![b'x'; size])?;
        let mut reader = transcript::Reader::new("session");
        let mut diagnosed = false;
        for _ in 0..64 {
            let before = reader.offset;
            let batch = reader.read(&path);
            assert!(reader.offset.saturating_sub(before) <= 1024 * 1024);
            diagnosed |= batch.reason.as_deref() == Some("oversized transcript record");
            if !batch.continuation {
                break;
            }
        }
        file.write_all(
            b"\n{\"type\":\"user\",\"uuid\":\"later\",\"message\":{\"content\":\"reachable\"}}\n",
        )?;
        for _ in 0..64 {
            let batch = reader.read(&path);
            diagnosed |= batch.reason.as_deref() == Some("oversized transcript record");
            if !batch.continuation {
                break;
            }
        }
        assert!(diagnosed);
        assert_eq!(reader.parser.events.len(), 1);
        assert_eq!(reader.parser.events[0].text, "reachable");
        assert_eq!(reader.offset, fs::metadata(&path)?.len());
    }
    Ok(())
}

#[test]
fn claude_long_history_keeps_a_bounded_recent_window() -> Result {
    let mut parser = transcript::Parser::new("session");
    let call = |i: usize, input: Value| json!({"type":"assistant", "uuid":format!("event-{i}"), "requestId":"request", "message":{"id":format!("message-{i}"), "usage":{"input_tokens":1}, "content":[{"type":"tool_use", "id":format!("call-{i}"), "name":"Read", "input":input}]}});
    let result = |i: usize| json!({"type":"user", "message":{"content":[{"type":"tool_result", "tool_use_id":format!("call-{i}"), "content":"done"}]}});
    let bounded = |parser: &transcript::Parser| {
        assert!(serde_json::to_vec(&parser.events).is_ok_and(|v| v.len() <= 4 * 1024 * 1024 + 2));
    };
    let recent = |parser: &transcript::Parser, i: usize| {
        assert!(!parser.reconciliation_required);
        assert!(!parser.events.is_empty() && parser.events.len() <= 1024);
        let last = parser.events.last().and_then(|event| event.tool.as_ref());
        assert!(last.is_some_and(|tool| tool["call_id"] == format!("call-{i}")));
        assert!(
            parser
                .events
                .iter()
                .all(|e| e.tool.as_ref().is_some_and(|t| t["status"] == "ok"))
        );
    };
    for i in 0..1100 {
        parser.feed(&call(i, json!({})), 0);
        parser.feed(&result(i), 0);
    }
    recent(&parser, 1099);
    bounded(&parser);
    assert_eq!(parser.usage.tokens(), Some(1100));
    for i in 1100..1108 {
        parser.feed(&call(i, json!({"text":"x".repeat(900_000)})), 0);
        parser.feed(&result(i), 0);
        recent(&parser, i);
    }
    bounded(&parser);
    Ok(())
}

#[test]
fn claude_same_inode_rewrite_preserving_tail() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let scratch = Scratch::new()?;
    let path = scratch.0.join("session.jsonl");
    let bytes = format!(
        "{{\"type\":\"user\",\"uuid\":\"first\",\"message\":{{\"content\":\"old\"}}}}\n{{\"type\":\"user\",\"uuid\":\"last\",\"message\":{{\"content\":\"{}\"}}}}\n",
        "p".repeat(256)
    );
    fs::write(&path, &bytes)?;
    let mut reader = transcript::Reader::new("session");
    reader.read(&path);
    use std::io::{Seek, SeekFrom, Write};
    let mut file = fs::OpenOptions::new().write(true).open(&path)?;
    file.seek(SeekFrom::Start(bytes.find("old").ok_or("old")? as u64))?;
    file.write_all(b"new")?;
    let batch = reader.read(&path);
    assert!(batch.reset && batch.reconciliation_required);
    assert_eq!(reader.parser.events[0].text, "new");
    Ok(())
}

#[test]
fn claude_authentication_error_across_visible_tail() {
    let frame = "Login expired · Please run /login\nStatus A\nStatus B\nStatus C\n❯ \n";
    let observation = screen::observe(
        &screen::PaneEvidence {
            frame,
            running: true,
            record: None,
            records: &[],
            recent: false,
            now: 1,
        },
        &json!({"state":"idle"}),
    );
    assert_eq!(observation.activity, "needs_you");
    assert_eq!(
        observation.blocked.as_ref().map(|b| b.kind.as_str()),
        Some("login")
    );
    assert!(!screen::ready_reason(&observation, true).is_empty());
}

#[test]
fn claude_pane_bindings_and_expected_session() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let scratch = Scratch::new()?;
    fs::create_dir(scratch.0.join("sessions"))?;
    for binding in [
        json!("fixture:%1 other:%2"),
        json!("fixture:%1 other:%1"),
        json!("fixture:%1junk"),
        json!({"pane":"%1","pane_id":"%2"}),
        json!({"pane":"%1","paneId":null}),
    ] {
        fs::write(
            scratch.0.join("sessions/42.json"),
            serde_json::to_vec(&json!({"pid":42,"sessionId":"live","tmux":binding}))?,
        )?;
        assert!(session::pid_session(&scratch.0, 42, "%1").is_none());
        assert!(session::pid_session(&scratch.0, 42, "%2").is_none());
    }
    fs::write(
        scratch.0.join("sessions/42.json"),
        serde_json::to_vec(
            &json!({"pid":42,"sessionId":"live","tmux":{"pane":"%1","pane_id":"%1"}}),
        )?,
    )?;
    assert!(session::discover_session(&scratch.0, &[42], "%1", Some("expected")).is_none());
    assert_eq!(
        session::discover_session(&scratch.0, &[42], "%1", Some("live")).as_deref(),
        Some("live")
    );
    assert_eq!(
        session::discover_session(&scratch.0, &[42], "%1", None).as_deref(),
        Some("live")
    );
    Ok(())
}

#[test]
fn claude_complete_oversized_record_keeps_following_event() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let scratch = Scratch::new()?;
    let path = scratch.0.join("session.jsonl");
    fs::write(
        &path,
        format!(
            "{}\n{}\n",
            json!({"type":"user","message":{"content":"x".repeat(9 * 1024 * 1024)}}),
            json!({"type":"user","uuid":"later","message":{"content":"reachable"}})
        ),
    )?;
    let mut reader = transcript::Reader::new("session");
    let mut diagnosed = false;
    for _ in 0..256 {
        let batch = reader.read(&path);
        diagnosed |= batch.reason.as_deref() == Some("oversized transcript record");
        if !batch.continuation {
            break;
        }
    }
    assert!(diagnosed);
    assert_eq!(reader.parser.events.len(), 1);
    assert_eq!(reader.parser.events[0].text, "reachable");
    assert_eq!(reader.offset, fs::metadata(path)?.len());
    Ok(())
}

#[test]
fn claude_lost_history_stays_incomplete_until_source_reset() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    use std::io::Write;
    for (record, expected) in [
        (
            "invalid complete record\n".to_owned(),
            "invalid transcript record",
        ),
        (
            format!("{}\n", "x".repeat(1024 * 1024 + 1)),
            "oversized transcript record",
        ),
    ] {
        for replacement in [false, true] {
            let scratch = Scratch::new()?;
            let path = scratch.0.join("session.jsonl");
            fs::write(&path, &record)?;
            let mut reader = transcript::Reader::new("session");
            for _ in 0..256 {
                if !reader.read(&path).continuation {
                    break;
                }
            }
            for _ in 0..3 {
                let batch = reader.read(&path);
                assert!(batch.reconciliation_required);
                assert_eq!(batch.reason.as_deref(), Some(expected));
            }
            fs::OpenOptions::new().append(true).open(&path)?.write_all(b"{\"type\":\"user\",\"uuid\":\"later\",\"message\":{\"content\":\"retained later input\"}}\n")?;
            for _ in 0..256 {
                if !reader.read(&path).continuation {
                    break;
                }
            }
            assert!(
                reader
                    .parser
                    .events
                    .iter()
                    .any(|event| event.text == "retained later input")
            );
            let batch = reader.read(&path);
            assert!(batch.reconciliation_required);
            assert_eq!(batch.reason.as_deref(), Some(expected));
            let clean = b"{\"type\":\"user\",\"uuid\":\"clean\",\"message\":{\"content\":\"verified replacement\"}}\n";
            if replacement {
                let next = scratch.0.join("replacement.jsonl");
                fs::write(&next, clean)?;
                fs::rename(next, &path)?;
            } else {
                fs::write(&path, clean)?;
            }
            let reset = reader.read(&path);
            assert!(reset.reset && reset.reconciliation_required);
            let healthy = reader.read(&path);
            assert!(!healthy.reconciliation_required && healthy.reason.is_none());
            assert_eq!(reader.parser.events.len(), 1);
            assert_eq!(reader.parser.events[0].text, "verified replacement");
        }
    }
    Ok(())
}

#[test]
fn claude_partial_history_can_complete_without_sticky_loss() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    use std::io::Write;
    let scratch = Scratch::new()?;
    let path = scratch.0.join("session.jsonl");
    let record =
        b"{\"type\":\"user\",\"uuid\":\"partial\",\"message\":{\"content\":\"complete input\"}}";
    fs::write(&path, record)?;
    let mut reader = transcript::Reader::new("session");
    for _ in 0..3 {
        let batch = reader.read(&path);
        assert!(!batch.reconciliation_required && batch.reason.is_none());
        assert!(reader.offset < fs::metadata(&path)?.len());
    }
    fs::OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(b"\n")?;
    let batch = reader.read(&path);
    assert!(!batch.reconciliation_required && batch.reason.is_none());
    assert_eq!(reader.parser.events.len(), 1);
    assert_eq!(reader.offset, fs::metadata(&path)?.len());
    Ok(())
}

#[test]
fn claude_middle_rewrites_reset_stale_events() -> Result {
    use std::io::{Seek, SeekFrom, Write};

    let clock = paused_clock()?;
    let _clock = clock.enter();
    let scratch = Scratch::new()?;
    let padding = "p".repeat(256);
    let original = format!(
        "{}\n{}\n{}\n",
        json!({"type":"user","uuid":"head","message":{"content":padding}}),
        json!({"type":"user","uuid":"middle","message":{"content":"old"}}),
        json!({"type":"user","uuid":"tail","message":{"content":padding}})
    );
    let append = json!({"type":"user","uuid":"append","message":{"content":"appended"}});
    for (case, appended) in [("same-length", false), ("rewrite-and-append", true)] {
        let path = scratch.0.join(format!("{case}.jsonl"));
        fs::write(&path, &original)?;
        let mut reader = transcript::Reader::new("session");
        assert!(!reader.read(&path).continuation, "{case}");
        assert_eq!(reader.parser.events[1].text, "old", "{case}");

        let mut file = fs::OpenOptions::new().write(true).open(&path)?;
        file.seek(SeekFrom::Start(original.find("old").ok_or("old")? as u64))?;
        file.write_all(b"new")?;
        if appended {
            file.seek(SeekFrom::End(0))?;
            writeln!(file, "{append}")?;
            assert!(file.metadata()?.len() > original.len() as u64, "{case}");
        } else {
            assert_eq!(file.metadata()?.len(), original.len() as u64, "{case}");
            file.set_times(
                fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)),
            )?;
        }
        let batch = reader.read(&path);
        assert!(
            batch.reset && batch.reconciliation_required && !batch.continuation,
            "{case}"
        );
        let mut expected = vec![padding.as_str(), "new", padding.as_str()];
        if appended {
            expected.push("appended");
        }
        assert!(
            batch
                .events
                .iter()
                .map(|event| event.text.as_str())
                .eq(expected.iter().copied()),
            "{case}"
        );
        assert!(
            reader
                .parser
                .events
                .iter()
                .map(|event| event.text.as_str())
                .eq(expected),
            "{case}"
        );
    }
    Ok(())
}

#[test]
fn claude_prefix_verification_spans_polls() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let scratch = Scratch::new()?;
    let path = scratch.0.join("session.jsonl");
    let mut records = format!(
        "{}\n",
        json!({"type":"user","uuid":"middle","message":{"content":"Original"}})
    );
    for i in 0..180 {
        records.push_str(&format!(
            "{}\n",
            json!({"type":"user","uuid":format!("pad-{i}"),"message":{"content":"p".repeat(8192)}})
        ));
    }
    records.push_str(&format!(
        "{}\n",
        json!({"type":"assistant","uuid":"end","message":{"content":"done","stop_reason":"end_turn"}})
    ));
    fs::write(&path, &records)?;
    let mut reader = transcript::Reader::new("session");
    for _ in 0..100 {
        if !reader.read(&path).continuation {
            break;
        }
    }
    fs::write(
        &path,
        format!(
            "{}{}\n",
            records.replace("Original", "Modified"),
            json!({"type":"system","uuid":"append","content":"append"})
        ),
    )?;
    let batch = reader.read(&path);
    assert!(batch.continuation && batch.reconciliation_required && !batch.reset);
    let mut reset = false;
    for _ in 0..100 {
        let batch = reader.read(&path);
        reset |= batch.reset;
        if !batch.continuation {
            break;
        }
    }
    assert!(reset);
    assert_eq!(reader.parser.events[0].text, "Modified");
    Ok(())
}

#[test]
fn native_paste_wrapper_is_removed_only_from_a_complete_user_message() -> Result {
    let body = "fixture input\n    code with trailing spaces  \nλ界🙂";
    let wrapped =
        format!("\n\n<pasted_content id=\"a721\">\n{body}\n</pasted_content id=\"a721\">\n");
    let parse = |kind: &str, content: Value| {
        let mut parser = transcript::Parser::new("session");
        parser.feed(&json!({"type":kind,"uuid":"event","sessionId":"session","message":{"content":content}}), 0)
    };
    let events = parse("user", json!(&wrapped));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].text, body);
    for literal in [
        format!("prefix{wrapped}"),
        format!("{wrapped}suffix"),
        wrapped.replace(
            "</pasted_content id=\"a721\">",
            "</pasted_content id=\"b721\">",
        ),
        wrapped.trim_start_matches('\n').to_owned(),
        wrapped.trim_end_matches('\n').to_owned(),
        "typed <pasted_content id=\"a721\">example</pasted_content id=\"a721\">".to_owned(),
    ] {
        assert_eq!(parse("user", json!(&literal))[0].text, literal);
    }
    assert_eq!(parse("assistant", json!(&wrapped))[0].text, wrapped);
    let events = parse(
        "user",
        json!([{"type":"text","text":wrapped},{"type":"text","text":"outside body"}]),
    );
    assert_eq!(events[0].text, wrapped);
    assert_eq!(events[1].text, "outside body");
    let nested =
        format!("\n\n<pasted_content id=\"outer\">\n{wrapped}\n</pasted_content id=\"outer\">\n");
    assert_eq!(parse("user", json!(nested))[0].text, wrapped);
    Ok(())
}

#[test]
fn native_paste_wrapper_keeps_raw_receipt_bytes_and_event_identity() -> Result {
    use std::os::unix::fs::MetadataExt;
    let root = std::env::temp_dir().join(airship_engine::operations::random_hex(12)?);
    fs::create_dir(&root)?;
    let path = root.join("source.jsonl");
    let native =
        "\n\n<pasted_content id=\"c123\">\nfixture body  \n</pasted_content id=\"c123\">\n";
    let record = json!({"type":"user","uuid":"native-event","sessionId":"session","message":{"content":native}});
    fs::write(&path, format!("{record}\n"))?;
    let metadata = fs::metadata(&path)?;
    let source = airship_engine::delivery::Source {
        path: path.to_string_lossy().into_owned(),
        device: metadata.dev(),
        inode: metadata.ino(),
        offset: 0,
    };
    let receipts = runtimes::ReadAdapter::Claude.receipt_events(&source, "session")?;
    let mut parser = transcript::Parser::new("session");
    let public = parser.feed(&record, 0);
    assert_eq!(receipts.events.len(), 1);
    assert_eq!(receipts.events[0].event.text, native);
    assert_eq!(public[0].text, "fixture body  ");
    assert_eq!(public[0].id, receipts.events[0].event.id);
    assert_eq!(receipts.events[0].source.offset, 0);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn harness_records_render_as_notices() {
    let parse = |mut record: Value| {
        record["uuid"] = json!("event");
        record["sessionId"] = json!("session");
        transcript::Parser::new("session")
            .feed(&record, 0)
            .into_iter()
            .map(|event| format!("{}:{}", event.kind, event.text))
            .collect::<Vec<_>>()
    };
    let user = |content: &str| json!({"type":"user","message":{"content":content}});
    let task = "<task-notification><summary>Fixture done</summary></task-notification>";
    for (record, expected) in [
        (
            json!({"type":"user","origin":{"kind":"task-notification"},"message":{"content":task}}),
            vec!["notice:Fixture done"],
        ),
        (
            json!({"type":"user","isMeta":true,"origin":{"kind":"peer","name":"peer","body":"hello"},"message":{"content":"x"}}),
            vec!["notice:Message from peer: hello"],
        ),
        (
            json!({"type":"user","isMeta":true,"message":{"content":"<system-reminder>x</system-reminder>"}}),
            vec![],
        ),
        (
            user("<command-name>/compact</command-name><command-args>keep</command-args>"),
            vec!["notice:/compact keep"],
        ),
        (
            user("<local-command-stdout>\u{1b}[2mCompacted\u{1b}[22m</local-command-stdout>"),
            vec!["notice:Compacted"],
        ),
        (
            json!({"type":"system","subtype":"local_command","content":"<command-name>/rename</command-name>"}),
            vec!["notice:/rename"],
        ),
        (
            user("typed <task-notification> text"),
            vec!["user:typed <task-notification> text"],
        ),
    ] {
        assert_eq!(parse(record), expected);
    }
}

#[test]
fn claude_rows_skip_empty_blocks_and_keep_images() {
    let mut parser = transcript::Parser::for_transcript("session");
    let reply = parser.feed(&json!({"type":"assistant","uuid":"reply","message":{"model":"fixture-model","content":[{"type":"thinking","thinking":"","signature":"sealed"},{"type":"text","text":"  "},{"type":"thinking","thinking":"Compare both paths."},{"type":"text","text":"Done."}]}}), 0);
    let kinds: Vec<_> = reply.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(kinds, ["thinking", "assistant"]);
    assert_eq!(reply[0].text, "Compare both paths.");
    let shot = parser.feed(&json!({"type":"user","uuid":"shot","message":{"content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAAAAAA"}}]}}), 1);
    assert_eq!(shot.len(), 1);
    assert_eq!(shot[0].kind, "user");
    assert!(shot[0].text.is_empty());
    let attachments = shot[0]
        .attachments
        .as_ref()
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    assert_eq!(attachments[0]["kind"], "image");
    assert_eq!(attachments[0]["size"], 6);
    let both = parser.feed(&json!({"type":"user","uuid":"both","message":{"content":[{"type":"text","text":"<system-reminder>\nhidden context\n</system-reminder>\nlook at this"},{"type":"image","source":{"type":"base64","data":"AAAA"}},{"type":"image","source":{"type":"base64","data":"AAAA"}}]}}), 2);
    assert_eq!(both.len(), 1);
    assert_eq!(both[0].text, "look at this");
    assert_eq!(
        both[0]
            .attachments
            .as_ref()
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2)
    );
    let reminder = parser.feed(&json!({"type":"user","uuid":"reminder","message":{"content":[{"type":"text","text":"<system-reminder>only context</system-reminder>"}]}}), 3);
    assert!(reminder.is_empty());
}

#[test]
fn anthropic_provider_launch_and_resume_bind_endpoint_without_credentials() -> Result {
    let case = cases("launch")?
        .into_iter()
        .find(|case| case["input"]["provider"].is_object())
        .ok_or("provider fixture")?;
    let claude = adapter(&case)?;
    let mut spec: LaunchSpec = serde_json::from_value(case["input"].clone())?;
    let provider = spec.provider.as_mut().ok_or("provider")?;
    provider["wire_api"] = json!("anthropic");
    provider["headers"] = json!({"X-Client":"synthetic"});
    let provider: runtimes::providers::Provider = serde_json::from_value(provider.clone())?;
    let endpoint = runtimes::ReadAdapter::Claude
        .endpoint_spec()
        .ok_or("Claude endpoint")?;
    assert!(endpoint.blank_env.contains(&"CLAUDE_CODE_USE_FOUNDRY"));
    for mode in ["tui", "exec"] {
        for resume in [false, true] {
            for model in [None, Some("synthetic-model".to_owned())] {
                spec.mode = mode.into();
                spec.model = model.clone();
                spec.resume_id = resume.then(|| "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into());
                for name in endpoint.blank_env {
                    spec.env.insert((*name).into(), "inherited-selector".into());
                }
                spec.env
                    .insert("ANTHROPIC_BASE_URL".into(), "https://wrong.invalid".into());
                let result = if resume {
                    claude.resume(&spec)
                } else {
                    claude.launch(&spec)
                };
                if model.is_none() {
                    let failure = result.err().ok_or("missing model accepted")?;
                    assert_eq!(failure.code, "invalid_value");
                    assert!(failure.message.contains("--model MODEL"));
                    continue;
                }
                let mut plan = result?;
                for name in [
                    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
                    "ANTHROPIC_SMALL_FAST_MODEL",
                    "ANTHROPIC_DEFAULT_SONNET_MODEL",
                    "ANTHROPIC_DEFAULT_OPUS_MODEL",
                    "CLAUDE_CODE_SUBAGENT_MODEL",
                ] {
                    assert_eq!(plan.env.get(name), model.as_ref());
                }
                assert_eq!(plan.env["ANTHROPIC_BASE_URL"], provider.base_url);
                assert_eq!(plan.env.get("ANTHROPIC_MODEL"), model.as_ref());
                assert_eq!(plan.env["ANTHROPIC_CUSTOM_HEADERS"], "X-Client: synthetic");
                for name in endpoint.blank_env {
                    assert_eq!(plan.env[*name], "");
                }
                assert_eq!(plan.secret_env["ANTHROPIC_AUTH_TOKEN"], provider.id);
                let argv = plan.argv.clone();
                let binding = runtimes::providers::wrap_launch(
                    &mut plan,
                    (mode == "exec").then_some("step"),
                )?
                .ok_or("binding")?;
                assert_eq!(binding.argv, argv);
                assert!(endpoint.matches(&provider, &binding));
                assert!(plan.secret_env.is_empty());
                assert!(plan.argv.iter().any(|arg| arg == "_provider-exec"));
                assert!(!plan.env.contains_key("ANTHROPIC_AUTH_TOKEN"));
                let mut changed = provider.clone();
                changed.base_url = "https://changed.invalid".into();
                assert!(!endpoint.matches(&changed, &binding));
            }
        }
    }
    Ok(())
}

#[test]
fn claude_image_descriptors_count_only_decoded_bytes() {
    let mut parser = transcript::Parser::for_transcript("session");
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    let rows = parser.feed(
        &json!({"type":"user","uuid":"images","message":{"content":[
            {"type":"image","source":{"type":"base64","data":png}},
            {"type":"image","source":{"type":"base64","data":"AQ=="}},
            {"type":"image","source":{"type":"url","url":"https://example.invalid/image"}}
        ]}}),
        1,
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].attachments,
        Some(json!([
            {"name":"Image 1","kind":"image","size":68},
            {"name":"Image 2","kind":"image","size":1},
            {"name":"Image 3","kind":"image","size":null}
        ]))
    );
}

#[test]
fn lean_headless_launch_preserves_prompt_delivery_and_permissions() -> Result {
    let case = cases("launch")?.into_iter().next().ok_or("fixture")?;
    let runtime = adapter(&case)?;
    let mut spec: LaunchSpec = serde_json::from_value(case["input"].clone())?;
    assert!(!spec.lean);
    let interactive = runtime.launch(&spec)?;
    spec.lean = true;
    assert_eq!(runtime.launch(&spec)?, interactive);
    spec.mode = "exec".into();
    for read_only in [false, true] {
        if read_only {
            spec.env.insert("AIRSHIP_ACCESS".into(), "read".into());
        }
        for resumed in [false, true] {
            spec.resume_id = resumed.then(|| spec.session_id.clone()).flatten();
            let plan = if resumed {
                runtime.resume(&spec)?
            } else {
                runtime.launch(&spec)?
            };
            assert!(plan.argv.iter().any(|arg| arg == "--strict-mcp-config"));
            assert!(
                plan.argv
                    .iter()
                    .any(|arg| arg == "--disable-slash-commands")
            );
            assert!(!plan.argv.iter().any(|arg| arg == "--plugin-dir"));
            let start = plan
                .argv
                .iter()
                .position(|arg| arg == "--disallowedTools")
                .ok_or("tool flag")?;
            let denied: Vec<_> = plan.argv[start + 1..]
                .iter()
                .take_while(|arg| !arg.starts_with('-'))
                .map(String::as_str)
                .collect();
            assert!(denied.contains(&"Agent"));
            assert!(denied.contains(&"Workflow"));
            assert!(denied.contains(&"ScheduleWakeup"));
            assert!(denied.contains(&"ReportFindings"));
            assert!(denied.contains(&"ListAgents"));
            assert_eq!(denied.contains(&"Write"), read_only);
            let prompt = spec.prompt.as_ref().ok_or("prompt")?;
            assert!(!denied.contains(&prompt.as_str()));
            if resumed {
                let boundary = plan
                    .argv
                    .iter()
                    .position(|arg| arg == "--")
                    .ok_or("prompt separator")?;
                assert_eq!(plan.argv.get(boundary + 1), Some(prompt));
                assert_eq!(plan.stdin.as_deref(), Some("/dev/null"));
            } else {
                let stdin = plan.stdin.as_ref().ok_or("prompt stdin")?;
                assert_eq!(plan.files.get(stdin), Some(prompt));
            }
            assert_eq!(plan.env, spec.env);
            assert!(
                plan.files
                    .values()
                    .any(|text| Some(text) == spec.brief.as_ref())
            );
        }
    }
    assert!(runtimes::ReadAdapter::Claude.lean_supported());
    Ok(())
}
