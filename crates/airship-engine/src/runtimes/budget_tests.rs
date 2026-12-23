use super::*;
use serde_json::json;
use std::{fs, io, time::Duration};

#[test]
fn native_conversation_commands_have_adapter_owned_boundaries() {
    for text in ["/clear", " /clear ", "/new named", "/reset"] {
        assert_eq!(
            ReadAdapter::Claude.input_control(text).ok().flatten(),
            Some(crate::delivery::InputControl::Clear)
        );
    }
    for text in ["/clear", "/new", "/resume exact-session", "/fork"] {
        assert!(ReadAdapter::Codex.input_control(text).is_err());
    }
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        for text in [
            "Explain /clear",
            "`/new`",
            "/clearer",
            "quote: /resume",
            "@reply /clear",
        ] {
            assert_eq!(adapter.input_control(text).ok().flatten(), None);
        }
    }
}

#[test]
fn lost_history_never_becomes_complete_or_first_input_ready()
-> Result<(), Box<dyn std::error::Error>> {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    use std::{io::Write, os::unix::fs::MetadataExt};
    let root = std::env::temp_dir().join(format!(
        "airship-history-loss-{}",
        crate::operations::random_hex(8)?
    ));
    fs::create_dir_all(root.join("sessions"))?;
    let root = root.canonicalize()?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let session = "12345678-1234-4234-8234-123456789abc";
        let process = crate::host::process::ProcessIdentity {
            pid: 900001,
            uid: 501,
            boot_id: "fixture".into(),
            start: crate::host::process::NativeStartIdentity::LinuxTicks(42),
        };
        let processes = [process.clone()];
        for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
            for bad in [
                "malformed complete record".into(),
                "x".repeat(1024 * 1024 + 1),
            ] {
                let (name, header, user) = match adapter {
                    ReadAdapter::Antigravity => unreachable!(),
                    ReadAdapter::Claude => (
                        format!("{session}.jsonl"),
                        json!({"type":"system","subtype":"session_start","uuid":"header","sessionId":session}),
                        json!({"type":"user","uuid":"later","sessionId":session,"message":{"content":"retained input"}}),
                    ),
                    ReadAdapter::Codex => (
                        format!("rollout-{session}.jsonl"),
                        json!({"type":"session_meta","payload":{"id":session,"cwd":root,"source":"cli"}}),
                        json!({"type":"response_item","payload":{"type":"message","id":"later","role":"user","content":[{"type":"input_text","text":"retained input"}]}}),
                    ),
                };
                let path = root.join("sessions").join(name);
                fs::write(&path, format!("{header}\n{bad}\n"))?;
                let metadata = fs::metadata(&path)?;
                let opened = [OpenFile {
                    process: process.clone(),
                    path: path.clone(),
                    device: metadata.dev(),
                    inode: metadata.ino(),
                }];
                let state = json!({"transcript":path,"session_id":session});
                let input = ReadInput {
                    config: &root,
                    cwd: &root,
                    launch: "fixture",
                    pane: "%1",
                    pane_pid: 900001,
                    processes: &processes,
                    opened: &opened,
                    expected_session: Some(session),
                    frame: "❯ \u{1b}[2mType a message\u{1b}[0m\n",
                    running: true,
                    recent: true,
                    now: 1000,
                    state: &state,
                };
                let mut reader = adapter.reader(Some(session));
                for _ in 0..16 {
                    let turn = reader.poll(&input);
                    assert!(!turn.complete && !turn.first_input_ready);
                }
                assert!(reader.poll(&input).diagnostic.is_some());
                fs::OpenOptions::new()
                    .append(true)
                    .open(&path)?
                    .write_all(format!("{user}\n").as_bytes())?;
                for _ in 0..16 {
                    let turn = reader.poll(&input);
                    assert!(!turn.complete && !turn.first_input_ready);
                }
                fs::write(&path, format!("{header}\n{user}\n"))?;
                let mut recovered = false;
                for _ in 0..16 {
                    let turn = reader.poll(&input);
                    assert!(!turn.first_input_ready);
                    recovered |= turn.complete && turn.history_seen;
                }
                assert!(recovered);
                fs::remove_file(path)?;
            }
        }
        Ok(())
    })();
    fs::remove_dir_all(root)?;
    result
}

fn claude_prefix_observation(
    records: &[Value],
    ready: bool,
    complete: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    use std::os::unix::fs::MetadataExt;
    let root = std::env::temp_dir().join(format!(
        "airship-metadata-read-{}",
        crate::operations::random_hex(8)?
    ));
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let session = "12345678-1234-4234-8234-123456789abc";
        fs::create_dir(root.join("sessions"))?;
        let path = root.join("sessions").join(format!("{session}.jsonl"));
        let mut body = format!(
            "{}\n",
            json!({"type":"system","subtype":"session_start","uuid":"header","sessionId":session})
        );
        for record in records {
            let mut record = record.clone();
            if record["sessionId"].is_null() {
                record["sessionId"] = json!(session);
            }
            body.push_str(&format!("{record}\n"));
        }
        fs::write(&path, body)?;
        let process = crate::host::process::ProcessIdentity {
            pid: 900001,
            uid: 501,
            boot_id: "fixture".into(),
            start: crate::host::process::NativeStartIdentity::LinuxTicks(42),
        };
        let processes = [process.clone()];
        let metadata = fs::metadata(&path)?;
        let opened = [OpenFile {
            process,
            path: path.clone(),
            device: metadata.dev(),
            inode: metadata.ino(),
        }];
        let state = json!({"transcript":path,"session_id":session,"started":999});
        for recent in [false, true] {
            let input = ReadInput {
                config: &root,
                cwd: &root,
                launch: "fixture",
                pane: "%1",
                pane_pid: 900001,
                processes: &processes,
                opened: &opened,
                expected_session: Some(session),
                frame: "❯ \u{1b}[2mType a message\u{1b}[0m\n",
                running: true,
                recent,
                now: 1000,
                state: &state,
            };
            let mut reader = ReadAdapter::Claude.reader(Some(session));
            for _ in 0..3 {
                let turn = reader.poll(&input);
                assert_eq!(turn.complete, complete, "{:?}", turn.diagnostic);
                assert!(turn.source_present);
                assert_eq!(turn.input_error.is_some(), !complete);
                assert_eq!(
                    turn.first_input_ready, ready,
                    "{} {}",
                    turn.observation.activity, turn.observation.reason
                );
                if ready {
                    assert!(!turn.history_seen);
                    assert_eq!(turn.observation.activity, "idle");
                    assert!(ReadAdapter::Claude.first_input_ready(input.frame, &turn.observation));
                    assert!(turn.events.iter().all(|event| event.kind == "notice"));
                }
                if complete && !recent && !ready {
                    assert!(
                        ReadAdapter::Claude.ready(&turn.observation, &state),
                        "{} {}",
                        turn.observation.activity,
                        turn.observation.reason
                    );
                }
                if !complete {
                    assert_eq!(
                        turn.diagnostic.as_deref(),
                        Some("transcript session evidence does not match")
                    );
                }
            }
        }
        Ok(())
    })();
    fs::remove_dir_all(root)?;
    result
}

#[test]
fn observer_metadata_without_startup_hook_preserves_first_input_readiness()
-> Result<(), Box<dyn std::error::Error>> {
    claude_prefix_observation(&[], true, true)?;
    claude_prefix_observation(
        &[
            json!({"type":"custom-title","customTitle":"synthetic title"}),
            json!({"type":"agent-name","agentName":"synthetic agent"}),
            json!({"type":"mode","mode":"synthetic"}),
            json!({"type":"permission-mode","permissionMode":"synthetic"}),
            json!({"type":"atis-latch","atis":"synthetic-latch"}),
            json!({"type":"bridge-session","bridgeSessionId":"synthetic-bridge","lastSequenceNum":0,"ownerAccountUuid":"synthetic-account","ownerOrganizationUuid":"synthetic-organization"}),
            json!({"type":"file-history-snapshot","messageId":"snapshot","snapshot":{},"isSnapshotUpdate":false}),
            json!({"type":"api-request-blob","hash":"synthetic-hash","message":{"role":"user","content":"synthetic context snapshot"}}),
            json!({"type":"future-setting","enabled":true}),
        ],
        true,
        true,
    )
}

#[test]
fn observer_metadata_cannot_hide_conflicting_native_session()
-> Result<(), Box<dyn std::error::Error>> {
    claude_prefix_observation(
        &[
            json!({"type":"custom-title","customTitle":"synthetic title"}),
            json!({"type":"mode","mode":"synthetic","sessionId":"87654321-1234-4234-8234-123456789abc"}),
        ],
        false,
        false,
    )
}

#[test]
fn conversation_nodes_remain_history_without_a_startup_hook()
-> Result<(), Box<dyn std::error::Error>> {
    for record in [
        json!({"type":"user","uuid":"input","message":{"content":"prior input"}}),
        json!({"type":"assistant","uuid":"reply","message":{"content":"prior reply"}}),
        json!({"type":"system","subtype":"compact_boundary"}),
        json!({"type":"summary","summary":"prior conversation"}),
        json!({"type":"progress","status":"working"}),
        json!({"type":"queue-operation","operation":"enqueue"}),
        json!({"type":"last-prompt","lastPrompt":"prior input"}),
        json!({"type":"future-user-submit","setting":true}),
        json!({"type":"future-event","payload":{"content":"prior input"}}),
    ] {
        claude_prefix_observation(&[record], false, true)?;
    }
    Ok(())
}

#[test]
fn bound_headers_require_complete_history_before_first_input()
-> Result<(), Box<dyn std::error::Error>> {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    use std::os::unix::fs::MetadataExt;
    let root = std::env::temp_dir().join(format!(
        "airship-header-read-{}",
        crate::operations::random_hex(8)?
    ));
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let session = "12345678-1234-4234-8234-123456789abc";
        let process = crate::host::process::ProcessIdentity {
            pid: 900001,
            uid: 501,
            boot_id: "fixture".into(),
            start: crate::host::process::NativeStartIdentity::LinuxTicks(42),
        };
        let processes = [process.clone()];
        fs::create_dir(root.join("sessions"))?;
        for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
            let path = root.join("sessions").join(match adapter {
                ReadAdapter::Antigravity => unreachable!(),
                ReadAdapter::Claude => format!("{session}.jsonl"),
                ReadAdapter::Codex => format!("rollout-{session}.jsonl"),
            });
            let header = match adapter {
                ReadAdapter::Antigravity => unreachable!(),
                ReadAdapter::Claude => {
                    json!({"type":"system","subtype":"session_start","uuid":"header","sessionId":session})
                }
                ReadAdapter::Codex => {
                    json!({"type":"session_meta","payload":{"id":session,"cwd":root,"source":"cli"}})
                }
            };
            let prior = match adapter {
                ReadAdapter::Antigravity => unreachable!(),
                ReadAdapter::Claude => {
                    json!({"type":"user","uuid":"prior","sessionId":session,"message":{"content":"existing native history ".repeat(1024)}})
                }
                ReadAdapter::Codex => {
                    json!({"type":"event_msg","payload":{"type":"user_message","message":"existing native history ".repeat(1024)}})
                }
            };
            let header = format!("{header}\n");
            fs::write(&path, format!("{header}{prior}\n"))?;
            let metadata = fs::metadata(&path)?;
            let opened = [OpenFile {
                process: process.clone(),
                path: path.clone(),
                device: metadata.dev(),
                inode: metadata.ino(),
            }];
            let state = json!({"transcript":path,"session_id":session});
            let input = ReadInput {
                config: &root,
                cwd: &root,
                launch: "resumed-or-adopted",
                pane: "%1",
                pane_pid: 900001,
                processes: &processes,
                opened: &opened,
                expected_session: Some(session),
                frame: "❯ \u{1b}[2mType a message\u{1b}[0m\n",
                running: true,
                recent: true,
                now: 1000,
                state: &state,
            };
            let mut reader = adapter.reader(Some(session));
            let mut budget = ReadBudget::new(8192 + header.len() + 2, Duration::from_secs(1));
            let partial = reader.poll_with_budget(&input, &mut budget);
            assert!(!partial.complete);
            assert!(partial.source_present);
            assert!(partial.input_error.is_none());
            assert!(!partial.first_input_ready);
            assert_eq!(partial.offset, header.len() as u64);
            assert!(!partial.history_seen);
            let complete = reader.poll(&input);
            assert!(complete.complete, "{:?}", complete.diagnostic);
            assert!(complete.history_seen);
            assert!(!complete.first_input_ready);
            fs::write(&path, &header)?;
            let mut reader = adapter.reader(Some(session));
            let empty = reader.poll(&input);
            assert!(empty.complete, "{:?}", empty.diagnostic);
            assert!(!empty.history_seen);
            assert!(empty.first_input_ready);
            assert_eq!(empty.observation.session_id.as_deref(), Some(session));
            assert_eq!(empty.observation.transcript.as_deref(), path.to_str());
            let conflict = match adapter {
                ReadAdapter::Antigravity => unreachable!(),
                ReadAdapter::Claude => {
                    json!({"type":"mode","sessionId":"87654321-1234-4234-8234-123456789abc","mode":"synthetic"})
                }
                ReadAdapter::Codex => {
                    json!({"type":"session_meta","payload":{"id":"87654321-1234-4234-8234-123456789abc","cwd":root}})
                }
            };
            fs::write(&path, format!("{header}{conflict}\n"))?;
            for _ in 0..3 {
                let invalid = reader.poll(&input);
                assert!(invalid.source_present);
                assert!(!invalid.complete && !invalid.first_input_ready);
                assert!(invalid.input_error.is_some());
            }
            fs::remove_file(path)?;
        }
        Ok(())
    })();
    fs::remove_dir_all(root)?;
    result
}

#[test]
fn deferred_context_requests_followup_after_transcript_changes()
-> Result<(), Box<dyn std::error::Error>> {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let root = std::env::temp_dir().join(format!(
        "airship-context-read-{}",
        crate::operations::random_hex(8)?
    ));
    fs::create_dir(&root)?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let path = root.join("fixture-session.jsonl");
        let state = json!({"transcript":path});
        let input = ReadInput {
            config: &root,
            cwd: &root,
            launch: "fixture-launch",
            pane: "%1",
            pane_pid: 900001,
            processes: &[],
            opened: &[],
            expected_session: Some("fixture-session"),
            frame: "❯ ",
            running: true,
            recent: false,
            now: 200,
            state: &state,
        };
        let mut reader = ReadAdapter::Claude.reader(input.expected_session);
        assert!(!reader.needs_followup());
        for tokens in [50000, 700001] {
            fs::write(
                &path,
                format!(
                    "{}\n",
                    json!({
                        "type":"assistant","uuid":"reply","sessionId":"fixture-session",
                        "message":{"content":"synthetic","usage":{"input_tokens":tokens,"cache_read_input_tokens":2000}}
                    })
                ),
            )?;
            let mut settled = None;
            for _ in 0..4 {
                let turn = reader.poll(&input);
                if !reader.needs_followup() && !turn.continuation && !turn.reconciliation {
                    settled = Some(turn);
                    break;
                }
            }
            let turn = settled.ok_or("context never settled")?;
            assert!(turn.complete);
            assert_eq!(turn.observation.ctx_tokens, Some(tokens + 2000));
            assert!(!reader.needs_followup());
        }
        use std::io::Write;
        for (record, expected) in [
            (json!({"type":"system","subtype":"compact_boundary"}), None),
            (
                json!({"type":"user","isCompactSummary":true,"message":{"content":"Compacted summary"}}),
                None,
            ),
            (
                json!({"type":"assistant","uuid":"after-compact","message":{"content":"New reply","usage":{"input_tokens":12000}}}),
                Some(12000),
            ),
        ] {
            writeln!(fs::OpenOptions::new().append(true).open(&path)?, "{record}")?;
            for _ in 0..4 {
                let turn = reader.poll(&input);
                if !reader.needs_followup() && !turn.continuation && !turn.reconciliation {
                    assert!(turn.complete);
                    assert_eq!(turn.observation.ctx_tokens, expected);
                    break;
                }
                assert!(reader.needs_followup());
            }
            assert!(!reader.needs_followup());
        }
        Ok(())
    })();
    fs::remove_dir_all(root)?;
    result
}

#[test]
fn screens_block_without_transcripts_or_session_binding() -> Result<(), Box<dyn std::error::Error>>
{
    let root = std::env::temp_dir().join(format!(
        "airship-screen-read-{}",
        crate::operations::random_hex(8)?
    ));
    fs::create_dir(&root)?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
            let runtime = if matches!(adapter, ReadAdapter::Claude) {
                "claude"
            } else {
                "codex"
            };
            for fixture in ["trust", "login", "picker"]
                .into_iter()
                .chain((matches!(adapter, ReadAdapter::Claude)).then_some("trust--unnumbered"))
                .chain((matches!(adapter, ReadAdapter::Claude)).then_some("login--not-logged-in"))
            {
                let value: Value = serde_json::from_str(&fs::read_to_string(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
                        "tests/fixtures/runtimes/screens/{runtime}/{fixture}.json"
                    )),
                )?)?;
                let frame = value["screen"].as_str().ok_or("screen missing")?;
                for session in [None, Some("fixture-session")] {
                    for now in [101, 200] {
                        let mut reader = adapter.reader(session);
                        let turn = reader.poll(&ReadInput {
                            config: &root,
                            cwd: &root,
                            launch: "fixture-launch",
                            pane: "%1",
                            pane_pid: 900001,
                            processes: &[],
                            opened: &[],
                            expected_session: session,
                            frame,
                            running: true,
                            recent: false,
                            now,
                            state: &serde_json::json!({"session_id":session,"started":100}),
                        });
                        assert!(!turn.complete);
                        assert!(turn.events.is_empty());
                        assert_eq!(
                            turn.observation.activity, "needs_you",
                            "{runtime}/{fixture}/{session:?}"
                        );
                        assert!(turn.observation.blocked.is_some());
                        assert_ne!(turn.observation.turn_active, Some(true));
                        assert!(turn.observation.transcript.is_none());
                        if fixture == "trust--unnumbered" {
                            assert_eq!(turn.observation.draft, "");
                            assert_eq!(
                                turn.observation.blocked.as_ref().ok_or("block")?.options,
                                ["No, exit", "Yes, I trust this folder"]
                            );
                            assert_eq!(adapter.dialog_key(frame, 2), Some("Down"));
                            let selected = frame.replace("❯ No, exit", "  No, exit").replace(
                                "  Yes, I trust this folder",
                                "❯ Yes, I trust this folder",
                            );
                            assert_eq!(adapter.dialog_key(&selected, 2), Some("Enter"));
                            assert_eq!(adapter.dialog_key(&selected, 1), Some("Up"));
                            assert_eq!(
                                claude::screen::detect(&selected, now)
                                    .ok_or("selected block")?
                                    .fingerprint,
                                turn.observation
                                    .blocked
                                    .as_ref()
                                    .ok_or("block")?
                                    .fingerprint
                            );
                            assert!(claude::screen::detect(&format!("{frame}\n❯ "), now).is_none());
                            let history = format!("{frame}\n{selected}");
                            assert_eq!(
                                claude::screen::detect(&history, now)
                                    .ok_or("history block")?
                                    .fingerprint,
                                turn.observation
                                    .blocked
                                    .as_ref()
                                    .ok_or("block")?
                                    .fingerprint
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    })();
    fs::remove_dir_all(root)?;
    result
}

#[test]
fn unfamiliar_startup_screen_never_becomes_idle() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "airship-start-screen-{}",
        crate::operations::random_hex(8)?
    ));
    fs::create_dir(&root)?;
    fs::create_dir(root.join("sessions"))?;
    fs::write(
        root.join("sessions/900001.json"),
        serde_json::json!({
            "pid":900001,"sessionId":"fixture-session","tmux":{"pane":"%1"},"status":"idle"
        })
        .to_string(),
    )?;
    let processes = [crate::host::process::ProcessIdentity {
        pid: 900001,
        uid: 501,
        boot_id: "fixture-boot".into(),
        start: crate::host::process::NativeStartIdentity::LinuxTicks(123),
    }];
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        let turn = adapter.reader(None).poll(&ReadInput {
            config: &root,
            cwd: &root,
            launch: "fixture",
            pane: "%1",
            pane_pid: 900001,
            processes: &processes,
            opened: &[],
            expected_session: Some("fixture-session"),
            frame: "Choose how to proceed:\n  Continue\n  Cancel\nEnter to confirm",
            running: true,
            recent: false,
            now: 200,
            state: &serde_json::json!({"started":100,"session_id":"fixture-session","transcript":root.join("not-created.jsonl")}),
        });
        assert_eq!(turn.observation.activity, "unknown");
        assert_ne!(turn.observation.turn_active, Some(false));
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn discovery_and_transcripts_share_remaining_bytes_and_deadline() -> io::Result<()> {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    let token = crate::operations::random_hex(8).map_err(io::Error::other)?;
    let root = std::env::temp_dir().join(format!("airship-read-{token}"));
    fs::create_dir(&root)?;
    let result = (|| {
        fs::create_dir(root.join("sessions"))?;
        let record =
            serde_json::json!({"pid":42,"sessionId":"fixture","tmux":{"pane":"%1"}}).to_string();
        fs::write(root.join("sessions/42.json"), &record)?;
        let path = root.join("fixture.jsonl");
        fs::write(
            &path,
            format!(
                "{}\n",
                serde_json::json!({"type":"assistant","uuid":"reply","sessionId":"fixture","message":{"content":"synthetic"}})
            ),
        )?;
        let mut budget = ReadBudget::new(record.len() + 7, Duration::from_millis(10));
        assert!(claude::session::pid_session_with_budget(&root, 42, "%1", &mut budget).is_some());
        assert_eq!(budget.remaining(), 7);
        let mut reader = claude::transcript::Reader::new("fixture");
        let batch = reader.read_with_budget(&path, &mut budget);
        assert!(batch.continuation);
        assert_eq!(budget.remaining(), 0);
        assert_eq!(reader.offset, 0);
        assert!(batch.events.is_empty());
        let mut budget = ReadBudget::new(1024, Duration::ZERO);
        let mut reader = codex::transcript::Reader::new("fixture");
        let batch = reader.read_with_budget(&path, &mut budget);
        assert_eq!(batch.bytes_read, 0);
        assert!(batch.pending);
        assert_eq!(budget.remaining(), 1024);
        Ok(())
    })();
    fs::remove_dir_all(root)?;
    result
}

type Poll = Box<dyn FnMut(&std::path::Path) -> (bool, bool, usize, Vec<String>)>;

fn measured(adapter: ReadAdapter) -> Poll {
    let limit = 1024 * 1024;
    let texts = |events: Vec<TranscriptEvent>| events.into_iter().map(|event| event.text).collect();
    match adapter {
        ReadAdapter::Codex => {
            let mut reader = codex::transcript::Reader::new("fixture");
            Box::new(move |path| {
                let mut budget = ReadBudget::new(limit, Duration::from_millis(10));
                let batch = reader.read_with_budget(path, &mut budget);
                let read = limit - budget.remaining();
                (batch.pending, batch.reset, read, texts(batch.events))
            })
        }
        _ => {
            let mut reader = claude::transcript::Reader::new("fixture");
            Box::new(move |path| {
                let mut budget = ReadBudget::new(limit, Duration::from_millis(10));
                let batch = reader.read_with_budget(path, &mut budget);
                let read = limit - budget.remaining();
                (batch.continuation, batch.reset, read, texts(batch.events))
            })
        }
    }
}

#[test]
fn appends_to_a_large_transcript_are_read_at_once_and_rewrites_are_still_found()
-> Result<(), Box<dyn std::error::Error>> {
    let clock = paused_clock()?;
    let _clock = clock.enter();
    use std::io::Write;
    let root = std::env::temp_dir().join(format!(
        "airship-large-read-{}",
        crate::operations::random_hex(8)?
    ));
    fs::create_dir(&root)?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
            let codex = matches!(adapter, ReadAdapter::Codex);
            let row = |id: usize, text: &str| {
                if codex {
                    json!({"type":"response_item","payload":{"type":"message","id":format!("m{id}"),"role":"assistant","content":[{"type":"output_text","text":text}]}})
                } else {
                    json!({"type":"assistant","uuid":format!("m{id}"),"sessionId":"fixture","message":{"content":text}})
                }
            };
            let (start, end) = if codex {
                let event = |kind: &str| json!({"type":"event_msg","payload":{"type":kind}});
                (event("task_started"), event("task_complete"))
            } else {
                let mut end = row(9999, "finished");
                end["message"]["stop_reason"] = json!("end_turn");
                (row(9998, "started"), end)
            };
            let path = root.join(format!("codex-{codex}.jsonl"));
            let mut file = fs::File::options().create(true).append(true).open(&path)?;
            if codex {
                writeln!(
                    file,
                    "{}",
                    json!({"type":"session_meta","payload":{"id":"fixture"}})
                )?;
            }
            writeln!(file, "{}", row(0, "original"))?;
            for id in 1..512 {
                writeln!(file, "{}", row(id, &"p".repeat(8192)))?;
            }
            writeln!(file, "{start}")?;
            let mut poll = measured(adapter);
            assert!((0..4096).any(|_| !poll(&path).0), "initial read");
            let mut total = 0;
            for id in 1000..1064 {
                let text = format!("append {id}");
                writeln!(file, "{}", row(id, &text))?;
                let (pending, reset, read, events) = poll(&path);
                total += read;
                assert!(!pending && !reset, "append {id} left the read incomplete");
                assert_eq!(events, [text]);
            }
            assert!(total < 64 * 16 * 1024, "read {total} bytes for 64 appends");

            let rewritten = fs::read_to_string(&path)?.replace("original", "modified");
            fs::write(&path, rewritten)?;
            writeln!(file, "{end}")?;
            let mut found = false;
            for _ in 0..4096 {
                let (pending, reset, _, _) = poll(&path);
                found |= reset;
                if !pending {
                    break;
                }
            }
            assert!(
                found,
                "a finished turn was trusted before its rewrite was found"
            );

            writeln!(file, "{start}")?;
            assert!((0..4096).any(|_| !poll(&path).0), "second turn");
            file.set_len(4096)?;
            assert!(poll(&path).1, "truncation");
        }
        Ok(())
    })();
    fs::remove_dir_all(root)?;
    result
}
