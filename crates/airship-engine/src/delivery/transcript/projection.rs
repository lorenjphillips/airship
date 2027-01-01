use super::{File, MetadataExt, Range, Result, Snapshot, Value, bound, json, scan};
use crate::{
    delivery::{NativeReceipt, Source, attachments::REFERENCES},
    runtimes::{ReadAdapter, claude::progress::MARK},
};

const MAX_PENDING: usize = 32;
const MAX_CURSOR_BYTES: usize = 1024;

fn has_references(text: &str) -> bool {
    text.contains(REFERENCES)
        || (text.contains(':')
            && text
                .split_whitespace()
                .collect::<String>()
                .contains(&REFERENCES.split_whitespace().collect::<String>()))
}

fn append_pending(cursor: &mut String, pending: &[(u64, String)]) {
    let mut size = cursor.len();
    let mut entries = Vec::new();
    for (offset, id) in pending.iter().rev().take(MAX_PENDING) {
        let entry = format!("{offset}:{id}");
        size += 1 + entry.len();
        if size > MAX_CURSOR_BYTES {
            break;
        }
        entries.push(entry);
    }
    entries.reverse();
    if !entries.is_empty() {
        let end = cursor.rfind(".receipts-").or_else(|| cursor.find(MARK));
        let end = end.unwrap_or(cursor.len());
        cursor.insert_str(end, &format!("~{}", entries.join(",")));
    }
}

pub(super) fn split(token: &str) -> (&str, Vec<(u64, String)>) {
    let Some((base, suffix)) = token.split_once('~') else {
        return (token, Vec::new());
    };
    let offsets = suffix
        .split(',')
        .take(MAX_PENDING + 1)
        .map(|pair| {
            let (offset, id) = pair.split_once(':')?;
            if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            Some((offset.parse().ok()?, id.to_owned()))
        })
        .collect::<Option<Vec<_>>>();
    match offsets {
        Some(offsets) if offsets.len() <= MAX_PENDING => (base, offsets),
        _ => (token, Vec::new()),
    }
}

pub(crate) fn event_at(
    adapter: ReadAdapter,
    path: &std::path::Path,
    session: &str,
    id: &str,
    offsets: [u64; 2],
) -> Result<Option<Value>> {
    let file = File::open(path)?;
    let mut event = None;
    for start in offsets {
        let pending = event.take().map(serde_json::from_value).transpose()?;
        let range = Range {
            start,
            emit: start,
            limit: u64::MAX,
            stop: start + 1,
            only: Some(id),
            batch: None,
            verify: false,
        };
        let parser = adapter.index_parser(session, pending.into_iter().collect());
        event = scan(&file, session, range, (parser, None))?.events.pop();
    }
    Ok(event)
}

impl NativeReceipt {
    pub(crate) fn project(&self, event: &mut Value, source: &Source) -> bool {
        if event["kind"] != "user"
            || self.source.as_ref() != Some(source)
            || event["id"] != self.native_id
            || event["ts"].as_f64() != Some(self.ts)
            || event["text"].as_str()
                != Some(self.display_text.as_deref().unwrap_or(&self.attempt.text))
        {
            return false;
        }
        event["text"] = json!(self.attempt.original);
        event["attachments"] = json!(self.attempt.attachments);
        true
    }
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
        if let Some(tokens) = self.turn_output_tokens {
            page["turn_output_tokens"] = json!(tokens);
        }
        page
    }

    pub fn receipt_ids(&self) -> Vec<String> {
        self.pending
            .iter()
            .map(|(_, id)| id.clone())
            .chain(
                self.events
                    .iter()
                    .filter(|event| event["kind"] == "user")
                    .filter_map(|event| event["id"].as_str().map(str::to_owned)),
            )
            .collect()
    }

    pub fn project_receipts(
        mut self,
        adapter: ReadAdapter,
        session: &str,
        receipts: &[NativeReceipt],
    ) -> Result<Self> {
        let mut source = self.source.clone();
        let mut updates = Vec::new();
        for receipt in receipts {
            let Some(native) = &receipt.source else {
                continue;
            };
            source.offset = native.offset;
            if native != &source
                || !self
                    .pending
                    .iter()
                    .any(|(offset, id)| *offset == native.offset && id == &receipt.native_id)
                || native.offset >= self.source.offset
                || self.offsets.contains_key(&receipt.native_id)
            {
                continue;
            }
            let file = File::open(&source.path)?;
            let metadata = file.metadata()?;
            if metadata.dev() != source.device || metadata.ino() != source.inode {
                return Err(crate::storage::Error::RevisionChanged);
            }
            let row = scan(
                &file,
                session,
                Range {
                    start: native.offset,
                    emit: native.offset,
                    limit: u64::MAX,
                    stop: native.offset + 1,
                    only: Some(&receipt.native_id),
                    batch: None,
                    verify: false,
                },
                (adapter.index_parser(session, Vec::new()), None),
            )?;
            if row.offsets.get(&receipt.native_id) == Some(&native.offset)
                && let Some(mut event) = row.events.into_iter().next()
                && receipt.project(&mut event, &source)
            {
                updates.push(event);
                self.pending.retain(|(_, id)| id != &receipt.native_id);
            }
        }
        for event in &mut self.events {
            if event["kind"] != "user" {
                continue;
            }
            let Some((id, offset)) = event["id"]
                .as_str()
                .and_then(|id| self.offsets.get_key_value(id))
            else {
                continue;
            };
            source.offset = *offset;
            if !receipts
                .iter()
                .any(|receipt| receipt.project(event, &source))
                && event["text"].as_str().is_some_and(has_references)
            {
                self.pending.push((*offset, id.clone()));
            }
        }
        self.events.splice(..0, updates);
        if let Some(cursor) = &mut self.cursor {
            append_pending(cursor, &self.pending);
        }
        Ok(self)
    }
}
