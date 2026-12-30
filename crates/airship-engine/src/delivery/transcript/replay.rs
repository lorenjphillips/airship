use super::{Error, Feed, File, MetadataExt, PENDING, Range, Result, Scan, Value, hash, scan};
use crate::runtimes::ReadAdapter;
use std::{
    collections::VecDeque,
    fs::Metadata,
    hash::{DefaultHasher, Hash, Hasher},
    mem::{Discriminant, discriminant},
    path::Path,
    sync::Mutex,
};

const PAGES: usize = 16;
const ROWS: usize = 512;

#[derive(PartialEq, Eq)]
pub(super) struct Revision {
    adapter: Discriminant<ReadAdapter>,
    path: String,
    scope: String,
    stamp: String,
    modified: (i64, i64),
}

#[derive(Clone, Copy)]
struct Span {
    start: u64,
    first: u64,
    last: u64,
    event: u64,
}

struct Page {
    revision: Revision,
    spans: Vec<(String, Span)>,
}

static INDEX: Mutex<VecDeque<Page>> = Mutex::new(VecDeque::new());

pub(super) fn same_source(before: &Metadata, after: &Metadata) -> bool {
    before.dev() == after.dev()
        && before.ino() == after.ino()
        && before.mtime() == after.mtime()
        && before.mtime_nsec() == after.mtime_nsec()
        && super::cursor::stamp(before) == super::cursor::stamp(after)
}

fn fingerprint(event: &Value) -> u64 {
    let mut hasher = DefaultHasher::new();
    event.hash(&mut hasher);
    hasher.finish()
}

impl Revision {
    pub(super) fn new(adapter: ReadAdapter, path: &Path, scope: &str, metadata: &Metadata) -> Self {
        Self {
            adapter: discriminant(&adapter),
            path: hash(path.as_os_str().as_encoded_bytes()),
            scope: scope.to_owned(),
            stamp: super::cursor::stamp(metadata),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
        }
    }

    fn lookup(&self, id: &str) -> Option<Span> {
        INDEX
            .lock()
            .ok()?
            .iter()
            .rev()
            .filter(|page| &page.revision == self)
            .flat_map(|page| &page.spans)
            .find_map(|(key, span)| (key == id).then_some(*span))
    }

    pub(super) fn remember(self, result: &Scan, length: u64) {
        let spans: Vec<_> = result
            .events
            .iter()
            .zip(&result.first)
            .rev()
            .filter_map(|(event, &first)| {
                let id = event["id"].as_str()?;
                let last = *result.offsets.get(id)?;
                if id.len() > 64
                    || first >= length.saturating_sub(PENDING)
                    || last.saturating_sub(first) > PENDING
                    || event["update_only"] == true
                    || result.open.contains_key(id)
                {
                    return None;
                }
                let start = if event.get("model").is_some() && last - result.start <= PENDING {
                    result.start
                } else {
                    first
                };
                Some((
                    id.to_owned(),
                    Span {
                        start,
                        first,
                        last,
                        event: fingerprint(event),
                    },
                ))
            })
            .take(ROWS)
            .collect();
        if !spans.is_empty()
            && let Ok(mut index) = INDEX.lock()
        {
            if index.len() == PAGES {
                index.pop_front();
            }
            index.push_back(Page {
                revision: self,
                spans,
            });
        }
    }
}

pub(super) fn full(
    file: &File,
    session: &str,
    id: &str,
    length: u64,
    revision: Option<&Revision>,
    feed: &mut dyn FnMut() -> Feed,
) -> Result<Scan> {
    let mut read = |start, stop| {
        scan(
            file,
            session,
            Range {
                start,
                emit: 0,
                limit: u64::MAX,
                stop,
                only: Some(id),
                batch: None,
                verify: false,
            },
            feed(),
        )
    };
    if let Some(span) = revision.and_then(|r| r.lookup(id))
        && span.start <= span.first
        && span.first <= span.last
        && span.last - span.start <= PENDING
        && span.last < length
    {
        let replay = read(span.start, span.last + 1)?;
        if replay.start == span.start
            && replay.first.first() == Some(&span.first)
            && replay.offsets.get(id) == Some(&span.last)
            && replay
                .events
                .first()
                .is_some_and(|event| fingerprint(event) == span.event)
        {
            return Ok(replay);
        }
    }
    let mut result = read(length.saturating_sub(PENDING), u64::MAX)?;
    if result.events.is_empty() && result.start > 0 {
        result = read(0, u64::MAX)?;
    }
    if result.events.is_empty() {
        return Err(Error::DeliveryCode("invalid_value"));
    }
    Ok(result)
}
