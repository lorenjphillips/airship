mod cursor;

use crate::{
    operations::hash,
    runtimes::TranscriptEvent,
    storage::{Error, Result},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, Instant},
};

const PREFIX: &str = "t1";
const LINE: u64 = 16 * 1024 * 1024;
const FIRST: u64 = 1024 * 1024;
const LARGEST: u64 = 64 * 1024 * 1024;
const SLACK: u64 = 4 * 1024 * 1024;
const PENDING: u64 = 8 * 1024 * 1024;
const BUDGET: Duration = Duration::from_millis(1500);

pub type Feed = Box<dyn FnMut(&Value, u64) -> Vec<TranscriptEvent>>;

pub enum Window<'a> {
    Tail(usize),
    Before(&'a str, usize),
    After(&'a str, usize),
    Follow(&'a str, usize),
    Full(&'a str),
}

pub struct Snapshot {
    pub events: Vec<Value>,
    pub scope: String,
    pub source: super::Source,
    pub offsets: BTreeMap<String, u64>,
    pub before: Option<String>,
    pub cursor: Option<String>,
    pub reset: bool,
    full: bool,
}

impl Snapshot {
    pub fn page(self) -> Value {
        let mut events = self.events;
        for event in &mut events {
            bound(event, self.full);
        }
        let mut page = json!({"events":events,"before":self.before,"cursor":self.cursor});
        if self.reset {
            page["reset"] = json!(true);
        }
        page
    }
}

pub fn owns(cursor: &str) -> bool {
    cursor
        .strip_prefix(PREFIX)
        .is_some_and(|rest| rest.starts_with('.'))
}

#[derive(Default)]
struct Scan {
    events: Vec<Value>,
    positions: BTreeMap<String, usize>,
    first: Vec<u64>,
    offsets: BTreeMap<String, u64>,
    open: BTreeMap<String, u64>,
    start: u64,
    end: u64,
    torn: bool,
}

struct Range<'a> {
    start: u64,
    emit: u64,
    limit: u64,
    stop: u64,
    only: Option<&'a str>,
    batch: Option<usize>,
}

fn scan(
    file: &File,
    session: &str,
    range: Range,
    mut feed: impl FnMut(&Value, u64) -> Vec<TranscriptEvent>,
) -> Result<Scan> {
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut offset = range.start;
    let mut last = *b"\n";
    if range.start > 0 {
        reader.seek(SeekFrom::Start(range.start - 1))?;
        offset = range.start - 1 + reader.skip_until(b'\n')? as u64;
        reader.seek_relative(-1)?;
        reader.read_exact(&mut last)?;
    } else {
        reader.seek(SeekFrom::Start(0))?;
    }
    let mut result = Scan {
        start: offset,
        end: offset,
        torn: last[0] != b'\n',
        ..Scan::default()
    };
    let mut line = Vec::new();
    while offset < range.stop {
        line.clear();
        let mut count = (&mut reader).take(LINE).read_until(b'\n', &mut line)? as u64;
        if count == 0 {
            break;
        }
        let oversized = line.last() != Some(&b'\n') && count == LINE;
        if oversized {
            line.clear();
            line.push(b'\n');
            let skipped = reader.skip_until(b'\n')? as u64;
            reader.seek_relative(-1)?;
            reader.read_exact(&mut last)?;
            if skipped == 0 || last[0] != b'\n' {
                break;
            }
            count += skipped;
        }
        if line.last() != Some(&b'\n') {
            break;
        }
        let start = offset;
        offset += count;
        result.end = offset;
        if oversized {
            continue;
        }
        let Ok(record) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if record
            .get("sessionId")
            .is_some_and(|id| id.as_str() != Some(session))
        {
            continue;
        }
        for event in feed(&record, start) {
            let running = event
                .tool
                .as_ref()
                .is_some_and(|tool| tool["status"] == "running");
            if running {
                result.open.entry(event.id.clone()).or_insert(start);
            } else {
                result.open.remove(&event.id);
            }
            if start < range.emit || range.only.is_some_and(|id| id != event.id) {
                continue;
            }
            let id = event.id.clone();
            let known = result.positions.get(&id).copied();
            if start >= range.limit && known.is_none() {
                continue;
            }
            result.offsets.insert(id.clone(), start);
            let value = serde_json::to_value(event)?;
            if let Some(index) = known {
                result.events[index] = value;
            } else {
                result.positions.insert(id, result.events.len());
                result.events.push(value);
                result.first.push(start);
            }
        }
        if range
            .batch
            .is_some_and(|count| result.events.len() >= count)
        {
            break;
        }
        if start >= range.limit
            && !result
                .open
                .keys()
                .any(|id| result.positions.contains_key(id))
        {
            break;
        }
    }
    Ok(result)
}

fn backwards(
    file: &File,
    session: &str,
    end: u64,
    (limit, stop): (u64, u64),
    count: usize,
    feed: &mut dyn FnMut() -> Feed,
) -> Result<(Scan, Option<u64>)> {
    let started = Instant::now();
    let mut size = FIRST;
    loop {
        let start = end.saturating_sub(size);
        let mut result = scan(
            file,
            session,
            Range {
                start,
                emit: 0,
                limit,
                stop,
                only: None,
                batch: None,
            },
            feed(),
        )?;
        let wanting = result.events.len() <= count && size < LARGEST && started.elapsed() < BUDGET;
        if start > 0 && (wanting || result.torn) {
            size *= 4;
            continue;
        }
        let mut cut = result.events.len().saturating_sub(count);
        while cut > 0 && result.first[cut - 1] == result.first[cut] {
            cut -= 1;
        }
        let before = if cut > 0 {
            Some(result.first[cut])
        } else {
            (start > 0).then_some(result.start)
        };
        result.events.drain(..cut);
        result.first.drain(..cut);
        return Ok((result, before));
    }
}

pub fn read(
    path: &Path,
    session: &str,
    window: Window,
    mut feed: impl FnMut() -> Feed,
) -> Result<Snapshot> {
    let mut file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(Error::DeliveryCode("invalid_value"));
    }
    let source = |offset| super::Source {
        path: path.display().to_string(),
        device: metadata.dev(),
        inode: metadata.ino(),
        offset,
    };
    if path.extension().is_some_and(|extension| extension == "zst") {
        return Ok(Snapshot {
            events: vec![
                json!({"id":hash(format!("{session}\0compressed").as_bytes()),"kind":"notice","ts":0.0,"text":"Compressed history is unavailable without a supported decoder.","truncated":false}),
            ],
            scope: hash(format!("{session}\0{}\0{}", metadata.dev(), metadata.ino()).as_bytes()),
            source: source(metadata.len()),
            offsets: BTreeMap::new(),
            before: None,
            cursor: None,
            reset: false,
            full: false,
        });
    }
    let mut first = Vec::new();
    (&mut file).take(4096).read_to_end(&mut first)?;
    let first = first
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    let scope = hash(
        format!(
            "{session}\0{}\0{}\0{}",
            metadata.dev(),
            metadata.ino(),
            hash(first)
        )
        .as_bytes(),
    );
    let length = metadata.len();
    let mut previous = None;
    let position = |offset: u64| format!("{PREFIX}.{scope}.{offset}");
    let mut reset = false;
    let (result, before, full) = match window {
        Window::Full(id) => {
            let only = |start| Range {
                start,
                emit: 0,
                limit: u64::MAX,
                stop: u64::MAX,
                only: Some(id),
                batch: None,
            };
            let mut result = scan(&file, session, only(length.saturating_sub(PENDING)), feed())?;
            if result.events.is_empty() && result.start > 0 {
                result = scan(&file, session, only(0), feed())?;
            }
            if result.events.is_empty() {
                return Err(Error::DeliveryCode("invalid_value"));
            }
            (result, None, true)
        }
        Window::Before(token, count) => {
            let end = token
                .strip_prefix(&format!("{PREFIX}.{scope}."))
                .and_then(|offset| offset.parse::<u64>().ok())
                .ok_or(Error::DeliveryCode("invalid_value"))?;
            if count == 0 || end > length {
                return Err(Error::DeliveryCode("invalid_value"));
            }
            let (result, before) = backwards(
                &file,
                session,
                end,
                (end, end.saturating_add(SLACK)),
                count,
                &mut feed,
            )?;
            (result, before, false)
        }
        Window::After(token, count) | Window::Follow(token, count) => {
            let batch = matches!(window, Window::Follow(..)).then_some(count.max(1));
            previous = cursor::validate(&file, &metadata, &scope, token)?;
            let delta = match &previous {
                Some(cursor) => Some(scan(
                    &file,
                    session,
                    Range {
                        start: cursor.resume,
                        emit: cursor.end,
                        limit: u64::MAX,
                        stop: length,
                        only: None,
                        batch,
                    },
                    feed(),
                )?),
                None => None,
            };
            match delta.filter(|result| batch.is_some() || result.events.len() <= count.max(1)) {
                Some(result) => (result, None, false),
                None => {
                    previous = None;
                    reset = true;
                    let (result, before) = backwards(
                        &file,
                        session,
                        length,
                        (u64::MAX, u64::MAX),
                        count.max(1),
                        &mut feed,
                    )?;
                    (result, before, false)
                }
            }
        }
        Window::Tail(count) => {
            if count == 0 {
                return Err(Error::DeliveryCode("invalid_value"));
            }
            let (result, before) = backwards(
                &file,
                session,
                length,
                (u64::MAX, u64::MAX),
                count,
                &mut feed,
            )?;
            (result, before, false)
        }
    };
    let follows = matches!(
        window,
        Window::Tail(_) | Window::After(..) | Window::Follow(..)
    );
    let cursor = follows
        .then(|| cursor::encode(&file, &metadata, &scope, &result, previous))
        .transpose()?;
    let after = file.metadata()?;
    if metadata.dev() != after.dev()
        || metadata.ino() != after.ino()
        || after.len() < result.end
        || (follows && length == after.len() && cursor::stamp(&metadata) != cursor::stamp(&after))
    {
        return Err(Error::RevisionChanged);
    }
    Ok(Snapshot {
        cursor,
        before: before.map(position),
        source: source(result.end),
        events: result.events,
        offsets: result.offsets,
        scope,
        reset,
        full,
    })
}

fn cap(value: &mut Value, limit: usize) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    if text.len() <= limit {
        return false;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    *value = json!(&text[..end]);
    true
}

pub fn bound(event: &mut Value, full: bool) {
    let mut truncated = false;
    if !full {
        truncated |= cap(&mut event["text"], 16 * 1024);
        if let Some(tool) = event.get_mut("tool") {
            truncated |= cap(&mut tool["result"]["text"], 16 * 1024);
            truncated |= cap(&mut tool["result"]["diff"], 64 * 1024);
        }
    }
    if let Some(tool) = event.get_mut("tool") {
        cap(&mut tool["title"], 1024);
        if tool["input"].to_string().len() > 8000 {
            let mut preview = json!(tool["input"].to_string());
            cap(&mut preview, 8000);
            tool["input"] = json!({"preview":preview});
        }
    }
    event["truncated"] = json!(truncated);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtimes::ReadAdapter;
    use std::io::Write;

    const SESSION: &str = "12345678-1234-4234-8234-123456789abc";

    struct Fixture(std::path::PathBuf);
    impl Fixture {
        fn new() -> Result<Self> {
            let root = std::env::temp_dir().join(format!(
                "airship-delivery-transcript-{}",
                crate::operations::random_hex(16)?
            ));
            std::fs::create_dir(&root)?;
            Ok(Self(root))
        }
        fn path(&self) -> std::path::PathBuf {
            self.0.join("session.jsonl")
        }
        fn append(&self, records: &[Value]) -> Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.path())?;
            for record in records {
                serde_json::to_writer(&mut file, record)?;
                file.write_all(b"\n")?;
            }
            Ok(())
        }
        fn read(&self, window: Window) -> Result<Snapshot> {
            ReadAdapter::Claude.read_transcript(&self.path(), SESSION, window)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn user(index: usize, text: &str) -> Value {
        json!({"type":"user","sessionId":SESSION,"uuid":format!("user-{index}"),"timestamp":"2026-01-01T00:00:00Z","message":{"content":[{"type":"text","text":text}]}})
    }
    fn call(id: &str) -> Value {
        json!({"type":"assistant","sessionId":SESSION,"uuid":format!("call-{id}"),"timestamp":"2026-01-01T00:00:00Z","message":{"content":[{"type":"tool_use","id":id,"name":"Bash","input":{"command":"printf fixture"}}]}})
    }
    fn result(id: &str) -> Value {
        json!({"type":"user","sessionId":SESSION,"uuid":format!("result-{id}"),"timestamp":"2026-01-01T00:00:00Z","message":{"content":[{"type":"tool_result","tool_use_id":id,"content":"done"}]}})
    }
    fn texts(page: &Value) -> Vec<String> {
        page["events"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|event| event["text"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    #[test]
    fn pages_walk_backwards_without_gaps_and_reject_foreign_cursors() -> Result<()> {
        let fixture = Fixture::new()?;
        let records: Vec<_> = (0..5)
            .map(|index| user(index, &format!("m{index}")))
            .collect();
        fixture.append(&records)?;
        let latest = fixture.read(Window::Tail(2))?.page();
        assert_eq!(texts(&latest), ["m3", "m4"]);
        let before = latest["before"].as_str().ok_or(Error::NotFound)?;
        assert!(owns(before));
        let middle = fixture.read(Window::Before(before, 2))?.page();
        assert_eq!(texts(&middle), ["m1", "m2"]);
        assert!(middle["cursor"].is_null());
        let oldest = fixture
            .read(Window::Before(
                middle["before"].as_str().ok_or(Error::NotFound)?,
                2,
            ))?
            .page();
        assert_eq!(texts(&oldest), ["m0"]);
        assert!(oldest["before"].is_null());
        assert!(fixture.read(Window::Before("t1.foreign.3", 2)).is_err());
        assert!(fixture.read(Window::Before("foreign", 2)).is_err());
        assert!(fixture.read(Window::Tail(0)).is_err());
        assert!(fixture.read(Window::Full("unknown")).is_err());
        Ok(())
    }

    #[test]
    fn cursor_returns_only_appended_events_and_completes_earlier_calls() -> Result<()> {
        let fixture = Fixture::new()?;
        fixture.append(&[user(0, "first"), call("tool-a")])?;
        let latest = fixture.read(Window::Tail(50))?.page();
        assert_eq!(latest["events"].as_array().map(Vec::len), Some(2));
        assert_eq!(latest["events"][1]["tool"]["status"], "running");
        let cursor = latest["cursor"].as_str().ok_or(Error::NotFound)?.to_owned();
        let idle = fixture.read(Window::After(&cursor, 50))?.page();
        assert_eq!(idle["events"].as_array().map(Vec::len), Some(0));
        assert_eq!(idle["cursor"], latest["cursor"]);
        assert!(idle.get("reset").is_none());
        fixture.append(&[user(1, "second"), result("tool-a")])?;
        let delta = fixture.read(Window::After(&cursor, 50))?.page();
        assert_eq!(texts(&delta), ["second", ""]);
        assert_eq!(delta["events"][1]["id"], latest["events"][1]["id"]);
        assert_eq!(delta["events"][1]["tool"]["status"], "ok");
        let settled = delta["cursor"].as_str().ok_or(Error::NotFound)?;
        let fields: Vec<_> = settled.rsplitn(3, '.').collect();
        assert_eq!(fields[0], fields[1]);
        let mut partial = std::fs::OpenOptions::new()
            .append(true)
            .open(fixture.path())?;
        partial.write_all(b"{\"type\":\"user\"")?;
        let waiting = fixture.read(Window::After(settled, 50))?.page();
        assert_eq!(waiting["events"].as_array().map(Vec::len), Some(0));
        assert_eq!(waiting["cursor"], delta["cursor"]);
        Ok(())
    }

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
    fn replaced_or_shortened_source_resets_to_a_fresh_page() -> Result<()> {
        let fixture = Fixture::new()?;
        fixture.append(&[user(0, "first"), user(1, "second")])?;
        let latest = fixture.read(Window::Tail(50))?.page();
        let cursor = latest["cursor"].as_str().ok_or(Error::NotFound)?.to_owned();
        std::fs::write(fixture.path(), b"")?;
        fixture.append(&[user(2, "replacement")])?;
        let fresh = fixture.read(Window::After(&cursor, 50))?.page();
        assert_eq!(fresh["reset"], true);
        assert_eq!(texts(&fresh), ["replacement"]);
        let current = fresh["cursor"].as_str().ok_or(Error::NotFound)?;
        std::fs::rename(fixture.path(), fixture.0.join("old.jsonl"))?;
        fixture.append(&[user(2, "replacement")])?;
        assert!(fixture.read(Window::Follow(current, 50))?.reset);
        Ok(())
    }

    #[test]
    fn follow_drains_repeated_bursts_without_resetting_chat() -> Result<()> {
        let fixture = Fixture::new()?;
        fixture.append(&[user(0, "first")])?;
        let mut page = fixture.read(Window::Tail(20))?.page();
        for start in [1, 22] {
            let expected: Vec<_> = (start..start + 21).map(|i| format!("m{i}")).collect();
            let records: Vec<_> = expected
                .iter()
                .enumerate()
                .map(|(i, text)| user(start + i, text))
                .collect();
            fixture.append(&records)?;
            let mut received = Vec::new();
            for count in [20, 1, 0] {
                let cursor = page["cursor"].as_str().ok_or(Error::NotFound)?;
                page = fixture.read(Window::Follow(cursor, 20))?.page();
                assert!(page.get("reset").is_none());
                let batch = texts(&page);
                assert_eq!(batch.len(), count);
                received.extend(batch);
            }
            assert_eq!(received, expected);
        }
        Ok(())
    }

    #[test]
    fn follow_keeps_native_records_intact_and_resumes_pending_tools() -> Result<()> {
        let fixture = Fixture::new()?;
        fixture.append(&[user(0, "initial")])?;
        let latest = fixture.read(Window::Tail(1))?.page();
        let mut pair = call("tool-a");
        pair["message"]["content"]
            .as_array_mut()
            .ok_or(Error::NotFound)?
            .push(json!({"type":"text","text":"together"}));
        fixture.append(&[pair, result("tool-a"), user(1, "last")])?;
        let next = |page: &Value| {
            let cursor = page["cursor"].as_str().ok_or(Error::NotFound)?;
            Ok::<_, Error>(fixture.read(Window::Follow(cursor, 1))?.page())
        };
        let first = next(&latest)?;
        assert!(first.get("reset").is_none());
        assert_eq!(texts(&first), ["", "together"]);
        let update = next(&first)?;
        assert_eq!(update["events"][0]["id"], first["events"][0]["id"]);
        assert_eq!(update["events"][0]["tool"]["status"], "ok");
        let last = next(&update)?;
        assert_eq!(texts(&last), ["last"]);
        std::fs::write(fixture.path(), b"")?;
        fixture.append(&[user(2, "replacement")])?;
        let replacement = next(&last)?;
        assert_eq!(replacement["reset"], true);
        assert_eq!(texts(&replacement), ["replacement"]);
        Ok(())
    }

    #[test]
    fn delta_larger_than_the_requested_count_resets_to_one_page() -> Result<()> {
        let fixture = Fixture::new()?;
        fixture.append(&[user(0, "first")])?;
        let latest = fixture.read(Window::Tail(50))?.page();
        let cursor = latest["cursor"].as_str().ok_or(Error::NotFound)?.to_owned();
        let burst: Vec<_> = (1..8)
            .map(|index| user(index, &format!("m{index}")))
            .collect();
        fixture.append(&burst[..3])?;
        let within = fixture.read(Window::After(&cursor, 3))?.page();
        assert!(within.get("reset").is_none());
        assert_eq!(texts(&within), ["m1", "m2", "m3"]);
        fixture.append(&burst[3..])?;
        let flooded = fixture.read(Window::After(&cursor, 3))?.page();
        assert_eq!(flooded["reset"], true);
        assert_eq!(texts(&flooded), ["m5", "m6", "m7"]);
        assert!(flooded["before"].is_string());
        let next = flooded["cursor"].as_str().ok_or(Error::NotFound)?;
        let idle = fixture.read(Window::After(next, 3))?.page();
        assert_eq!(idle["events"].as_array().map(Vec::len), Some(0));
        Ok(())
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
        let earliest = fixture.read(Window::Full(
            fixture
                .read(Window::Before(
                    page["before"].as_str().ok_or(Error::NotFound)?,
                    100,
                ))?
                .events[0]["id"]
                .as_str()
                .ok_or(Error::NotFound)?,
        ))?;
        assert_eq!(earliest.events.len(), 1);
        Ok(())
    }

    #[test]
    fn caps_count_utf8_bytes_and_full_preserves_text_and_diff() {
        let mut event = json!({"text":"é".repeat(9000),"tool":{"title":"title","input":{},"result":{"text":"x".repeat(18000),"diff":"x".repeat(70000)}}});
        let mut full = event.clone();
        bound(&mut event, false);
        assert_eq!(event["text"].as_str().map(str::len), Some(16384));
        assert_eq!(event["truncated"], true);
        bound(&mut full, true);
        assert_eq!(full["text"].as_str().map(str::len), Some(18000));
        assert_eq!(
            full["tool"]["result"]["diff"].as_str().map(str::len),
            Some(70000)
        );
        assert_eq!(full["truncated"], false);
    }
}
