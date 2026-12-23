use super::*;
use serde_json::json;
use std::{fs, os::unix::fs::MetadataExt};

fn paused<T>(
    test: impl FnOnce() -> Result<T, Box<dyn std::error::Error>>,
) -> Result<T, Box<dyn std::error::Error>> {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()?
        .block_on(async { test() })
}

fn check(
    adapter: ReadAdapter,
    ended: bool,
    recent: bool,
    frame: &str,
    tail: &str,
) -> Result<ReadTurn, Box<dyn std::error::Error>> {
    check_state(adapter, ended, recent, frame, tail, "working", 101)
}

fn check_state(
    adapter: ReadAdapter,
    ended: bool,
    recent: bool,
    frame: &str,
    tail: &str,
    hook: &str,
    updated: i64,
) -> Result<ReadTurn, Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "airship-turn-{}",
        crate::operations::random_hex(8)?
    ));
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let result = paused(|| {
        let session = "12345678-1234-4234-8234-123456789abc";
        fs::create_dir(root.join("sessions"))?;
        let path = root.join("sessions").join(match adapter {
            ReadAdapter::Antigravity => unreachable!(),
            ReadAdapter::Claude => format!("{session}.jsonl"),
            ReadAdapter::Codex => format!("rollout-{session}.jsonl"),
        });
        let records = match adapter {
            ReadAdapter::Antigravity => unreachable!(),
            ReadAdapter::Claude => vec![
                json!({"type":"user","uuid":"input","sessionId":session,"timestamp":101,"message":{"content":"native input"}}),
                json!({"type":"assistant","uuid":"reply","sessionId":session,"timestamp":102,"message":{"content":[{"type":"text","text":"native reply"}],"stop_reason":if ended {json!("end_turn")} else {Value::Null}}}),
            ],
            ReadAdapter::Codex => {
                let mut rows = vec![
                    json!({"type":"session_meta","payload":{"id":session,"cwd":root,"source":"cli"}}),
                    json!({"type":"event_msg","timestamp":101,"payload":{"type":"task_started"}}),
                    json!({"type":"response_item","timestamp":101,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"native input"}]}}),
                    json!({"type":"response_item","timestamp":102,"payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"native reply"}]}}),
                ];
                if ended {
                    rows.push(json!({"type":"event_msg","timestamp":102,"payload":{"type":"task_complete"}}));
                }
                rows
            }
        };
        let body: String = records.iter().map(|row| format!("{row}\n")).collect();
        fs::write(&path, format!("{body}{tail}"))?;
        let process = crate::host::process::ProcessIdentity {
            pid: 900001,
            uid: 501,
            boot_id: "fixture".into(),
            start: crate::host::process::NativeStartIdentity::LinuxTicks(42),
        };
        let metadata = fs::metadata(&path)?;
        let opened = [OpenFile {
            process: process.clone(),
            path: path.clone(),
            device: metadata.dev(),
            inode: metadata.ino(),
        }];
        let state = json!({"state":hook,"updated":updated,"session_id":session,"transcript":path});
        let input = ReadInput {
            config: &root,
            cwd: &root,
            launch: "fixture",
            pane: "%1",
            pane_pid: 900001,
            processes: &[process],
            opened: &opened,
            expected_session: Some(session),
            frame,
            running: true,
            recent,
            now: 150,
            state: &state,
        };
        let mut reader = adapter.reader(Some(session));
        let turn = reader.poll(&input);
        if turn.complete {
            reader.events_saved();
            let saved = reader.poll(&input);
            assert!(saved.complete && saved.events.is_empty());
            assert_eq!(saved.retained, turn.retained);
            reader.events_lost();
            assert_eq!(reader.poll(&input).events, turn.events);
        }
        if adapter.ready(&turn.observation, &state) && turn.complete {
            let state = json!({"state":"working","complete":true,"observation":turn.observation});
            assert!(adapter.move_ready(&ReadInput {
                state: &state,
                ..input
            })?);
        }
        Ok::<_, Box<dyn std::error::Error>>(turn)
    });
    fs::remove_dir_all(root)?;
    result
}

fn frame(adapter: ReadAdapter) -> &'static str {
    match adapter {
        ReadAdapter::Antigravity => unreachable!(),
        ReadAdapter::Claude => {
            "● native reply\n✻ Churned for 4s · done 2:45 PM\n❯ \u{1b}[7mT\u{1b}[0;2mry a synthetic prompt\n\u{1b}[0m────────\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"
        }
        ReadAdapter::Codex => {
            "• native reply\n› \u{1b}[2mAsk Codex to do anything\u{1b}[0m\n  ? for shortcuts"
        }
    }
}

#[test]
fn missing_turn_end_converges_after_quiet_complete_source() -> Result<(), Box<dyn std::error::Error>>
{
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        let turn = check(adapter, false, false, frame(adapter), "")?;
        assert!(turn.complete, "{:?}", turn.diagnostic);
        assert_eq!(turn.observation.activity, "idle");
        assert_eq!(turn.observation.turn_active, Some(false));
        assert!(adapter.ready(&turn.observation, &json!({})));
    }
    Ok(())
}

#[test]
fn quiet_reply_waits_for_its_prefix_and_finds_a_rewrite() -> Result<(), Box<dyn std::error::Error>>
{
    use std::io::Write;
    let budget = || ReadBudget::new(1024 * 1024, std::time::Duration::from_secs(10));
    let adapter = ReadAdapter::Claude;
    let session = "12345678-1234-4234-8234-123456789abc";
    let root = std::env::temp_dir().join(format!(
        "airship-quiet-{}",
        crate::operations::random_hex(8)?
    ));
    fs::create_dir(&root)?;
    let result = paused(|| {
        for (hook, updated, rewritten) in [
            ("working", 101, false),
            ("working", 101, true),
            ("idle", 149, false),
            ("idle", 149, true),
        ] {
            let path = root.join(format!("{session}.jsonl"));
            let row = |kind: &str, id: usize, text: &str| {
                let message = json!({"content":[{"type":"text","text":text}]});
                format!(
                    "{}\n",
                    json!({"type":kind,"uuid":format!("m{id}"),"sessionId":session,"timestamp":101,"message":message})
                )
            };
            let mut body = row("user", 0, "original");
            for id in 1..96 {
                body.push_str(&row("assistant", id, &"p".repeat(8192)));
            }
            fs::write(&path, &body)?;
            let processes = [crate::host::process::ProcessIdentity {
                pid: 900001,
                uid: 501,
                boot_id: "fixture".into(),
                start: crate::host::process::NativeStartIdentity::LinuxTicks(42),
            }];
            let state =
                json!({"state":hook,"updated":updated,"session_id":session,"transcript":path});
            let mut input = ReadInput {
                config: &root,
                cwd: &root,
                launch: "fixture",
                pane: "%1",
                pane_pid: 900001,
                processes: &processes,
                opened: &[],
                expected_session: Some(session),
                frame: frame(adapter),
                running: true,
                recent: true,
                now: 150,
                state: &state,
            };
            let mut reader = adapter.reader(Some(session));
            let caught_up =
                (0..64).any(|_| reader.poll_with_budget(&input, &mut budget()).complete);
            assert!(caught_up, "initial read");
            reader.events_saved();
            if rewritten {
                fs::write(&path, body.replace("original", "modified"))?;
            }
            let mut file = fs::File::options().append(true).open(&path)?;
            file.write_all(row("user", 96, "[Request interrupted by user]").as_bytes())?;
            if hook == "working" {
                let turn = reader.poll_with_budget(&input, &mut budget());
                assert!(turn.complete && !turn.continuation, "a live turn was held");
                assert_eq!(turn.observation.activity, "working");
                assert_eq!(turn.events.len(), 1, "saved events were sent again");
                assert_eq!(turn.retained.map(|ids| ids.len()), Some(97));
                input.recent = false;
            }
            let (mut waited, mut found, mut idle) = (0, false, false);
            for _ in 0..64 {
                let position = reader.read_position();
                let turn = reader.poll_with_budget(&input, &mut budget());
                found |= turn.reset;
                idle = turn.observation.activity == "idle" && (turn.complete || hook == "working");
                if idle {
                    assert!(turn.complete && !turn.continuation);
                    let sent = if rewritten { 97 } else { 1 };
                    assert_eq!(turn.events.len(), sent);
                    break;
                }
                if !turn.reset {
                    assert!(
                        turn.continuation && !turn.complete,
                        "no follow-up requested"
                    );
                    assert!(reader.read_position() > position, "the check stopped");
                    waited += 1;
                }
            }
            assert!(idle, "an interrupted turn never became idle");
            assert!(waited > 0, "idle was reported before the check finished");
            assert_eq!(found, rewritten);
        }
        Ok(())
    });
    fs::remove_dir_all(root)?;
    result
}

#[test]
fn native_turn_end_reconciles_working_without_hook() -> Result<(), Box<dyn std::error::Error>> {
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        let turn = check(adapter, true, true, frame(adapter), "")?;
        assert!(turn.complete);
        assert_eq!(turn.observation.activity, "idle");
        assert_eq!(turn.observation.turn_active, Some(false));
    }
    Ok(())
}

#[test]
fn reconciliation_keeps_live_turn_and_source_barriers() -> Result<(), Box<dyn std::error::Error>> {
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        for marker in ["Working (esc to interrupt)", "Compacting conversation…"] {
            let frame = format!("{marker}\n{}", frame(adapter));
            let turn = check(adapter, false, false, &frame, "")?;
            assert_eq!(turn.observation.activity, "working", "{marker}");
        }
        let turn = check(adapter, false, true, frame(adapter), "")?;
        assert_eq!(turn.observation.activity, "working");
        let turn = check(adapter, false, false, frame(adapter), "{\"unfinished\":")?;
        assert!(!turn.complete);
        assert!(!adapter.ready(&turn.observation, &json!({})));
    }
    Ok(())
}

#[test]
fn completed_old_turn_cannot_clear_new_input_or_compaction()
-> Result<(), Box<dyn std::error::Error>> {
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        let tail = match adapter {
            ReadAdapter::Antigravity => unreachable!(),
            ReadAdapter::Claude => {
                json!({"type":"user","sessionId":"12345678-1234-4234-8234-123456789abc","uuid":"next","message":{"content":"next input"}})
            }
            ReadAdapter::Codex => {
                json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"next input"}]}})
            }
        };
        let prefix = if matches!(adapter, ReadAdapter::Codex) {
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n"
        } else {
            ""
        };
        let turn = check(
            adapter,
            true,
            false,
            frame(adapter),
            &format!("{prefix}{tail}\n"),
        )?;
        assert!(!adapter.ready(&turn.observation, &json!({})));
        let marker = if matches!(adapter, ReadAdapter::Claude) {
            "❯"
        } else {
            "›"
        };
        let draft = frame(adapter).replace(&format!("{marker} "), &format!("{marker} unsent "));
        let turn = check(adapter, false, false, &draft, "")?;
        assert!(!adapter.ready(&turn.observation, &json!({})));
    }
    for (hook, updated) in [("compacting", 101), ("ended", 101), ("working", 149)] {
        let turn = check_state(
            ReadAdapter::Claude,
            true,
            false,
            frame(ReadAdapter::Claude),
            "",
            hook,
            updated,
        )?;
        assert!(!ReadAdapter::Claude.ready(&turn.observation, &json!({})));
    }
    Ok(())
}

#[test]
fn compaction_leaves_a_finished_turn_ready_and_an_open_turn_working()
-> Result<(), Box<dyn std::error::Error>> {
    let adapter = ReadAdapter::Claude;
    let session = "12345678-1234-4234-8234-123456789abc";
    let tail = [
        json!({"type":"system","subtype":"compact_boundary","sessionId":session,"timestamp":149}),
        json!({"type":"user","isCompactSummary":true,"sessionId":session,"timestamp":149,"message":{"content":"summary"}}),
    ]
    .map(|row| format!("{row}\n"))
    .concat();
    for (ended, hook, updated, activity) in [
        (true, "compacting", 148, "idle"),
        (true, "compacting", 150, "working"),
        (true, "working", 148, "working"),
        (true, "working", 101, "idle"),
        (false, "compacting", 148, "working"),
    ] {
        let turn = check_state(adapter, ended, true, frame(adapter), &tail, hook, updated)?;
        assert!(turn.complete, "{:?}", turn.diagnostic);
        assert_eq!(turn.observation.activity, activity, "{ended} {hook}");
    }
    Ok(())
}

#[test]
fn claude_status_time_is_reported_in_seconds() {
    assert_eq!(
        claude::usage::epoch_seconds(&json!(1_794_811_955_996_u64)),
        Some(1_794_811_955)
    );
    assert_eq!(
        claude::usage::epoch_seconds(&json!(1_794_811_955)),
        Some(1_794_811_955)
    );
    assert_eq!(claude::usage::epoch_seconds(&json!(null)), None);
}
