#[path = "codex/messages.rs"]
mod messages;

use airship_engine::runtimes::{self, codex};

use codex::{Codex, EffortSource, launch, screen, transcript};
use runtimes::{LaunchSpec, Runtime};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::PathBuf;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/runtimes")
}
fn cases(name: &str) -> Result<Vec<Value>> {
    Ok(serde_json::from_slice(&fs::read(
        fixtures().join(format!("{name}/codex.json")),
    )?)?)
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
        let path = std::env::temp_dir().join(format!("as-codex-{:x}", u128::from_le_bytes(random)));
        fs::create_dir(&path)?;
        Ok(Self(path.canonicalize()?))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn codex_launch_fixture_parity() -> Result {
    for case in cases("launch")? {
        let adapter = Codex {
            capabilities: serde_json::from_value(case["injected_capabilities"].clone())?,
            efforts: case["injected_efforts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
            ..Codex::default()
        };
        let expected = &case["expected"];
        if case["input"].get("unit_mode").is_some() {
            let result = adapter.permission_argv(
                "auto",
                case["input"]["unit_mode"].as_str().ok_or("unit_mode")?,
            );
            if let Some(unsupported) = expected.get("unsupported") {
                assert_eq!(
                    json!(result.err().ok_or("expected unsupported")?.message),
                    *unsupported,
                    "{}",
                    case["id"]
                );
            } else {
                assert_eq!(json!(result?), expected["plan"], "{}", case["id"]);
            }
            continue;
        }
        let spec: LaunchSpec = serde_json::from_value(case["input"].clone())?;
        let result = if spec.resume_id.is_some() {
            adapter.resume(&spec)
        } else {
            adapter.launch(&spec)
        };
        if let Some(error) = expected.get("error") {
            let failure = result.err().ok_or("expected error")?;
            if error["code"] == "provider_unsupported" {
                assert_eq!(failure.code, "provider_unsupported");
                assert!(
                    failure
                        .message
                        .starts_with(error["message"].as_str().ok_or("message")?)
                );
                assert!(failure.message.contains("Responses-compatible gateway"));
            } else {
                assert_eq!(serde_json::to_value(failure)?, *error, "{}", case["id"]);
            }
        } else {
            let plan = result?;
            let mut lean_spec = spec.clone();
            lean_spec.lean = true;
            let lean_plan = if lean_spec.resume_id.is_some() {
                adapter.resume(&lean_spec)?
            } else {
                adapter.launch(&lean_spec)?
            };
            assert_eq!(lean_plan, plan);
            assert!(!runtimes::ReadAdapter::Codex.lean_supported());
            assert_eq!(
                serde_json::to_value(&plan)?,
                expected["plan"],
                "{}",
                case["id"]
            );
            if let Some(names) = expected.get("environment_names") {
                assert_eq!(json!(plan.env.keys().collect::<Vec<_>>()), *names);
            }
            if let Some(names) = expected.get("secret_environment_names") {
                assert_eq!(json!(plan.secret_env.keys().collect::<Vec<_>>()), *names);
            }
        }
    }
    Ok(())
}
#[test]
fn codex_exec_fixture_parity() -> Result {
    for case in cases("exec")? {
        assert_eq!(
            serde_json::to_value(
                Codex::default().parse_exec_line(case["line"].as_str().ok_or("line")?)
            )?,
            case["expected"],
            "{}",
            case["id"]
        );
    }
    Ok(())
}
#[test]
fn codex_screen_fixture_parity() -> Result {
    for case in cases("screens")? {
        let file: Value = serde_json::from_slice(&fs::read(
            fixtures().join(case["screen_file"].as_str().ok_or("screen file")?),
        )?)?;
        let frame = file["screen"].as_str().ok_or("screen")?;
        let obs = screen::observe(
            &screen::PaneEvidence {
                frame,
                running: true,
                binding: None,
                rollout: None,
                recent: false,
                now: 1792000000,
            },
            &case["state"],
        );
        assert_eq!(
            serde_json::to_value(&obs)?,
            case["expected"]["observation"],
            "{}",
            case["id"]
        );
        assert_eq!(
            json!(screen::ready_reason(&obs, true, &case["state"], false)),
            case["expected"]["ready_reason"],
            "{}",
            case["id"]
        );
        assert_eq!(
            json!(screen::idle_reason(&obs, true, false)),
            case["expected"]["idle_reason"],
            "{}",
            case["id"]
        );
        let shifted = frame
            .replacen("❯ 1.", "  1.", 1)
            .replacen("  2.", "❯ 2.", 1);
        assert_eq!(
            json!([
                screen::dialog_key(frame, 1),
                screen::dialog_key(frame, 2),
                screen::dialog_key(&shifted, 1),
                screen::dialog_key(frame, 2)
            ]),
            case["expected"]["dialog_keys"],
            "{}",
            case["id"]
        );
    }
    Ok(())
}
#[test]
fn codex_transcript_fixture_parity() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let scratch = Scratch::new()?;
    let path = scratch.0.join("rollout.jsonl");
    let mut reader = transcript::Reader::new("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
    for case in cases("transcripts")?
        .into_iter()
        .filter(|c| c.get("operation").is_some())
    {
        let bytes = fs::read(fixtures().join(case["bytes_file"].as_str().ok_or("bytes_file")?))?;
        match case["operation"].as_str().ok_or("operation")? {
            "unchanged" => (),
            "append" => fs::OpenOptions::new()
                .append(true)
                .open(&path)?
                .write_all(&bytes)?,
            "rotate" => {
                fs::rename(&path, scratch.0.join("old.jsonl"))?;
                fs::write(&path, bytes)?;
            }
            _ => fs::write(&path, bytes)?,
        }
        let batch = reader.read(&path);
        assert_eq!(
            json!(batch.reset),
            case["expected"]["reset"],
            "{}",
            case["id"]
        );
        assert_eq!(
            json!(batch.offset),
            case["expected"]["offset"],
            "{}",
            case["id"]
        );
        assert_eq!(
            json!(batch.events),
            case["expected"]["events"],
            "{}",
            case["id"]
        );
        assert_eq!(
            json!(reader.parser.snapshot()),
            case["expected"]["snapshot"],
            "{}",
            case["id"]
        );
    }
    Ok(())
}
#[test]
fn codex_effort_and_window() -> Result {
    let spec: LaunchSpec = serde_json::from_value(cases("launch")?[0]["input"].clone())?;
    let mut spec = spec;
    spec.effort = Some("max".into());
    let adapter = Codex {
        efforts: vec!["low".into(), "high".into()],
        effort_source: EffortSource::Derived,
        ..Codex::default()
    };
    let plan = adapter.launch(&spec)?;
    assert!(
        plan.argv
            .contains(&"model_reasoning_effort=\"high\"".into())
    );
    assert!(plan.notes.iter().any(|n| n.starts_with("effort_clamped")));
    assert_eq!(
        launch::size_window(&launch::Context {
            limit: Some(100000),
            ..launch::Context::default()
        })?,
        Some((272000, 100000))
    );
    assert!(
        launch::size_window(&launch::Context {
            limit: Some(49999),
            ..launch::Context::default()
        })
        .is_err()
    );
    Ok(())
}

fn meta(sid: &str, cwd: &std::path::Path) -> Value {
    json!({"type":"session_meta","payload":{"id":sid,"cwd":cwd,"source":"cli"}})
}
fn message(id: usize, text: &str) -> Value {
    json!({"type":"response_item","payload":{"type":"message","id":id.to_string(),"role":"assistant","content":[{"text":text}]}})
}
fn write_records(path: &std::path::Path, rows: &[Value]) -> Result {
    let mut file = fs::File::create(path)?;
    for row in rows {
        writeln!(file, "{row}")?;
    }
    Ok(())
}
const SID: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
#[test]
fn codex_read_budget_skips_oversized_and_resumes() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let scratch = Scratch::new()?;
    let path = scratch.0.join("rollout.jsonl");
    let mut file = fs::File::create(&path)?;
    writeln!(file, "{}", meta(SID, &scratch.0))?;
    file.write_all(&vec![b'x'; transcript::READ_LIMIT * 2 + 17])?;
    writeln!(file)?;
    writeln!(file, "{}", message(1, "After oversized record λ 🛠"))?;
    let mut reader = transcript::Reader::new(SID);
    let mut diagnostics = Vec::new();
    let mut events = Vec::new();
    let mut total = 0;
    for _ in 0..100 {
        let batch = reader.read(&path);
        assert!(batch.bytes_read <= transcript::READ_LIMIT);
        assert!(reader.buffered_bytes() <= transcript::READ_LIMIT);
        total += batch.bytes_read;
        diagnostics.extend(batch.diagnostics);
        events.extend(batch.events);
        if !batch.pending {
            break;
        }
    }
    assert!(total > 2 * transcript::READ_LIMIT);
    assert!(
        diagnostics
            .iter()
            .any(|s| s.starts_with("oversized rollout record skipped"))
    );
    assert!(
        events
            .iter()
            .any(|e| e.text == "After oversized record λ 🛠")
    );
    assert!(events.len() < 10);
    assert!(reader.parser.reconcile);
    assert!(reader.read(&path).reconcile);
    Ok(())
}
#[test]
fn codex_unicode_partial_same_length_rewrite() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let scratch = Scratch::new()?;
    let path = scratch.0.join("rollout.jsonl");
    write_records(&path, &[meta(SID, &scratch.0)])?;
    let mut reader = transcript::Reader::new(SID);
    reader.read(&path);
    let bytes = format!("{}\n", message(1, "Unicode λ 🛠")).into_bytes();
    let split = bytes
        .iter()
        .position(|b| *b == 0xf0)
        .ok_or("unicode bytes")?
        + 1;
    fs::OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(&bytes[..split])?;
    assert!(reader.read(&path).events.is_empty());
    fs::OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(&bytes[split..])?;
    assert_eq!(reader.read(&path).events[0].text, "Unicode λ 🛠");
    let before = fs::read(&path)?;
    let after = String::from_utf8(before)?.replace("Unicode", "Changed");
    assert_eq!(fs::metadata(&path)?.len(), after.len() as u64);
    fs::write(&path, after)?;
    let batch = reader.read(&path);
    assert!(batch.reset && batch.reconcile);
    assert!(batch.events.iter().any(|e| e.text == "Changed λ 🛠"));
    Ok(())
}
#[test]
fn codex_retained_state_bounded_reconciles() {
    let mut parser = transcript::Parser::new(SID);
    parser.feed(&meta(SID, std::path::Path::new("/fixture")), 0);
    let large = "λ".repeat(10000);
    for i in 0..2000 {
        parser.feed(&message(i, &large), i as u64);
    }
    assert!(parser.retained_bytes() <= transcript::RETAIN_LIMIT);
    assert!(parser.snapshot().len() <= transcript::EVENT_LIMIT);
    assert!(parser.reconcile);
    for i in 0..300 {
        parser.feed(&json!({"type":"response_item","payload":{"type":"function_call","call_id":format!("call-{i}"),"name":"exec_command","arguments":{"cmd":"fixture"}}}),i);
    }
    assert!(parser.call_count() <= transcript::CALL_LIMIT);
}
#[test]
fn codex_exact_binding_and_ambiguous_discovery() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    use codex::session::{Binding, BoundRollout, Discovery, OpenRollout};
    let scratch = Scratch::new()?;
    let dir = scratch.0.join("sessions/2000/01/01");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("rollout-time-{SID}.jsonl"));
    write_records(&path, &[meta(SID, &scratch.0)])?;
    let binding = Binding {
        launch_id: "launch-fixture".into(),
        pane_id: "%1".into(),
        pane_pid: 900001,
        runtime: airship_engine::host::process::ProcessIdentity {
            pid: 900002,
            uid: 501,
            boot_id: "boot-fixture".into(),
            start: airship_engine::host::process::NativeStartIdentity::LinuxTicks(123),
        },
        cwd: scratch.0.clone(),
    };
    let candidates = vec![OpenRollout {
        binding: binding.clone(),
        path: path.clone(),
    }];
    let Discovery::Selected(selection) = codex::session::select(&scratch.0, &binding, &candidates)
    else {
        return Err("expected selected".into());
    };
    let mut reader = transcript::Reader::new(SID);
    reader.read(&path);
    let bound = BoundRollout::new(&selection, &binding, &reader).ok_or("bound")?;
    let changed = [
        Binding {
            launch_id: "new-launch".into(),
            ..binding.clone()
        },
        Binding {
            pane_id: "%2".into(),
            ..binding.clone()
        },
        Binding {
            runtime: airship_engine::host::process::ProcessIdentity {
                start: airship_engine::host::process::NativeStartIdentity::LinuxTicks(456),
                ..binding.runtime.clone()
            },
            ..binding.clone()
        },
        Binding {
            cwd: dir.clone(),
            ..binding.clone()
        },
        Binding {
            runtime: airship_engine::host::process::ProcessIdentity {
                pid: 900003,
                ..binding.runtime.clone()
            },
            ..binding.clone()
        },
    ];
    for foreign in changed {
        assert!(BoundRollout::new(&selection, &foreign, &reader).is_none());
        assert!(matches!(
            codex::session::select(&scratch.0, &foreign, &candidates),
            Discovery::Unknown(_)
        ));
        let obs = screen::observe(
            &screen::PaneEvidence {
                frame: "› ",
                running: true,
                binding: Some(&foreign),
                rollout: Some(&bound),
                recent: false,
                now: 0,
            },
            &json!({}),
        );
        assert!(obs.session_id.is_none());
        assert!(obs.transcript.is_none());
        assert_ne!(obs.activity, "working");
    }
    reader.parser.state.session_id = Some("11111111-2222-3333-4444-555555555555".into());
    assert!(BoundRollout::new(&selection, &binding, &reader).is_none());
    let other = dir.join("rollout-time-11111111-2222-3333-4444-555555555555.jsonl");
    write_records(
        &other,
        &[meta("11111111-2222-3333-4444-555555555555", &scratch.0)],
    )?;
    let mut candidates = candidates;
    candidates.push(OpenRollout {
        binding: binding.clone(),
        path: other.clone(),
    });
    assert!(
        matches!(codex::session::select(&scratch.0,&binding,&candidates),Discovery::Unknown(s) if s=="ambiguous: 2 rollouts")
    );
    let mut child = meta("11111111-2222-3333-4444-555555555555", &scratch.0);
    child["payload"]["source"] = json!({"subagent":{}});
    write_records(&other, &[child])?;
    assert!(matches!(
        codex::session::select(&scratch.0, &binding, &candidates),
        Discovery::Selected(_)
    ));
    Ok(())
}
#[test]
fn codex_lifecycle_and_usage_only_exact_native_evidence() {
    let mut parser = transcript::Parser::new(SID);
    parser.feed(&meta(SID, std::path::Path::new("/fixture")), 0);
    parser.feed(&json!({"type":"event_msg","timestamp":"2000-01-01T00:00:00Z","payload":{"type":"task_started"}}),1);
    parser.feed(
        &json!({"type":"response_item","payload":{"type":"task_complete"}}),
        2,
    );
    assert_eq!(parser.state.turn_active, Some(true));
    parser.feed(
        &json!({"type":"event_msg","payload":{"type":"task_complete"}}),
        3,
    );
    assert_eq!(parser.state.turn_active, Some(false));
    parser.feed(
        &json!({"type":"turn_context","payload":{"model":"fixture-model"}}),
        4,
    );
    parser.feed(&json!({"type":"event_msg","timestamp":"2000-01-01T00:00:00Z","payload":{"type":"token_count","info":{"model_context_window":128000,"last_token_usage":{"input_tokens":21000},"total_token_usage":{"total_tokens":42000}},"rate_limits":{"limit_id":"fixture","plan_type":"test","primary":{"used_percent":20.0,"window_minutes":300,"resets_at":946685000}}}}),5);
    assert_eq!(parser.state.ctx_tokens, Some(21000));
    assert_eq!(parser.usage.tokens, Some(42000));
    assert_eq!(parser.usage.windows[0].id, "fixture:primary");
    assert_eq!(
        codex::session::observed_window(&parser.state, SID, Some("fixture-model")),
        Some(128000)
    );
    assert_eq!(
        codex::session::observed_window(&parser.state, SID, Some("different-model")),
        None
    );
    parser.feed(
        &meta(
            "11111111-2222-3333-4444-555555555555",
            std::path::Path::new("/fixture"),
        ),
        6,
    );
    assert!(parser.feed(&message(9, "foreign"), 7).is_empty());
    assert!(parser.state.session_id.is_none());
    assert!(parser.usage.tokens.is_none());
}

#[test]
fn codex_compressed_fixture_parity_with_injected_decoder() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    for case in cases("transcripts")?
        .into_iter()
        .filter(|c| c.get("suffix").is_some())
    {
        let mut reader = transcript::Reader::new(SID);
        let events = if let Some(file) = case["injected_decoder"]["result"]["out_file"].as_str() {
            let scratch = Scratch::new()?;
            let path = scratch.0.join("source.jsonl.zst");
            let mut bytes = Vec::new();
            for pair in case["input_hex"]
                .as_str()
                .ok_or("hex bytes")?
                .as_bytes()
                .as_chunks::<2>()
                .0
            {
                bytes.push(u8::from_str_radix(std::str::from_utf8(pair)?, 16)?);
            }
            fs::write(&path, bytes)?;
            let source = transcript::DecodedSource::new(&path, SID)?;
            let mut stream = fs::File::open(fixtures().join(file))?;
            let mut events = Vec::new();
            for _ in 0..100 {
                let batch = reader.read_decoded(&source, &mut stream);
                assert!(batch.bytes_read <= transcript::READ_LIMIT);
                events.extend(batch.events);
                if !batch.pending {
                    break;
                }
            }
            assert!(reader.read_decoded(&source, &mut stream).events.is_empty());
            events
        } else {
            let path = std::path::Path::new(
                "/fixture/rollout-time-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.jsonl.zst",
            );
            let first = reader.read(path);
            assert!(reader.read(path).events.is_empty());
            first.events
        };
        assert_eq!(json!(events), case["expected"]["events"], "{}", case["id"]);
    }
    Ok(())
}
#[test]
fn codex_trust_root_checks_worktree_backlink() -> Result {
    let scratch = Scratch::new()?;
    let main = scratch.0.join("main");
    let linked = scratch.0.join("linked");
    let admin = main.join(".git/worktrees/linked");
    fs::create_dir_all(&admin)?;
    fs::create_dir_all(linked.join("child"))?;
    fs::write(
        linked.join(".git"),
        "gitdir: ../main/.git/worktrees/linked\n",
    )?;
    fs::write(admin.join("gitdir"), "../../../../linked/.git\n")?;
    fs::write(admin.join("commondir"), "../..\n")?;
    assert_eq!(launch::trust_root(&linked.join("child")), main);
    fs::write(admin.join("gitdir"), "../../../../unrelated/.git\n")?;
    assert_eq!(
        launch::trust_root(&linked.join("child")),
        linked.join("child")
    );
    Ok(())
}

#[test]
fn codex_bound_rollout_rejects_unrelated_source_and_rotation() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let scratch = Scratch::new()?;
    let dir = scratch.0.join("sessions");
    fs::create_dir(&dir)?;
    let path = dir.join(format!("rollout-time-{SID}.jsonl"));
    write_records(&path, &[meta(SID, &scratch.0)])?;
    let binding = codex::session::Binding {
        launch_id: "launch".into(),
        pane_id: "%1".into(),
        pane_pid: 900001,
        runtime: airship_engine::host::process::ProcessIdentity {
            pid: 900002,
            uid: 501,
            boot_id: "boot".into(),
            start: airship_engine::host::process::NativeStartIdentity::LinuxTicks(10),
        },
        cwd: scratch.0.clone(),
    };
    let codex::session::Discovery::Selected(selected) = codex::session::select(
        &scratch.0,
        &binding,
        &[codex::session::OpenRollout {
            binding: binding.clone(),
            path: path.clone(),
        }],
    ) else {
        return Err("selection".into());
    };
    let other = scratch.0.join("other.jsonl");
    write_records(&other, &[meta(SID, &scratch.0)])?;
    let mut reader = transcript::Reader::new(SID);
    reader.read(&other);
    assert!(codex::session::BoundRollout::new(&selected, &binding, &reader).is_none());
    reader.read(&path);
    assert!(codex::session::BoundRollout::new(&selected, &binding, &reader).is_some());
    let source = transcript::DecodedSource::new(&other, SID)?;
    let mut lifecycle = std::io::Cursor::new(format!(
        "{}\n",
        json!({"type":"event_msg","payload":{"type":"task_started"}})
    ));
    assert!(reader.read_decoded(&source, &mut lifecycle).reset);
    assert!(reader.parser.state.session_id.is_none());
    assert!(!reader.matches(&selected));
    assert!(codex::session::BoundRollout::new(&selected, &binding, &reader).is_none());
    reader.read(&path);

    let mut stream = std::io::Cursor::new(format!(
        "{}\n{}\n",
        meta(SID, &scratch.0),
        json!({"type":"event_msg","payload":{"type":"task_started"}})
    ));
    let batch = reader.read_decoded(&source, &mut stream);
    assert!(batch.reset);
    assert!(codex::session::BoundRollout::new(&selected, &binding, &reader).is_none());
    reader.read(&path);
    assert!(codex::session::BoundRollout::new(&selected, &binding, &reader).is_some());
    let mut file = fs::OpenOptions::new().append(true).open(&path)?;
    writeln!(
        file,
        "{}",
        json!({"type":"event_msg","payload":{"type":"task_complete"}})
    )?;
    writeln!(
        file,
        "{}",
        json!({"type":"event_msg","payload":{"type":"task_started","padding":"p".repeat(transcript::READ_LIMIT + 1)}})
    )?;
    writeln!(file, "{}", message(4, "after gap"))?;
    for _ in 0..100 {
        if !reader.read(&path).pending {
            break;
        }
    }
    assert_eq!(reader.parser.state.turn_active, Some(false));
    assert!(reader.read(&path).reconcile);
    assert!(codex::session::BoundRollout::new(&selected, &binding, &reader).is_none());
    write_records(&path, &[meta(SID, &scratch.0)])?;
    assert!(reader.read(&path).reset);
    assert!(codex::session::BoundRollout::new(&selected, &binding, &reader).is_some());
    let mut file = fs::OpenOptions::new().append(true).open(&path)?;
    writeln!(file, "malformed lifecycle record")?;
    reader.read(&path);
    assert!(reader.read(&path).reconcile);
    assert!(codex::session::BoundRollout::new(&selected, &binding, &reader).is_none());
    fs::rename(&path, scratch.0.join("old.jsonl"))?;
    write_records(&path, &[meta(SID, &scratch.0)])?;
    assert!(codex::session::BoundRollout::new(&selected, &binding, &reader).is_none());
    Ok(())
}
#[test]
fn codex_usage_keeps_independent_quota_windows_and_native_token_totals() {
    let mut snapshot = codex::usage::Snapshot::default();
    snapshot.observe(&meta(SID, std::path::Path::new("/fixture")), SID);
    for (bucket, date, plan, total, used) in [
        ("alpha", "2000-01-01T01:00:00+01:00", "new", 42, 30),
        ("beta", "1999-12-31T23:59:00Z", "older", 40, 10),
        ("alpha", "1999-12-31T23:59:00Z", "oldest", 30, 5),
    ] {
        snapshot.observe(&json!({"type":"event_msg","timestamp":date,"payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":total,"output_tokens":8,"cached_input_tokens":20}},"rate_limits":{"limit_id":bucket,"plan_type":plan,"primary":{"used_percent":used,"window_minutes":300}}}}),SID);
    }
    assert_eq!(snapshot.tokens, Some(50));
    assert_eq!(snapshot.observed_at, Some(946684800.0));
    assert_eq!(snapshot.plan.as_deref(), Some("new"));
    assert_eq!(snapshot.windows.len(), 2);
    assert_eq!(snapshot.windows[0].used_percent, Some(30.0));
    assert_eq!(snapshot.windows[1].used_percent, Some(10.0));
    for i in 0..100 {
        snapshot.observe(&json!({"type":"event_msg","timestamp":"2000-01-01T00:00:00Z","payload":{"type":"token_count","rate_limits":{"limit_id":i.to_string(),"primary":{}}}}),SID);
    }
    assert!(snapshot.windows.len() <= 64);
    assert!(snapshot.reconcile);
}

#[test]
fn codex_ready_gate_covers_unknown_move_refresh_and_recency() {
    let fresh = screen::observe(
        &screen::PaneEvidence {
            frame: "› ",
            running: true,
            binding: None,
            rollout: None,
            recent: true,
            now: 0,
        },
        &json!({}),
    );
    assert_eq!(screen::ready_reason(&fresh, true, &json!({}), true), "");
    assert_eq!(
        screen::ready_reason(&fresh, true, &json!({"move_id":"move-fixture"}), false),
        "moving"
    );
    assert_eq!(
        screen::ready_reason(&fresh, true, &json!({"phase":"waiting"}), false),
        "refreshing"
    );
    assert_eq!(
        screen::ready_reason(&fresh, false, &json!({}), false),
        "not running"
    );
    let missing = screen::observe(
        &screen::PaneEvidence {
            frame: "› ",
            running: true,
            binding: None,
            rollout: None,
            recent: false,
            now: 0,
        },
        &json!({"session_id":SID}),
    );
    assert_eq!(missing.activity, "unknown");
    assert_eq!(
        screen::ready_reason(&missing, true, &json!({}), false),
        "busy"
    );
    let mut ended = fresh;
    ended.reason.clear();
    assert_eq!(screen::idle_reason(&ended, true, true), "busy");
    assert_eq!(screen::ready_reason(&ended, true, &json!({}), true), "busy");
}
#[test]
fn codex_usage_tail_uses_exact_session_and_ignores_partial_record() -> Result {
    let scratch = Scratch::new()?;
    let path = scratch.0.join(format!("rollout-time-{SID}.jsonl"));
    let record = json!({"type":"event_msg","timestamp":"2000-01-01T00:00:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":42,"output_tokens":8}},"rate_limits":{"limit_id":"fixture","primary":{"used_percent":20}}}});
    write_records(&path, &[meta(SID, &scratch.0), record])?;
    fs::OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(b"{\"type\":\"event_msg\"")?;
    let snapshot = codex::usage::read_tail(&path, SID);
    assert_eq!(snapshot.tokens, Some(50));
    assert_eq!(snapshot.windows.len(), 1);
    assert!(
        codex::usage::read_tail(&path, "11111111-2222-3333-4444-555555555555")
            .tokens
            .is_none()
    );
    Ok(())
}

#[test]
fn codex_visible_authentication_errors_block_empty_composer() -> Result {
    let mut errors = vec!["Invalid API key".to_owned(), "Not logged in".to_owned()];
    for name in [
        "login--refresh-expired",
        "login--refresh-reused",
        "login--refresh-revoked",
        "login--refresh-failed",
        "login--account-changed",
    ] {
        let case: Value = serde_json::from_slice(&fs::read(
            fixtures().join(format!("screens/codex/{name}.json")),
        )?)?;
        errors.push(
            case["screen"]
                .as_str()
                .ok_or("screen")?
                .lines()
                .next()
                .ok_or("error line")?
                .to_owned(),
        );
    }
    for error in errors {
        let frame = format!("{error}\nStatus A\nStatus B\nStatus C\n› \n");
        let obs = screen::observe(
            &screen::PaneEvidence {
                frame: &frame,
                running: true,
                binding: None,
                rollout: None,
                recent: false,
                now: 0,
            },
            &json!({}),
        );
        assert_eq!(obs.activity, "needs_you");
        assert_eq!(obs.blocked.as_ref().map(|b| b.kind.as_str()), Some("login"));
        assert_eq!(
            screen::ready_reason(&obs, true, &json!({}), false),
            "dialog open"
        );
    }
    Ok(())
}

#[test]
fn codex_middle_rewrites_reset_stale_events() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let scratch = Scratch::new()?;
    let tail = "tail".repeat(2000);
    let records = [
        meta(SID, &scratch.0),
        message(1, "Original λ"),
        message(2, &tail),
    ];
    for (case, appended) in [("same-length", false), ("rewrite-and-append", true)] {
        let path = scratch.0.join(format!("{case}.jsonl"));
        write_records(&path, &records)?;
        let mut reader = transcript::Reader::new(SID);
        let initial = reader.read(&path);
        assert!(!initial.pending, "{case}");
        assert!(
            initial
                .events
                .iter()
                .any(|event| event.text == "Original λ"),
            "{case}"
        );

        let original = fs::read_to_string(&path)?;
        let mut rewritten = original.replace("Original", "Modified");
        assert_eq!(original.len(), rewritten.len(), "{case}");
        let anchor = original.len() - 256;
        assert_eq!(
            original.as_bytes()[anchor..],
            rewritten.as_bytes()[anchor..],
            "{case}"
        );
        let mut file = fs::OpenOptions::new().write(true).open(&path)?;
        if appended {
            rewritten.push_str(&format!("{}\n", message(3, "appended")));
        }
        file.write_all(rewritten.as_bytes())?;
        if !appended {
            file.set_times(
                fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)),
            )?;
        }

        let batch = reader.read(&path);
        assert!(batch.reset && batch.reconcile && !batch.pending, "{case}");
        let mut expected = vec!["Modified λ", tail.as_str()];
        if appended {
            expected.push("appended");
        }
        assert!(
            batch
                .events
                .iter()
                .filter(|event| event.kind == "assistant")
                .map(|event| event.text.as_str())
                .eq(expected.iter().copied()),
            "{case}"
        );
        assert!(
            reader
                .parser
                .snapshot()
                .iter()
                .filter(|event| event.kind == "assistant")
                .map(|event| event.text.as_str())
                .eq(expected),
            "{case}"
        );
    }
    Ok(())
}

#[test]
fn codex_prefix_verification_spans_bounded_polls() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let scratch = Scratch::new()?;
    let path = scratch.0.join("rollout.jsonl");
    let mut records = vec![meta(SID, &scratch.0), message(1, "Original")];
    records.extend((2..180).map(|i| message(i, &"p".repeat(8192))));
    write_records(&path, &records)?;
    let mut reader = transcript::Reader::new(SID);
    for _ in 0..100 {
        if !reader.read(&path).pending {
            break;
        }
    }
    let original = fs::read_to_string(&path)?;
    fs::write(
        &path,
        format!(
            "{}{}\n",
            original.replace("Original", "Modified"),
            message(200, "append")
        ),
    )?;
    let first = reader.read(&path);
    assert!(first.pending && first.reconcile && !first.reset);
    assert!(first.bytes_read <= transcript::READ_LIMIT);
    let mut reset = false;
    for _ in 0..100 {
        let batch = reader.read(&path);
        assert!(batch.bytes_read <= transcript::READ_LIMIT);
        reset |= batch.reset;
        if !batch.pending {
            break;
        }
    }
    assert!(reset);
    assert!(
        reader
            .parser
            .snapshot()
            .iter()
            .any(|e| e.text == "Modified")
    );
    Ok(())
}

#[test]
fn codex_decoded_identity_rejects_changed_source_and_session() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let scratch = Scratch::new()?;
    let path = scratch.0.join("decoded-source.zst");
    fs::write(&path, b"synthetic compressed source")?;
    let source = transcript::DecodedSource::new(&path, SID)?;
    let mut reader = transcript::Reader::new(SID);
    let records = format!("{}\n{}\n", meta(SID, &scratch.0), message(1, "decoded"));
    reader.read_decoded(&source, &mut std::io::Cursor::new(&records));
    assert!(reader.parser.snapshot().iter().any(|e| e.text == "decoded"));
    fs::write(&path, b"changed source")?;
    let batch = reader.read_decoded(&source, &mut std::io::Cursor::new(&records));
    assert!(batch.reconcile && reader.parser.reconcile);
    assert_eq!(batch.bytes_read, 0);
    let source = transcript::DecodedSource::new(&path, "11111111-2222-3333-4444-555555555555")?;
    assert!(
        reader
            .read_decoded(&source, &mut std::io::Cursor::new(records))
            .reset
    );
    assert!(reader.parser.state.session_id.is_none());
    Ok(())
}

fn item(item: Value) -> Value {
    json!({"type":"event_msg","timestamp":"2000-01-01T00:00:00Z","payload":{"type":"item_completed","item":item}})
}
fn script_call(call: &str, input: &str) -> Value {
    json!({"type":"response_item","payload":{"type":"custom_tool_call","id":format!("record-{call}"),"call_id":call,"name":"exec","status":"completed","input":input}})
}
fn script_output(call: &str, body: &str) -> Value {
    json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":call,"output":[{"type":"input_text","text":"Script completed\nWall time 0.2 seconds\nOutput:\n"},{"type":"input_text","text":body}]}})
}
fn command(id: &str, command: &str, exit: i64) -> Value {
    item(
        json!({"type":"CommandExecution","id":id,"command":["/bin/sh","-lc",command],"cwd":"/fixture","parsed_cmd":[{"type":"unknown","cmd":command}],"status":if exit == 0 {"completed"} else {"failed"},"aggregated_output":format!("ran {command}"),"exit_code":exit}),
    )
}

#[test]
fn codex_user_rows_keep_only_what_the_person_typed() {
    let mut parser = transcript::Parser::for_transcript(SID);
    parser.feed(&meta(SID, std::path::Path::new("/fixture")), 0);
    let injected = parser.feed(&json!({"type":"response_item","payload":{"type":"message","id":"context","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions for /fixture\nfollow the guide"},{"type":"input_text","text":"<environment_context>\n<cwd>/fixture</cwd>\n</environment_context>"}],"internal_chat_message_metadata_passthrough":{"content_item_kinds":["agents_md.instructions","environments.environment_context"]}}}), 1);
    assert!(injected.is_empty());
    let legacy = parser.feed(&json!({"type":"response_item","payload":{"type":"message","id":"legacy","role":"user","content":[{"type":"input_text","text":"<environment_context>\n<cwd>/fixture</cwd>\n</environment_context>"}]}}), 2);
    assert!(legacy.is_empty());
    let mixed = parser.feed(&json!({"type":"response_item","payload":{"type":"message","id":"mixed","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions for /fixture"},{"type":"input_text","text":"ship the fix"},{"type":"input_image","image_url":"data:image/png;base64,AAAA"}],"internal_chat_message_metadata_passthrough":{"content_item_kinds":["agents_md.instructions","user.text","user.image"]}}}), 3);
    assert_eq!(mixed.len(), 1);
    assert_eq!(mixed[0].kind, "user");
    assert_eq!(mixed[0].text.trim_end(), "ship the fix");
    assert_eq!(
        mixed[0]
            .attachments
            .as_ref()
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    let plain = parser.feed(&json!({"type":"response_item","payload":{"type":"message","id":"plain","role":"user","content":[{"type":"input_text","text":"hello"}]}}), 4);
    assert_eq!(plain[0].text, "hello");
    let silent = parser.feed(&json!({"type":"response_item","payload":{"type":"message","id":"silent","role":"assistant","content":[{"type":"output_text","text":" "}]}}), 5);
    assert!(silent.is_empty());
}

#[test]
fn codex_script_calls_become_the_commands_they_ran() {
    let mut parser = transcript::Parser::for_transcript(SID);
    parser.feed(&meta(SID, std::path::Path::new("/fixture")), 0);
    let running = parser.feed(
        &script_call(
            "call-a",
            "text(await tools.exec_command({cmd:\"git status --short\"}))",
        ),
        1,
    );
    let tool = running[0].tool.as_ref().unwrap_or(&Value::Null);
    assert_eq!(tool["title"], "git status --short");
    assert_eq!(tool["category"], "shell");
    assert_eq!(tool["status"], "running");
    let done = parser.feed(&command("exec-1", "git status --short", 0), 2);
    assert_eq!(done[0].id, running[0].id);
    let tool = done[0].tool.as_ref().unwrap_or(&Value::Null);
    assert_eq!(tool["name"], "exec_command");
    assert_eq!(tool["title"], "git status --short");
    assert_eq!(tool["status"], "ok");
    assert_eq!(tool["result"]["text"], "ran git status --short");
    assert_eq!(tool["result"]["exit"], 0);
    assert!(parser.feed(&script_output("call-a", "{}"), 3).is_empty());

    let fanned = parser.feed(
        &script_call(
            "call-b",
            "await Promise.all([tools.exec_command({cmd:'make check'}),tools.exec_command({cmd:'make lint'})])",
        ),
        4,
    );
    let first = parser.feed(&command("exec-2", "make check", 2), 5);
    let second = parser.feed(&command("exec-3", "make lint", 0), 6);
    assert_eq!(first[0].id, fanned[0].id);
    assert_ne!(second[0].id, fanned[0].id);
    assert_eq!(
        first[0].tool.as_ref().unwrap_or(&Value::Null)["status"],
        "error"
    );
    assert!(parser.feed(&script_output("call-b", "{}"), 7).is_empty());

    let typed = parser.feed(
        &script_call(
            "call-c",
            "text(await tools.write_stdin({session_id:7,chars:\"q\\n\"}))",
        ),
        8,
    );
    assert_eq!(
        typed[0].tool.as_ref().unwrap_or(&Value::Null)["title"],
        "q\n"
    );
    let settled = parser.feed(
        &script_output("call-c", "{\"output\":\"quit\",\"exit_code\":0}"),
        9,
    );
    assert_eq!(settled[0].id, typed[0].id);
    let tool = settled[0].tool.as_ref().unwrap_or(&Value::Null);
    assert_eq!(tool["status"], "ok");
    assert_eq!(tool["result"]["text"], "quit");
    let late = parser.feed(&command("exec-4", "printf late", 0), 10);
    assert_eq!(late[0].id, typed[0].id);
    assert_eq!(parser.call_count(), 0);
}

#[test]
fn codex_completed_items_carry_diffs_searches_and_images() {
    let mut parser = transcript::Parser::for_transcript(SID);
    parser.feed(&meta(SID, std::path::Path::new("/fixture")), 0);
    let change = parser.feed(&item(json!({"type":"FileChange","id":"change-1","status":"completed","changes":{"/fixture/src/lib.rs":{"type":"update","unified_diff":"@@ -1,1 +1,1 @@\n-old\n+new\n","move_path":null},"/fixture/notes.txt":{"type":"add","content":"one\ntwo\n"}}})), 1);
    let tool = change[0].tool.as_ref().unwrap_or(&Value::Null);
    assert_eq!(tool["category"], "edit");
    assert_eq!(tool["title"], "2 files: notes.txt, lib.rs");
    assert_eq!(
        tool["result"]["diff"],
        "--- /dev/null\n+++ b/fixture/notes.txt\n@@ -0,0 +1,2 @@\n+one\n+two\n--- a/fixture/src/lib.rs\n+++ b/fixture/src/lib.rs\n@@ -1,1 +1,1 @@\n-old\n+new\n"
    );
    let search = parser.feed(&item(json!({"type":"Extension","kind":"web.search","id":"search-1","query":"synthetic query","action":{"type":"search"},"results":[{"type":"text_result","title":"First result"}]})), 2);
    let tool = search[0].tool.as_ref().unwrap_or(&Value::Null);
    assert_eq!(tool["category"], "web");
    assert_eq!(tool["title"], "synthetic query");
    assert_eq!(tool["result"]["text"], "First result");
    let image = parser.feed(
        &item(json!({"type":"ImageView","id":"image-1","path":"/fixture/shot.png"})),
        3,
    );
    assert_eq!(
        image[0].tool.as_ref().unwrap_or(&Value::Null)["title"],
        "/fixture/shot.png"
    );
    for ignored in [
        "Reasoning",
        "AgentMessage",
        "UserMessage",
        "ContextCompaction",
    ] {
        assert!(
            parser
                .feed(&item(json!({"type":ignored,"id":"ignored"})), 4)
                .is_empty()
        );
    }
}

struct ObservedRollout {
    root: Scratch,
    processes: [airship_engine::host::process::ProcessIdentity; 1],
    opened: [runtimes::OpenFile; 1],
    state: Value,
}

impl ObservedRollout {
    fn new() -> Result<Self> {
        use airship_engine::host::process::{NativeStartIdentity, ProcessIdentity};
        let root = Scratch::new()?;
        let process = ProcessIdentity {
            pid: 900001,
            uid: 501,
            boot_id: "fixture".into(),
            start: NativeStartIdentity::LinuxTicks(123),
        };
        let directory = root.0.join("sessions");
        fs::create_dir(&directory)?;
        let path = directory.join(format!("rollout-{SID}.jsonl"));
        write_records(&path, &[meta(SID, &root.0)])?;
        let identity = codex::session::FileIdentity::at(&path)?;
        let opened = [runtimes::OpenFile {
            process: process.clone(),
            path,
            device: identity.device,
            inode: identity.inode,
        }];
        Ok(Self {
            root,
            processes: [process],
            opened,
            state: json!({"session_id":SID}),
        })
    }

    fn input(&self) -> runtimes::ReadInput<'_> {
        runtimes::ReadInput {
            config: &self.root.0,
            cwd: &self.root.0,
            launch: "fixture-launch",
            pane: "%1",
            pane_pid: self.processes[0].pid,
            processes: &self.processes,
            opened: &self.opened,
            expected_session: Some(SID),
            frame: "❯ ",
            running: true,
            recent: true,
            now: 1000,
            state: &self.state,
        }
    }

    fn append(&self) -> Result<fs::File> {
        Ok(fs::OpenOptions::new()
            .append(true)
            .open(&self.opened[0].path)?)
    }
}

fn budget(bytes: usize) -> runtimes::ReadBudget {
    runtimes::ReadBudget::new(bytes, std::time::Duration::from_millis(10))
}

fn assert_pending(turn: &runtimes::ReadTurn) {
    assert!(!turn.complete && turn.continuation && !turn.first_input_ready);
    assert!(turn.retained.is_none() && turn.tokens.is_none() && turn.window.is_none());
    assert_eq!(
        airship_engine::delivery::ready(true, "live", turn.complete, &turn.observation),
        "busy"
    );
}

#[test]
fn codex_observation_survives_interrupted_discovery() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let rollout = ObservedRollout::new()?;
    let mut file = rollout.append()?;
    for i in 0..64 {
        writeln!(file, "{}", message(i, &"p".repeat(1024)))?;
    }
    let mut reader = runtimes::ReadAdapter::Codex.reader(Some(SID));
    let mut input = rollout.input();
    let partial = reader.poll_with_budget(&input, &mut budget(16384));
    assert_pending(&partial);
    assert!(partial.offset > 0);
    let other = "11111111-2222-3333-4444-555555555555";
    let path = rollout
        .root
        .0
        .join(format!("sessions/rollout-{other}.jsonl"));
    let mut header = meta(other, input.cwd);
    header["payload"]["source"] = json!("subagent");
    header["payload"]["padding"] = json!("p".repeat(1024));
    write_records(&path, &[header])?;
    let file_id = codex::session::FileIdentity::at(&path)?;
    let mut opened = rollout.opened.to_vec();
    opened.push(runtimes::OpenFile {
        path: path.clone(),
        device: file_id.device,
        inode: file_id.inode,
        process: input.processes[0].clone(),
    });
    input.opened = &opened;
    let interrupted = reader.poll_with_budget(&input, &mut budget(1));
    assert_pending(&interrupted);
    assert_eq!(interrupted.offset, partial.offset);
    assert!(interrupted.observation.session_id.is_none());
    let resumed = reader.poll_with_budget(&input, &mut budget(16384));
    assert_pending(&resumed);
    assert!(
        resumed.offset > partial.offset,
        "discovery discarded the parsed prefix"
    );
    let mut fresh = runtimes::ReadAdapter::Codex.reader(Some(SID));
    let slice = fs::metadata(&path)?.len() as usize + 32;
    let mut limit = budget(slice);
    assert_pending(&fresh.poll_with_budget(&input, &mut limit));
    assert_eq!(limit.remaining(), 0);
    let complete = (0..128)
        .find_map(|_| {
            let turn = fresh.poll_with_budget(&input, &mut budget(slice));
            if !turn.complete {
                assert_pending(&turn);
            }
            turn.complete.then_some(turn)
        })
        .ok_or("candidate headers starved transcript reads")?;
    assert_eq!(complete.offset, file.metadata()?.len());
    assert!(fresh.verification_stamp(&rollout.opened[0].path).is_some());
    write_records(&path, &[meta(other, input.cwd)])?;
    assert!(fresh.verification_stamp(&rollout.opened[0].path).is_none());
    let ambiguous = fresh.poll(&input);
    assert!(!ambiguous.complete && ambiguous.observation.session_id.is_none());
    input.opened = &rollout.opened;
    input.expected_session = Some(other);
    let mismatch = reader.poll(&input);
    assert!(!mismatch.complete && !mismatch.first_input_ready);
    assert!(mismatch.input_error.is_some() && mismatch.observation.session_id.is_none());
    Ok(())
}

#[test]
fn codex_observation_growing_prefix_requires_a_stable_verification() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let rollout = ObservedRollout::new()?;
    let mut file = rollout.append()?;
    writeln!(file, "{}", message(0, "original"))?;
    for i in 1..65 {
        writeln!(file, "{}", message(i, &"p".repeat(1024)))?;
    }
    let mut reader = runtimes::ReadAdapter::Codex.reader(Some(SID));
    let mut input = rollout.input();
    let mut initial = reader.poll(&input);
    for _ in 0..32 {
        if initial.complete {
            break;
        }
        initial = reader.poll(&input);
    }
    assert!(initial.complete);
    input.frame = "• Working (esc to interrupt)\n❯ ";
    let mut consumed = 0;
    let mut offset = initial.offset;
    for i in 65..85 {
        writeln!(file, "{}", message(i, "appended"))?;
        let mut limit = budget(65536);
        let turn = reader.poll_with_budget(&input, &mut limit);
        consumed += 65536 - limit.remaining();
        assert_pending(&turn);
        assert!(!turn.reset && turn.input_error.is_none());
        assert!(turn.offset > offset || i == 65, "append {i} was not read");
        offset = turn.offset;
        assert_eq!(turn.observation.activity, "working");
        assert_eq!(turn.observation.session_id.as_deref(), Some(SID));
    }
    assert!(
        consumed < 65536 + 20 * 20480,
        "reread {consumed} bytes during growth"
    );
    assert_pending(&reader.poll_with_budget(&input, &mut budget(16384)));
    let mut advanced = 0;
    for _ in 0..32 {
        let position = reader.read_position();
        let next = reader.poll_with_budget(&input, &mut budget(16384));
        assert_pending(&next);
        assert_eq!(next.offset, offset);
        advanced += usize::from(reader.read_position() > position);
        if advanced == 3 {
            break;
        }
    }
    assert_eq!(advanced, 3, "a quiet prefix stopped being verified");
    let path = &rollout.opened[0].path;
    let replacement = fs::read_to_string(path)?.replace("original", "modified");
    fs::write(path, replacement)?;
    writeln!(
        file,
        "{}",
        json!({"type":"event_msg","payload":{"type":"task_complete"}})
    )?;
    input.frame = "❯ ";
    let mut reset = false;
    for _ in 0..64 {
        let turn = reader.poll_with_budget(&input, &mut budget(16384));
        reset |= turn.reset;
        if turn.complete {
            assert!(reset);
            assert!(turn.events.iter().any(|event| event.text == "modified"));
            assert!(!turn.events.iter().any(|event| event.text == "original"));
            assert_eq!(turn.offset, file.metadata()?.len());
            assert_eq!(
                airship_engine::delivery::ready(true, "live", turn.complete, &turn.observation),
                ""
            );
            return Ok(());
        }
        assert!(!turn.first_input_ready);
    }
    Err("stable rollout never verified".into())
}

#[test]
fn codex_observation_retains_a_bounded_tail_after_long_history() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let rollout = ObservedRollout::new()?;
    let mut file = rollout.append()?;
    let text = "p".repeat(4096);
    for i in 0..1100 {
        writeln!(file, "{}", message(i, &text))?;
    }
    writeln!(file, "{}", message(1100, "latest reply"))?;
    writeln!(
        file,
        "{}",
        json!({"type":"event_msg","payload":{"type":"task_complete"}})
    )?;
    let mut reader = runtimes::ReadAdapter::Codex.reader(Some(SID));
    let input = rollout.input();
    let mut stored = std::collections::BTreeMap::new();
    for _ in 0..512 {
        let turn = reader.poll_with_budget(&input, &mut budget(65536));
        assert!(!turn.first_input_ready && turn.history_seen);
        assert!(turn.input_error.is_none(), "{:?}", turn.input_error);
        for event in &turn.events {
            stored.insert(event.id.clone(), serde_json::to_vec(event)?.len());
        }
        if let Some(ids) = &turn.retained {
            stored.retain(|id, _| ids.contains(id));
        }
        assert!(stored.len() <= transcript::EVENT_LIMIT);
        assert!(stored.values().sum::<usize>() <= transcript::RETAIN_LIMIT);
        if turn.complete {
            assert_eq!(turn.observation.session_id.as_deref(), Some(SID));
            assert_eq!(turn.observation.last_message, "latest reply");
            assert_eq!(turn.offset, file.metadata()?.len());
            assert_eq!(
                airship_engine::delivery::ready(true, "live", turn.complete, &turn.observation),
                ""
            );
            assert!(runtimes::ReadAdapter::Codex.ready(&turn.observation, input.state));
            assert!(
                turn.events
                    .last()
                    .is_some_and(|event| event.text == "latest reply")
            );
            return Ok(());
        }
        assert_pending(&turn);
    }
    Err("long rollout never settled".into())
}

#[test]
fn codex_observation_eviction_cannot_hide_a_running_tool() -> Result {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    for (evicted, retained) in [(false, false), (true, false), (false, true)] {
        let rollout = ObservedRollout::new()?;
        let mut file = rollout.append()?;
        if evicted {
            writeln!(file, "{}", script_call("unfinished", "synthetic"))?;
        }
        for i in 0..=transcript::EVENT_LIMIT {
            writeln!(file, "{}", message(i, "reply"))?;
        }
        if retained {
            writeln!(file, "{}", script_call("unfinished", "synthetic"))?;
        }
        writeln!(
            file,
            "{}",
            json!({"type":"event_msg","payload":{"type":"task_complete"}})
        )?;
        let mut reader = runtimes::ReadAdapter::Codex.reader(Some(SID));
        let input = rollout.input();
        let mut turn = reader.poll(&input);
        for _ in 0..64 {
            if !turn.continuation {
                break;
            }
            assert_pending(&turn);
            turn = reader.poll(&input);
        }
        assert!(!turn.first_input_ready);
        assert_eq!(turn.offset, file.metadata()?.len());
        assert_eq!(turn.complete, !evicted && !retained);
        assert_eq!(turn.input_error.is_some(), evicted);
        if evicted || retained {
            assert_eq!(turn.reconciliation, evicted);
            assert!(turn.retained.is_none());
            assert_eq!(
                airship_engine::delivery::ready(true, "live", turn.complete, &turn.observation),
                "busy"
            );
            if retained {
                writeln!(file, "{}", script_output("unfinished", "done"))?;
                assert!((0..32).any(|_| reader.poll(&input).complete));
            }
        } else {
            assert_eq!(turn.events.len(), transcript::EVENT_LIMIT);
        }
    }
    Ok(())
}

#[test]
fn codex_image_descriptors_count_only_decoded_bytes() {
    let mut parser = transcript::Parser::for_transcript(SID);
    parser.feed(&meta(SID, std::path::Path::new("/fixture")), 0);
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    let rows = parser.feed(&json!({"type":"response_item","payload":{"type":"message","id":"images","role":"user","content":[
            {"type":"input_image","image_url":format!("data:image/png;base64,{png}")},
            {"type":"input_image","image_url":"data:image/png;base64,AQ=="},
            {"type":"input_image","image_url":"https://example.invalid/image"}
        ]}}), 1);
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
