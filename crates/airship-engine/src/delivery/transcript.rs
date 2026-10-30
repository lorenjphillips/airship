use crate::{
    operations::hash,
    runtimes::TranscriptEvent,
    storage::{Error, Result},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read},
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, Instant},
};

pub struct Snapshot {
    pub events: Vec<Value>,
    pub scope: String,
    pub source: super::Source,
    pub offsets: BTreeMap<String, u64>,
}

pub fn read(
    path: &Path,
    session: &str,
    mut feed: impl FnMut(&Value, u64) -> Vec<TranscriptEvent>,
) -> Result<Snapshot> {
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(Error::DeliveryCode("invalid_value"));
    }
    if metadata.len() > 64 * 1024 * 1024 {
        return Err(Error::StoreBusy);
    }
    if path.extension().is_some_and(|extension| extension == "zst") {
        return Ok(Snapshot {
            events: vec![
                json!({"id":hash(format!("{session}\0compressed").as_bytes()),"kind":"notice","ts":0.0,"text":"Compressed history is unavailable without a supported decoder.","truncated":false}),
            ],
            scope: hash(format!("{session}\0{}\0{}", metadata.dev(), metadata.ino()).as_bytes()),
            source: super::Source {
                path: path.display().to_string(),
                device: metadata.dev(),
                inode: metadata.ino(),
                offset: metadata.len(),
            },
            offsets: BTreeMap::new(),
        });
    }
    let mut reader = BufReader::new(file.take(64 * 1024 * 1024 + 1));
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut offset = 0u64;
    let mut line = Vec::new();
    let mut events: Vec<Value> = Vec::new();
    let mut positions = BTreeMap::new();
    let mut offsets = BTreeMap::new();
    let mut first = String::new();
    loop {
        if Instant::now() >= deadline || offset > 64 * 1024 * 1024 || events.len() > 100_000 {
            return Err(Error::StoreBusy);
        }
        line.clear();
        let count = (&mut reader)
            .take(4 * 1024 * 1024 + 1)
            .read_until(b'\n', &mut line)?;
        if count > 4 * 1024 * 1024 {
            return Err(Error::DeliveryCode("content_too_large"));
        }
        if count == 0 || line.last() != Some(&b'\n') {
            break;
        }
        if offset == 0 {
            first = hash(&line);
        }
        let start = offset;
        offset += count as u64;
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
            let id = event.id.clone();
            offsets.insert(id.clone(), start);
            let value = serde_json::to_value(event)?;
            if let Some(index) = positions.get(&id).copied() {
                events[index] = value;
            } else {
                positions.insert(id, events.len());
                events.push(value);
            }
        }
    }
    let after = reader.get_ref().get_ref().metadata()?;
    if metadata.dev() != after.dev() || metadata.ino() != after.ino() || after.len() < offset {
        return Err(Error::RevisionChanged);
    }
    Ok(Snapshot {
        events,
        offsets,
        source: super::Source {
            path: path.display().to_string(),
            device: metadata.dev(),
            inode: metadata.ino(),
            offset: after.len(),
        },
        scope: hash(
            format!("{session}\0{}\0{}\0{first}", metadata.dev(), metadata.ino()).as_bytes(),
        ),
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

pub fn page(
    snapshot: Snapshot,
    tail: usize,
    before: &str,
    full: &str,
    around: &str,
) -> Result<Value> {
    if tail == 0 {
        return Err(Error::DeliveryCode("invalid_value"));
    }
    if !full.is_empty() && !before.is_empty()
        || !around.is_empty() && (!before.is_empty() || !full.is_empty())
    {
        return Err(Error::DeliveryCode("bad_args"));
    }
    let Snapshot {
        mut events,
        scope,
        source,
        ..
    } = snapshot;
    let mut end = events.len();
    if !before.is_empty() {
        let prefix = format!("{scope}:");
        let token = before
            .strip_prefix(&prefix)
            .ok_or(Error::DeliveryCode("invalid_value"))?;
        let (length, id) = token
            .split_once(':')
            .ok_or(Error::DeliveryCode("invalid_value"))?;
        let length = length
            .parse::<u64>()
            .map_err(|_| Error::DeliveryCode("invalid_value"))?;
        if length > source.offset {
            return Err(Error::DeliveryCode("invalid_value"));
        }
        end = events
            .iter()
            .position(|event| event["id"] == id)
            .ok_or(Error::DeliveryCode("invalid_value"))?;
    }
    let mut start = end.saturating_sub(tail);
    let selected = if !full.is_empty() { full } else { around };
    if !selected.is_empty() {
        let index = events
            .iter()
            .position(|event| event["id"] == selected)
            .ok_or(Error::DeliveryCode("invalid_value"))?;
        if !full.is_empty() {
            start = index;
            end = index + 1;
        } else {
            start = index.saturating_sub(tail / 2);
            end = start.saturating_add(tail).min(events.len());
        }
    }
    let before = (start > 0).then(|| {
        format!(
            "{scope}:{}:{}",
            source.offset,
            events[start]["id"].as_str().unwrap_or_default()
        )
    });
    let cursor = events
        .get(end.saturating_sub(1))
        .and_then(|event| event["id"].as_str())
        .map(|id| format!("{scope}:{}:{id}", source.offset));
    events.truncate(end);
    events.drain(..start);
    for event in &mut events {
        bound(event, !full.is_empty());
    }
    Ok(json!({"events":events,"before":before,"cursor":cursor}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> Snapshot {
        Snapshot {
            scope: "session-source".into(),
            events: (0..5).map(|index| json!({"id":index.to_string(),"text":"body","kind":"user","ts":0.0,"truncated":false})).collect(),
            source: crate::delivery::Source {
                path: "/fixture/transcript.jsonl".into(),
                device: 0,
                inode: 0,
                offset: 0,
            },
            offsets: BTreeMap::new(),
        }
    }

    #[test]
    fn paging_is_chronological_and_rejects_foreign_cursors() -> Result<()> {
        let page1 = page(snapshot(), 2, "", "", "")?;
        assert_eq!(page1["events"][0]["id"], "3");
        let page2 = page(
            snapshot(),
            2,
            page1["before"].as_str().ok_or(Error::NotFound)?,
            "",
            "",
        )?;
        assert_eq!(page2["events"][0]["id"], "1");
        let oldest = page(
            snapshot(),
            2,
            page2["before"].as_str().ok_or(Error::NotFound)?,
            "",
            "",
        )?;
        assert_eq!(oldest["events"].as_array().map(Vec::len), Some(1));
        assert!(oldest["before"].is_null());
        assert!(page(snapshot(), 2, "foreign:3", "", "").is_err());
        assert!(page(snapshot(), 0, "", "", "").is_err());
        assert!(page(snapshot(), 2, "", "unknown", "").is_err());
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
    #[test]
    fn native_reads_page_beyond_observation_window_and_recover_full_text() -> Result<()> {
        use std::io::Write;
        let root = std::env::temp_dir().join(format!(
            "airship-delivery-transcript-{}",
            crate::operations::random_hex(16)?
        ));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<()> {
            let path = root.join("session.jsonl");
            let mut file = File::create(&path)?;
            let session = "12345678-1234-4234-8234-123456789abc";
            for index in 0..1100 {
                serde_json::to_writer(
                    &mut file,
                    &json!({"type":"user","sessionId":session,"uuid":index.to_string(),"timestamp":"2026-01-01T00:00:00Z","message":{"content":[{"type":"text","text":if index==1099 {"é".repeat(9000)} else {format!("native {index}")}}]}}),
                )?;
                file.write_all(b"\n")?;
            }
            file.sync_all()?;
            let snapshot = crate::runtimes::ReadAdapter::Claude.read_transcript(&path, session)?;
            assert_eq!(snapshot.events.len(), 1100);
            let last = snapshot.events[1099]["id"]
                .as_str()
                .ok_or(Error::NotFound)?
                .to_owned();
            let full = page(snapshot, 1, "", &last, "")?;
            assert_eq!(
                full["events"][0]["text"].as_str().map(str::len),
                Some(18000)
            );
            let snapshot = crate::runtimes::ReadAdapter::Claude.read_transcript(&path, session)?;
            let tail = page(snapshot, 1, "", "", "")?;
            assert_eq!(
                tail["events"][0]["text"].as_str().map(str::len),
                Some(16384)
            );
            assert_eq!(tail["events"][0]["truncated"], true);
            Ok(())
        })();
        std::fs::remove_dir_all(root)?;
        result
    }
}
