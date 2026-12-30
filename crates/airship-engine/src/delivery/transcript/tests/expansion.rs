use super::*;

thread_local! {
    static SCAN_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub struct Measured<'a>(pub &'a File);
impl Read for Measured<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(bytes)?;
        SCAN_READS.with(|reads| reads.set(reads.get() + n as u64));
        Ok(n)
    }
}
impl Seek for Measured<'_> {
    fn seek(&mut self, from: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(from)
    }
}

#[test]
fn oversized_records_and_large_histories_are_read_from_the_tail() -> Result<()> {
    let fixture = Fixture::new()?;
    let filler = "x".repeat(64 * 1024);
    let records: Vec<_> = (0..40).map(|index| user(index, &filler)).collect();
    fixture.append(&records)?;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(fixture.path())?;
    file.write_all(b"{\"type\":\"user\",\"padding\":\"")?;
    let block = vec![b'y'; 1024 * 1024];
    for _ in 0..17 {
        file.write_all(&block)?;
    }
    file.write_all(b"\"}\n")?;
    drop(file);
    fixture.append(&[user(41, &"é".repeat(9000)), user(42, "latest")])?;
    let snapshot = fixture.read(Window::Tail(3))?;
    let last = snapshot.events[1]["id"]
        .as_str()
        .ok_or(Error::NotFound)?
        .to_owned();
    let page = snapshot.page();
    assert_eq!(page["events"].as_array().map(Vec::len), Some(3));
    assert_eq!(page["events"][2]["text"], "latest");
    assert_eq!(
        page["events"][1]["text"].as_str().map(str::len),
        Some(16384)
    );
    assert_eq!(page["events"][1]["truncated"], true);
    assert!(page["before"].is_string());
    let full = fixture.read(Window::Full(&last))?.page();
    assert_eq!(
        full["events"][0]["text"].as_str().map(str::len),
        Some(18000)
    );
    let older = fixture.read(Window::Before(
        page["before"].as_str().ok_or(Error::NotFound)?,
        100,
    ))?;
    let id = older.events[0]["id"].as_str().ok_or(Error::NotFound)?;
    SCAN_READS.set(0);
    let earliest = fixture.read(Window::Full(id))?;
    assert_eq!(earliest.events, older.events[..1]);
    assert!(SCAN_READS.get() <= 128 * 1024);
    Ok(())
}

fn pad(fixture: &Fixture) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(fixture.path())?;
    file.seek(SeekFrom::Start(10 * FIRST - 1))?;
    file.write_all(b"\n")?;
    Ok(())
}

#[test]
fn expansion_requires_a_complete_header_and_positive_ownership() -> Result<()> {
    let fixture = Fixture::new()?;
    let row = json!({"type":"user","uuid":"u","message":{"content":"untagged"}});
    let mut header = json!({"padding":"x".repeat(8192),"sessionId":SESSION});
    fixture.append(&[header.clone(), row.clone()])?;
    let page = fixture.read(Window::Tail(1))?;
    let id = page.events[0]["id"].as_str().ok_or(Error::NotFound)?;
    let expand = || fixture.read(Window::Full(id));
    assert_eq!(expand()?.events, page.events);
    let mut oversized = File::create(fixture.path())?;
    write!(oversized, "{header}")?;
    oversized.write_all(&vec![b' '; LINE as usize])?;
    writeln!(oversized, "\n{row}")?;
    assert!(matches!(
        expand(),
        Err(Error::DeliveryCode("invalid_value"))
    ));
    header["sessionId"] = json!("foreign");
    for line in [header.to_string(), "{".into(), "{}".into()] {
        std::fs::write(fixture.path(), format!("{line}\n{row}\n"))?;
        assert!(matches!(
            expand(),
            Err(Error::DeliveryCode("invalid_value"))
        ));
    }
    fixture.append(&[user(1, "tagged")])?;
    let tagged = fixture.read(Window::Tail(1))?;
    let id = tagged.events[0]["id"].as_str().ok_or(Error::NotFound)?;
    assert_eq!(fixture.read(Window::Full(id))?.events, tagged.events);
    Ok(())
}

#[test]
fn backward_pages_cannot_supply_missing_ownership_or_model_context() -> Result<()> {
    let header = json!({"type":"session_meta","payload":{"id":SESSION}});
    let boundary = json!({"type":"compacted","payload":{}});
    for foreign in [true, false] {
        let fixture = Fixture::new()?;
        let read = |window| ReadAdapter::Codex.read_transcript(&fixture.path(), SESSION, window);
        let context = if foreign {
            json!({"type":"session_meta","payload":{"id":"foreign"}})
        } else {
            json!({"type":"turn_context","payload":{"model":"known"}})
        };
        let role = if foreign { "user" } else { "assistant" };
        let row = json!({"type":"response_item","payload":{"id":"target","type":"message","role":role,"content":"reply"}});
        fixture.append(&[
            header.clone(),
            context,
            json!({"padding":"x".repeat(FIRST as usize)}),
            boundary.clone(),
            row.clone(),
            boundary.clone(),
        ])?;
        let page = read(Window::Tail(1))?;
        pad(&fixture)?;
        let older = read(Window::Before(
            page.before.as_deref().ok_or(Error::NotFound)?,
            1,
        ))?;
        let id = older.events[0]["id"].as_str().ok_or(Error::NotFound)?;
        let expand = || read(Window::Full(id));
        if foreign {
            assert!(matches!(
                expand(),
                Err(Error::DeliveryCode("invalid_value"))
            ));
            fixture.append(&[row])?;
            assert!(matches!(
                expand(),
                Err(Error::DeliveryCode("invalid_value"))
            ));
        } else {
            assert_eq!(expand()?.events[0]["model"], "known");
        }
    }
    Ok(())
}

#[test]
fn expansion_follows_script_output_past_the_backward_page() -> Result<()> {
    let fixture = Fixture::new()?;
    let (page, output, item) = cursors::script_records(&fixture)?;
    fixture.append(&[output, item])?;
    pad(&fixture)?;
    let read = |window| ReadAdapter::Codex.read_transcript(&fixture.path(), SESSION, window);
    let older = read(Window::Before(
        page.before.as_deref().ok_or(Error::NotFound)?,
        1,
    ))?;
    let id = older.events[0]["id"].as_str().ok_or(Error::NotFound)?;
    for _ in 0..2 {
        let full = read(Window::Full(id))?;
        assert_eq!(full.events[0]["tool"]["result"]["text"], "1");
        assert_eq!(full.events[0]["tool"]["call_id"], "command");
    }
    Ok(())
}

#[test]
fn script_output_awaiting_detail_requires_a_complete_scan() -> Result<()> {
    let fixture = Fixture::new()?;
    let (_, output, _) = cursors::script_records(&fixture)?;
    fixture.append(&[output])?;
    let read = |window| ReadAdapter::Codex.read_transcript(&fixture.path(), SESSION, window);
    let page = read(Window::Tail(10))?;
    let tool = page
        .events
        .iter()
        .find(|e| e["kind"] == "tool")
        .ok_or(Error::NotFound)?;
    let id = tool["id"].as_str().ok_or(Error::NotFound)?;
    pad(&fixture)?;
    for _ in 0..2 {
        SCAN_READS.set(0);
        assert_eq!(read(Window::Full(id))?.events[0], *tool);
        assert!(SCAN_READS.get() >= 10 * FIRST);
    }
    Ok(())
}

#[test]
fn expanding_a_pair_reads_the_call_through_the_result_and_checks_ownership() -> Result<()> {
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        let fixture = Fixture::new()?;
        let (mut records, output) = cursors::tool_records(adapter, &["middle".into()]);
        records.push(output);
        fixture.append(&records)?;
        let initial = adapter.read_transcript(&fixture.path(), SESSION, Window::Tail(10))?;
        let call = initial
            .events
            .iter()
            .find(|e| e["kind"] == "tool")
            .ok_or(Error::NotFound)?;
        let id = call["id"].as_str().ok_or(Error::NotFound)?;
        pad(&fixture)?;
        let full = || adapter.read_transcript(&fixture.path(), SESSION, Window::Full(id));
        SCAN_READS.set(0);
        let cold = full()?;
        assert_eq!(cold.events[0], *call);
        assert!(SCAN_READS.get() >= 18 * FIRST);
        SCAN_READS.set(0);
        let warm = full()?;
        assert_eq!(warm.events, cold.events);
        assert_eq!(warm.offsets, cold.offsets);
        assert!(SCAN_READS.get() <= 64 * 1024);
        let other = "12345678-1234-4234-8234-123456789def";
        let original = records[0].to_string();
        let mut writer = std::fs::OpenOptions::new()
            .write(true)
            .open(fixture.path())?;
        writer.write_all(original.replace(SESSION, other).as_bytes())?;
        if matches!(adapter, ReadAdapter::Claude) {
            for record in &mut records[1..] {
                record["sessionId"] = json!(other);
            }
            writer.write_all(b"\n")?;
            for record in &records[1..] {
                writeln!(writer, "{record}")?;
            }
        }
        assert!(matches!(full(), Err(Error::DeliveryCode("invalid_value"))));
    }
    Ok(())
}

#[test]
fn expansion_recovers_from_moved_offsets_rotation_and_mutation_during_replay() -> Result<()> {
    let fixture = Fixture::new()?;
    let write = |text, swap| -> Result<()> {
        let mut records = [user(0, "header"), user(1, text), user(2, "other")];
        if swap {
            records.swap(1, 2);
        }
        let mut writer = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(fixture.path())?;
        for record in records {
            writeln!(writer, "{record}")?;
        }
        Ok(())
    };
    write("first", false)?;
    let initial = fixture.read(Window::Tail(10))?;
    let id = initial.events[1]["id"].as_str().ok_or(Error::NotFound)?;
    pad(&fixture)?;
    let expand = || fixture.read(Window::Full(id));
    assert_eq!(texts(&expand()?.page()), ["first"]);
    write("moved", true)?;
    assert_eq!(texts(&expand()?.page()), ["moved"]);
    let mut rotated = false;
    let current = read(
        ReadAdapter::Claude,
        &fixture.path(),
        SESSION,
        Window::Full(id),
        |_| {
            if !rotated {
                assert!(std::fs::rename(fixture.path(), fixture.0.join("old.jsonl")).is_ok());
                assert!(write("newer", false).is_ok());
                assert!(pad(&fixture).is_ok());
                rotated = true;
            }
            (ReadAdapter::Claude.index_parser(SESSION, Vec::new()), None)
        },
    )?;
    assert_eq!(texts(&current.page()), ["newer"]);
    let unstable = read(
        ReadAdapter::Claude,
        &fixture.path(),
        SESSION,
        Window::Full(id),
        |_| {
            assert!(fixture.append(&[user(3, "later")]).is_ok());
            (ReadAdapter::Claude.index_parser(SESSION, Vec::new()), None)
        },
    );
    assert!(matches!(unstable, Err(Error::RevisionChanged)));
    Ok(())
}

#[test]
fn early_assistant_replays_model_context_and_falls_back_after_rewrite() -> Result<()> {
    let fixture = Fixture::new()?;
    let header = json!({"type":"session_meta","payload":{"id":SESSION}});
    let context = |model| json!({"type":"turn_context","payload":{"model":model}});
    let answer = json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"reply"}]}});
    fixture.append(&[header.clone(), context("old"), answer])?;
    let read = |window| ReadAdapter::Codex.read_transcript(&fixture.path(), SESSION, window);
    let page = read(Window::Tail(10))?;
    let id = page.events[1]["id"].as_str().ok_or(Error::NotFound)?;
    pad(&fixture)?;
    let first = read(Window::Full(id))?;
    assert_eq!(first.events[0]["model"], "old");
    SCAN_READS.set(0);
    assert_eq!(read(Window::Full(id))?.events, first.events);
    assert!(SCAN_READS.get() <= 64 * 1024);
    let mut writer = std::fs::OpenOptions::new()
        .write(true)
        .open(fixture.path())?;
    writeln!(writer, "{header}\n{}", context("new"))?;
    assert_eq!(read(Window::Full(id))?.events[0]["model"], "new");
    Ok(())
}
