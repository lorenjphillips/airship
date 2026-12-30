use super::*;

#[test]
fn unchanged_header_and_length_do_not_hide_rewritten_history() -> Result<()> {
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        let fixture = Fixture::new()?;
        let read = |window| adapter.read_transcript(&fixture.path(), SESSION, window);
        let message = |index, text: &str| match adapter {
            ReadAdapter::Codex => {
                json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}})
            }
            _ => user(index, text),
        };
        let header = match adapter {
            ReadAdapter::Codex => json!({"type":"session_meta","payload":{"id":SESSION}}),
            _ => json!({"type":"system","subtype":"init","sessionId":SESSION}),
        };
        fixture.append(&[header.clone(), message(1, "old")])?;
        let original = read(Window::Tail(20))?;
        let cursor = original.cursor.as_deref().ok_or(Error::NotFound)?;
        assert_eq!(
            original.events.last().ok_or(Error::NotFound)?["text"],
            "old"
        );
        std::fs::write(fixture.path(), b"")?;
        fixture.append(&[header, message(1, "new")])?;
        let latest = read(Window::Tail(20))?;
        assert_eq!(original.source.inode, latest.source.inode);
        assert_eq!(original.source.offset, latest.source.offset);
        for window in [Window::After(cursor, 20), Window::Follow(cursor, 20)] {
            let replacement = read(window)?;
            assert!(replacement.reset);
            assert_eq!(replacement.events, latest.events);
            assert_eq!(
                replacement.events.last().ok_or(Error::NotFound)?["text"],
                "new"
            );
            assert_eq!(replacement.cursor, latest.cursor);
        }
        fixture.append(&[message(2, "next")])?;
        let stale = read(Window::Follow(cursor, 20))?;
        assert!(stale.reset);
        assert_eq!(stale.events, read(Window::Tail(20))?.events);
        let current = latest.cursor.as_deref().ok_or(Error::NotFound)?;
        let delta = read(Window::Follow(current, 20))?;
        assert!(!delta.reset);
        assert_eq!(texts(&delta.page()), ["next"]);
    }
    Ok(())
}

#[test]
fn follow_checks_earlier_emissions_even_after_a_large_append() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.append(&[user(0, "header"), user(1, "old")])?;
    let initial = fixture.read(Window::Tail(1))?;
    let first = initial.cursor.as_deref().ok_or(Error::NotFound)?;
    let suffix = user(2, &"a".repeat(128 * 1024));
    fixture.append(std::slice::from_ref(&suffix))?;
    let appended = fixture.read(Window::Follow(first, 2))?;
    assert!(!appended.reset);
    assert_eq!(appended.events.len(), 1);
    let cursor = appended.cursor.as_deref().ok_or(Error::NotFound)?;
    let idle = fixture.read(Window::Follow(cursor, 2))?;
    assert!(!idle.reset && idle.events.is_empty());
    std::fs::write(fixture.path(), b"")?;
    fixture.append(&[user(0, "header"), user(1, "new"), suffix])?;
    let fresh = fixture.read(Window::Follow(cursor, 2))?;
    assert!(fresh.reset);
    assert_eq!(fresh.events[0]["text"], "new");
    assert!(fresh.before.is_some());
    Ok(())
}

#[test]
fn rewrite_and_growth_after_validation_retry_with_current_events() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.append(&[user(0, "header")])?;
    let initial = fixture.read(Window::Tail(10))?;
    let token = initial.cursor.as_deref().ok_or(Error::NotFound)?;
    fixture.append(&[user(1, "old")])?;
    let path = fixture.path();
    let replacement = [user(0, "header"), user(1, "new"), user(2, "extra")]
        .map(|record| format!("{record}\n"))
        .concat();
    let mut attempts = 0;
    let snapshot = read(
        ReadAdapter::Claude,
        &path,
        SESSION,
        Window::Follow(token, 10),
        |_| {
            attempts += 1;
            if attempts == 1 {
                assert!(std::fs::write(&path, &replacement).is_ok());
            }
            (ReadAdapter::Claude.index_parser(SESSION, Vec::new()), None)
        },
    )?;
    assert_eq!(attempts, 2);
    assert!(!snapshot.reset);
    let current = snapshot.cursor.as_deref().ok_or(Error::NotFound)?;
    let idle = fixture.read(Window::Follow(current, 10))?;
    assert!(!idle.reset && idle.events.is_empty());
    assert_eq!(texts(&snapshot.page()), ["new", "extra"]);
    Ok(())
}

#[test]
fn a_transcript_that_grows_during_every_read_still_yields_a_followable_page() -> Result<()> {
    for delta in [None, Some(false), Some(true)] {
        let fixture = Fixture::new()?;
        fixture.append(&[user(0, "header"), user(1, "old")])?;
        let initial = fixture.read(Window::Tail(10))?;
        let token = initial.cursor.as_deref().ok_or(Error::NotFound)?;
        fixture.append(&[user(2, "next")])?;
        let window = match delta {
            None => Window::Tail(100),
            Some(false) => Window::After(token, 100),
            Some(true) => Window::Follow(token, 100),
        };
        let mut next = 3;
        let snapshot = read(
            ReadAdapter::Claude,
            &fixture.path(),
            SESSION,
            window,
            |_| {
                let record = user(next, &format!("grown-{next}"));
                assert!(fixture.append(&[record]).is_ok());
                next += 1;
                (ReadAdapter::Claude.index_parser(SESSION, Vec::new()), None)
            },
        )?;
        assert!(!snapshot.reset);
        let cursor = snapshot.cursor.clone().ok_or(Error::NotFound)?;
        fixture.append(&[user(99, "later")])?;
        let rest = fixture.read(Window::Follow(&cursor, 100))?;
        assert!(!rest.reset);
        let mut seen = texts(&snapshot.page());
        seen.extend(texts(&rest.page()));
        let expected = ["header", "old", "next", "grown-3", "grown-4", "later"];
        assert_eq!(seen, expected[if delta.is_some() { 2 } else { 0 }..]);
    }
    Ok(())
}

#[test]
fn growth_never_hides_history_rewritten_during_the_read() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.append(&[user(0, "header"), user(1, "old")])?;
    let initial = fixture.read(Window::Tail(10))?;
    let token = initial.cursor.as_deref().ok_or(Error::NotFound)?;
    fixture.append(&[user(2, "next")])?;
    let mut attempts = 0;
    let result = read(
        ReadAdapter::Claude,
        &fixture.path(),
        SESSION,
        Window::Follow(token, 10),
        |_| {
            attempts += 1;
            if attempts == 2 {
                let text = std::fs::read_to_string(fixture.path()).unwrap_or_default();
                assert!(std::fs::write(fixture.path(), text.replace("old", "new")).is_ok());
            }
            assert!(fixture.append(&[user(2 + attempts, "grown")]).is_ok());
            (ReadAdapter::Claude.index_parser(SESSION, Vec::new()), None)
        },
    );
    assert_eq!(attempts, 2);
    assert!(matches!(result, Err(Error::RevisionChanged)));
    let current = fixture.read(Window::Follow(token, 10))?;
    assert!(current.reset);
    assert_eq!(
        texts(&current.page()),
        ["header", "new", "next", "grown", "grown"]
    );
    Ok(())
}

#[test]
fn scanned_bytes_are_compared_with_the_file_after_parsing() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.append(&[user(0, "header"), user(1, "old")])?;
    let file = File::open(fixture.path())?;
    let parse = || {
        let range = Range {
            start: 0,
            emit: 0,
            limit: u64::MAX,
            stop: u64::MAX,
            only: None,
            batch: None,
            verify: true,
        };
        let parser = ReadAdapter::Claude.index_parser(SESSION, Vec::new());
        scan(&file, SESSION, range, (parser, None))
    };
    let intact = |scan: Scan| {
        let digest = cursor::fingerprint(scan.seen.ok_or(Error::NotFound)?);
        cursor::unchanged(&file, scan.start, scan.end, &digest)
    };
    let before = parse()?;
    fixture.append(&[user(2, "next")])?;
    assert!(intact(before)?);
    let before = parse()?;
    let text = std::fs::read_to_string(fixture.path())?;
    std::fs::write(fixture.path(), text.replace("old", "new"))?;
    assert!(!intact(before)?);
    Ok(())
}

#[test]
fn idle_partial_record_skips_history_reads_until_completion() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.append(&[user(0, &"x".repeat(128 * 1024))])?;
    let mut writer = std::fs::OpenOptions::new()
        .append(true)
        .open(fixture.path())?;
    serde_json::to_writer(&mut writer, &user(1, "next"))?;
    let snapshot = read_once(
        ReadAdapter::Claude,
        &fixture.path(),
        SESSION,
        Window::Tail(10),
        &mut |_| (ReadAdapter::Claude.index_parser(SESSION, Vec::new()), None),
        SystemTime::now() + Duration::from_secs(3),
        false,
    )?;
    let mut file = File::open(fixture.path())?;
    let metadata = file.metadata()?;
    let token = snapshot.cursor.ok_or(Error::NotFound)?;
    let validated =
        cursor::validate(&file, &metadata, &snapshot.scope, &token)?.ok_or(Error::NotFound)?;
    assert_eq!(validated.end, snapshot.source.offset);
    assert!(validated.end < metadata.len());
    assert_eq!(file.stream_position()?, 0);
    let idle = fixture.read(Window::Follow(&token, 10))?;
    assert_eq!(idle.cursor.as_deref(), Some(token.as_str()));
    assert!(!idle.reset && idle.events.is_empty());
    writer.write_all(b"\n")?;
    let next = fixture.read(Window::Follow(&token, 10))?;
    assert!(!next.reset);
    assert_eq!(texts(&next.page()), ["next"]);
    Ok(())
}

pub(super) fn tool_records(adapter: ReadAdapter, messages: &[String]) -> (Vec<Value>, Value) {
    if matches!(adapter, ReadAdapter::Codex) {
        let mut records = vec![
            json!({"type":"session_meta","payload":{"id":SESSION}}),
            json!({"type":"response_item","payload":{"type":"function_call","call_id":"a","name":"shell","arguments":"{}"}}),
        ];
        records.extend(messages.iter().map(|text| json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}})));
        (
            records,
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"a","output":"done"}}),
        )
    } else {
        let mut records = vec![
            json!({"type":"system","subtype":"init","sessionId":SESSION}),
            call("a"),
        ];
        records.extend(messages.iter().enumerate().map(|(i, text)| user(i, text)));
        (records, result("a"))
    }
}

#[test]
fn completion_before_tail_is_an_update_and_pages_at_the_call() -> Result<()> {
    let messages = (1..=20).map(|i| format!("row {i}")).collect::<Vec<_>>();
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        let fixture = Fixture::new()?;
        let read = |window| adapter.read_transcript(&fixture.path(), SESSION, window);
        let (records, output) = tool_records(adapter, &messages);
        fixture.append(&records)?;
        let tail = read(Window::Tail(20))?;
        assert_eq!(tail.events.len(), 20);
        let cursor = tail.cursor.as_deref().ok_or(Error::NotFound)?;
        let before = tail.before.as_deref().ok_or(Error::NotFound)?;
        fixture.append(&[output])?;
        let mut older = read(Window::Before(before, 20))?.events;
        let call = older.last().ok_or(Error::NotFound)?;
        assert_eq!(call["tool"]["result"]["text"], "done");
        assert!(call.get("update_only").is_none());
        for window in [Window::After(cursor, 20), Window::Follow(cursor, 20)] {
            let delta = read(window)?;
            assert!(!delta.reset);
            assert_eq!(delta.events.len(), 1);
            assert_eq!(delta.events[0]["id"], call["id"]);
            assert_eq!(delta.events[0]["update_only"], true);
        }
        older.extend(tail.events);
        assert_eq!(older, read(Window::Tail(40))?.events);
    }
    Ok(())
}

#[test]
fn lost_pending_context_resets_once_to_a_completed_tail() -> Result<()> {
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        let fixture = Fixture::new()?;
        let read = |window| adapter.read_transcript(&fixture.path(), SESSION, window);
        let (records, output) = tool_records(adapter, &["x".repeat(PENDING as usize)]);
        fixture.append(&records)?;
        let tail = read(Window::Tail(20))?.page();
        let call = tail["events"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["kind"] == "tool"))
            .ok_or(Error::NotFound)?;
        assert_eq!(call["tool"]["status"], "running");
        let cursor = tail["cursor"].as_str().ok_or(Error::NotFound)?;
        fixture.append(&[output])?;
        let fresh = read(Window::Tail(20))?.page();
        for window in [Window::After(cursor, 20), Window::Follow(cursor, 20)] {
            let delta = read(window)?.page();
            assert_eq!(delta["reset"], true);
            assert_eq!(delta["events"], fresh["events"]);
            let completed = delta["events"]
                .as_array()
                .and_then(|rows| rows.iter().find(|row| row["id"] == call["id"]))
                .ok_or(Error::NotFound)?;
            assert_eq!(completed["tool"]["status"], "ok");
            assert_eq!(completed["tool"]["result"]["text"], "done");
            let next = delta["cursor"].as_str().ok_or(Error::NotFound)?;
            let idle =
                adapter.read_transcript(&fixture.path(), SESSION, Window::Follow(next, 20))?;
            assert!(!idle.reset && idle.events.is_empty());
        }
    }
    Ok(())
}

#[test]
fn rebuilding_pending_calls_ignores_old_unmatched_results() -> Result<()> {
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        let fixture = Fixture::new()?;
        let read = |window| adapter.read_transcript(&fixture.path(), SESSION, window);
        let (mut records, output) = tool_records(adapter, &[]);
        let mut unknown = output.clone();
        if matches!(adapter, ReadAdapter::Codex) {
            unknown["payload"]["call_id"] = json!("older");
        } else {
            unknown["message"]["content"][0]["tool_use_id"] = json!("older");
        }
        records.push(unknown);
        fixture.append(&records)?;
        let tail = read(Window::Tail(20))?;
        let cursor = tail.cursor.as_deref().ok_or(Error::NotFound)?;
        fixture.append(&[output])?;
        let delta = read(Window::Follow(cursor, 20))?;
        assert!(!delta.reset);
        assert_eq!(delta.events.len(), 1);
        assert_eq!(delta.events[0]["update_only"], true);
        assert_eq!(delta.events[0]["tool"]["status"], "ok");
    }
    Ok(())
}

fn script_records(fixture: &Fixture) -> Result<(Snapshot, Value, Value)> {
    let (mut records, output) = tool_records(ReadAdapter::Codex, &["later".into()]);
    records[1]["payload"]["name"] = json!("exec");
    records[1]["payload"]["arguments"] = json!({"input":"echo 1"});
    fixture.append(&records)?;
    let tail = ReadAdapter::Codex.read_transcript(&fixture.path(), SESSION, Window::Tail(1))?;
    assert_eq!(tail.events[0]["text"], "later");
    let item = json!({"type":"event_msg","payload":{"type":"item_completed","item":{
        "type":"CommandExecution","id":"command","command":"echo 1","aggregated_output":"1"
    }}});
    Ok((tail, output, item))
}

#[test]
fn script_completions_preserve_update_only_in_either_order() -> Result<()> {
    for output_first in [true, false] {
        let fixture = Fixture::new()?;
        let (tail, output, item) = script_records(&fixture)?;
        let cursor = tail.cursor.as_deref().ok_or(Error::NotFound)?;
        let mut records = [output, item];
        if !output_first {
            records.reverse();
        }
        fixture.append(&records)?;
        for window in [Window::After(cursor, 10), Window::Follow(cursor, 10)] {
            let delta = ReadAdapter::Codex.read_transcript(&fixture.path(), SESSION, window)?;
            assert!(!delta.reset);
            assert_eq!(delta.events.len(), 1);
            assert_eq!(delta.events[0]["tool"]["result"]["text"], "1");
            assert_eq!(delta.events[0]["update_only"], true);
        }
    }
    Ok(())
}

#[test]
fn script_output_after_item_in_separate_poll_does_not_reset() -> Result<()> {
    let fixture = Fixture::new()?;
    let (tail, output, item) = script_records(&fixture)?;
    let follow = |snapshot: &Snapshot| {
        let cursor = snapshot.cursor.as_deref().ok_or(Error::NotFound)?;
        ReadAdapter::Codex.read_transcript(&fixture.path(), SESSION, Window::Follow(cursor, 10))
    };
    fixture.append(&[item])?;
    let completed = follow(&tail)?;
    assert!(!completed.reset);
    assert_eq!(completed.events.len(), 1);
    assert_eq!(completed.events[0]["update_only"], true);
    fixture.append(&[output])?;
    let redundant = follow(&completed)?;
    assert!(!redundant.reset && redundant.events.is_empty());
    Ok(())
}
