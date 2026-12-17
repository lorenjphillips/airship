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
fn rewrite_and_growth_during_scan_retry_with_current_events() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.append(&[user(0, "header")])?;
    let initial = fixture.read(Window::Tail(10))?;
    let token = initial.cursor.as_deref().ok_or(Error::NotFound)?;
    fixture.append(&[user(1, "old")])?;
    let path = fixture.path();
    let replacement = [user(0, "header"), user(1, "new"), user(2, "extra")]
        .map(|record| format!("{record}\n"))
        .concat();
    let snapshot = read(&path, SESSION, Window::Follow(token, 10), |_| {
        let mut parser = ReadAdapter::Claude.index_parser(SESSION, Vec::new());
        let path = path.clone();
        let replacement = replacement.clone();
        Box::new(move |record, offset| {
            let events = parser.feed(record, offset).0;
            if record == &user(1, "old") {
                assert!(std::fs::write(&path, &replacement).is_ok());
            }
            Ok(events)
        })
    })?;
    assert!(!snapshot.reset);
    let current = snapshot.cursor.as_deref().ok_or(Error::NotFound)?;
    let idle = fixture.read(Window::Follow(current, 10))?;
    assert!(!idle.reset && idle.events.is_empty());
    assert_eq!(texts(&snapshot.page()), ["new", "extra"]);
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
        &fixture.path(),
        SESSION,
        Window::Tail(10),
        &mut |_| {
            let mut parser = ReadAdapter::Claude.index_parser(SESSION, Vec::new());
            Box::new(move |record, offset| Ok(parser.feed(record, offset).0))
        },
        SystemTime::now() + Duration::from_secs(3),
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
