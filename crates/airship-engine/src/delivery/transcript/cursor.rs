use super::{Error, File, LARGEST, PENDING, PREFIX, Read, Result, Scan, Seek, SeekFrom};
use sha2::{Digest, Sha256};
use std::{fs::Metadata, os::unix::fs::MetadataExt, time::SystemTime};

pub(super) struct Cursor<'a> {
    idle: Option<&'a str>,
    digest: &'a str,
    start: u64,
    pub end: u64,
    pub resume: u64,
    history: Sha256,
}

pub(super) fn stamp(metadata: &Metadata) -> String {
    format!(
        "{}:{}:{}",
        metadata.ctime(),
        metadata.ctime_nsec(),
        metadata.len()
    )
}

fn idle_revision(metadata: &Metadata, size: u64, started: SystemTime) -> String {
    if size > 64 * 1024
        && started
            .duration_since(SystemTime::UNIX_EPOCH)
            .is_ok_and(|now| now.as_secs() > metadata.ctime().unsigned_abs().saturating_add(1))
    {
        stamp(metadata)
    } else {
        "-".into()
    }
}

fn stream(
    mut file: &File,
    mut start: u64,
    end: u64,
    mut consume: impl FnMut(u64, &[u8]),
) -> Result<()> {
    file.seek(SeekFrom::Start(start))?;
    let mut reader = file.take(end - start);
    let mut buffer = [0; 64 * 1024];
    while reader.limit() > 0 {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            return Err(Error::RevisionChanged);
        }
        #[cfg(test)]
        super::tests::HASH_READS.with(|n| n.set(n.get() + count as u64));
        consume(start, &buffer[..count]);
        start += count as u64;
    }
    Ok(())
}

pub(crate) fn extend(file: &File, history: &mut Sha256, start: u64, end: u64) -> Result<()> {
    stream(file, start, end, |_, bytes| history.update(bytes))
}

pub(crate) fn unchanged(file: &File, start: u64, end: u64, digest: &str) -> Result<bool> {
    let mut current = Sha256::new();
    match extend(file, &mut current, start, end) {
        Ok(()) => Ok(fingerprint(current) == digest),
        Err(Error::RevisionChanged) => Ok(false),
        Err(failure) => Err(failure),
    }
}

pub(crate) fn fingerprint(history: Sha256) -> String {
    history
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn parse<'a>(metadata: &Metadata, scope: &str, token: &'a str) -> Option<Cursor<'a>> {
    let fields = token.strip_prefix(&format!("{PREFIX}.{scope}."))?;
    let mut fields = fields.split('.');
    let [
        Some(start),
        Some(digest),
        Some(revision),
        Some(end),
        Some(resume),
        None,
    ] = std::array::from_fn(|_| fields.next())
    else {
        return None;
    };
    let (Ok(start), Ok(end), Ok(resume)) = (
        start.parse::<u64>(),
        end.parse::<u64>(),
        resume.parse::<u64>(),
    ) else {
        return None;
    };
    if start > resume
        || resume > end
        || end > metadata.len()
        || metadata.len() - end > LARGEST / 2
        || end - start > LARGEST
        || end - resume > PENDING
        || digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    Some(Cursor {
        idle: (revision == stamp(metadata)).then_some(token),
        digest,
        start,
        end,
        resume,
        history: Sha256::new(),
    })
}

impl Cursor<'_> {
    fn rollover(&self, length: u64) -> bool {
        length - self.start > LARGEST
    }

    fn verify(&mut self, file: &File, drained: Option<u64>) -> Result<bool> {
        if self.idle.is_some() {
            return Ok(true);
        }
        let next = drained
            .filter(|end| self.rollover(*end))
            .map(|end| end - LARGEST);
        let mut suffix = Sha256::new();
        stream(file, self.start, self.end, |offset, bytes| {
            self.history.update(bytes);
            if let Some(start) = next
                && let Some(overlap) = bytes.get(start.saturating_sub(offset) as usize..)
            {
                suffix.update(overlap);
            }
        })?;
        if fingerprint(self.history.clone()) != self.digest {
            return Ok(false);
        }
        if let Some(start) = next {
            self.start = start;
            self.history = suffix;
        }
        Ok(true)
    }
}

pub(super) fn validate<'a>(
    file: &File,
    metadata: &Metadata,
    scope: &str,
    token: &'a str,
) -> Result<Option<Cursor<'a>>> {
    let Some(mut cursor) = parse(metadata, scope, token) else {
        return Ok(None);
    };
    Ok(cursor.verify(file, None)?.then_some(cursor))
}

pub(super) fn delta<'a>(
    file: &File,
    metadata: &Metadata,
    scope: &str,
    token: &'a str,
    scan: impl FnOnce(&Cursor) -> Result<Scan>,
) -> Result<Option<(Cursor<'a>, Scan)>> {
    let Some(mut cursor) = parse(metadata, scope, token) else {
        return Ok(None);
    };
    let rollover = cursor.rollover(metadata.len());
    if !rollover && !cursor.verify(file, None)? {
        return Ok(None);
    }
    let result = scan(&cursor)?;
    let advanced = cursor.idle.take_if(|_| result.end > cursor.end).is_some();
    if rollover || advanced {
        let drained = (result.end == metadata.len() && !result.reconcile).then_some(result.end);
        if !cursor.verify(file, drained)? {
            return Ok(None);
        }
    }
    Ok(Some((cursor, result)))
}

pub(super) fn encode(
    file: &File,
    metadata: &Metadata,
    scope: &str,
    result: &Scan,
    previous: Option<Cursor>,
    started: SystemTime,
) -> Result<String> {
    let end = result.end;
    let resume = result
        .open
        .values()
        .copied()
        .chain(result.replay)
        .filter(|offset| offset.saturating_add(PENDING) >= end)
        .min()
        .unwrap_or(end)
        .min(end);
    let (start, from, mut history) = match previous {
        Some(Cursor {
            idle: Some(token),
            end: old,
            ..
        }) if old == end => return Ok(token.to_owned()),
        Some(cursor) if cursor.end <= end && end - cursor.start <= LARGEST => {
            (cursor.start, cursor.end, cursor.history)
        }
        Some(_) => (
            end.saturating_sub(LARGEST),
            end.saturating_sub(LARGEST),
            Sha256::new(),
        ),
        None => {
            let start = result
                .first
                .get(result.skip)
                .copied()
                .unwrap_or(end)
                .min(resume)
                .max(end.saturating_sub(LARGEST));
            (start, start, Sha256::new())
        }
    };
    extend(file, &mut history, from, end)?;
    let digest = fingerprint(history);
    let revision = if end == metadata.len() || result.partial {
        idle_revision(metadata, end - start, started)
    } else {
        "-".into()
    };
    Ok(format!(
        "{PREFIX}.{scope}.{start}.{digest}.{revision}.{end}.{resume}"
    ))
}
