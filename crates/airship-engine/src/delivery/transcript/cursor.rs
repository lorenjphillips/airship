use super::{Error, File, LARGEST, PENDING, PREFIX, Read, Result, Scan, Seek, SeekFrom};
use sha2::{Digest, Sha256};
use std::{fs::Metadata, os::unix::fs::MetadataExt, time::SystemTime};

pub(super) struct Cursor<'a> {
    idle: Option<&'a str>,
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

pub(crate) fn extend(mut file: &File, history: &mut Sha256, start: u64, end: u64) -> Result<()> {
    file.seek(SeekFrom::Start(start))?;
    let mut reader = file.take(end - start);
    let mut buffer = [0; 64 * 1024];
    while reader.limit() > 0 {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            return Err(Error::RevisionChanged);
        }
        history.update(&buffer[..count]);
    }
    Ok(())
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

pub(super) fn validate<'a>(
    file: &File,
    metadata: &Metadata,
    scope: &str,
    token: &'a str,
) -> Result<Option<Cursor<'a>>> {
    let Some(fields) = token.strip_prefix(&format!("{PREFIX}.{scope}.")) else {
        return Ok(None);
    };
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
        return Ok(None);
    };
    let (Ok(start), Ok(end), Ok(resume)) = (
        start.parse::<u64>(),
        end.parse::<u64>(),
        resume.parse::<u64>(),
    ) else {
        return Ok(None);
    };
    if start > resume
        || resume > end
        || end > metadata.len()
        || metadata.len() - end > LARGEST / 2
        || end - start > LARGEST
    {
        return Ok(None);
    }
    let mut history = Sha256::new();
    let idle = revision == stamp(metadata);
    if !idle {
        extend(file, &mut history, start, end)?;
        if fingerprint(history.clone()) != digest {
            return Ok(None);
        }
    }
    Ok(Some(Cursor {
        idle: idle.then_some(token),
        start,
        end,
        resume,
        history,
    }))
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
                .first()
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
