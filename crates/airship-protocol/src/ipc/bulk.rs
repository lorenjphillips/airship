use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fmt,
    io::{self, Write},
    sync::atomic::{AtomicUsize, Ordering},
};

pub const THRESHOLD: usize = 512 * 1024;
pub const TEXT_LIMIT: usize = 16 * 1024 * 1024;
pub const BINARY_LIMIT: u64 = 512 * 1024 * 1024;
pub const CHUNK_LEN: usize = 128 * 1024;
const RETAINED_LIMIT: usize = 32 * 1024 * 1024;
static RETAINED: AtomicUsize = AtomicUsize::new(0);
static TRANSFERS: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
pub enum Error {
    TooLarge,
    Invalid,
    Capacity,
    Json(serde_json::Error),
    Io(io::Error),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "content_too_large: UTF-8 ceiling is {TEXT_LIMIT} bytes"),
            Self::Invalid => f.write_str("invalid bulk content, order, length or SHA-256"),
            Self::Capacity => f.write_str("store_busy: bulk byte or transfer budget exhausted"),
            Self::Json(e) => write!(f, "invalid bulk JSON: {e}"),
            Self::Io(e) => write!(f, "bulk IO: {e}"),
        }
    }
}
impl std::error::Error for Error {}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

pub struct Reservation(usize);
impl Reservation {
    pub fn new(bytes: usize) -> Result<Self, Error> {
        RETAINED
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(bytes).filter(|n| *n <= RETAINED_LIMIT)
            })
            .map_err(|_| Error::Capacity)?;
        Ok(Self(bytes))
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        RETAINED.fetch_sub(self.0, Ordering::AcqRel);
    }
}
pub struct Transfer;
impl Transfer {
    pub fn new() -> Result<Self, Error> {
        TRANSFERS
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < 2).then_some(n + 1)
            })
            .map_err(|_| Error::Capacity)?;
        Ok(Self)
    }
}
impl Drop for Transfer {
    fn drop(&mut self) {
        TRANSFERS.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Content {
    pub bytes: u64,
    pub sha256: String,
}
impl Content {
    pub fn read(source: &mut impl std::io::Read, limit: u64) -> Result<Self, Error> {
        let mut hash = Sha256::new();
        let mut bytes = 0u64;
        let mut buffer = vec![0; CHUNK_LEN];
        loop {
            let count = source.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            bytes = bytes.checked_add(count as u64).ok_or(Error::TooLarge)?;
            if bytes > limit {
                return Err(Error::TooLarge);
            }
            hash.update(&buffer[..count]);
        }
        Ok(Self {
            bytes,
            sha256: hex(&hash.finalize()),
        })
    }

    pub fn of(bytes: &[u8]) -> Self {
        Self {
            bytes: bytes.len() as u64,
            sha256: digest(bytes),
        }
    }
    pub fn validate(&self, limit: u64) -> Result<(), Error> {
        if self.bytes > limit {
            return Err(Error::TooLarge);
        }
        if self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(char::from(DIGITS[(byte >> 4) as usize]));
        text.push(char::from(DIGITS[(byte & 15) as usize]));
    }
    text
}
pub fn digest(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub pointer: String,
    pub content: Content,
    pub json: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "part", rename_all = "snake_case", deny_unknown_fields)]
pub enum Frame {
    Begin {
        template: Value,
        contents: Vec<Reference>,
    },
    Chunk {
        sha256: String,
        offset: u64,
        data: String,
    },
    End,
}
impl Frame {
    pub fn chunk(content: &Content, offset: u64, bytes: &[u8]) -> Self {
        Self::Chunk {
            sha256: content.sha256.clone(),
            offset,
            data: hex(bytes),
        }
    }
}

pub fn validate(value: &Value) -> Result<(), Error> {
    fn walk(value: &Value, depth: usize) -> Result<(), Error> {
        if depth > super::MAX_JSON_DEPTH {
            return Err(Error::Invalid);
        }
        match value {
            Value::String(s) if s.len() > TEXT_LIMIT => return Err(Error::TooLarge),
            Value::Array(rows) => {
                for row in rows {
                    walk(row, depth + 1)?;
                }
            }
            Value::Object(fields) => {
                for (key, row) in fields {
                    if key.len() > THRESHOLD {
                        return Err(Error::Invalid);
                    }
                    walk(row, depth + 1)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    walk(value, 0)
}

pub struct Plan {
    pub begin: Frame,
    pub bodies: Vec<Vec<u8>>,
}
impl Plan {
    pub fn new(mut value: Value) -> Result<Option<Self>, Error> {
        validate(&value)?;
        let mut contents = Vec::new();
        let mut bodies = Vec::new();
        fn extract(
            value: &mut Value,
            pointer: String,
            refs: &mut Vec<Reference>,
            bodies: &mut Vec<Vec<u8>>,
        ) {
            match value {
                Value::String(s) if s.len() > THRESHOLD => {
                    let bytes = std::mem::take(s).into_bytes();
                    refs.push(Reference {
                        pointer,
                        content: Content::of(&bytes),
                        json: false,
                    });
                    bodies.push(bytes);
                    *value = Value::Null;
                }
                Value::Array(rows) => {
                    for (i, row) in rows.iter_mut().enumerate() {
                        extract(row, format!("{pointer}/{i}"), refs, bodies);
                    }
                }
                Value::Object(fields) => {
                    for (key, row) in fields {
                        extract(
                            row,
                            format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1")),
                            refs,
                            bodies,
                        );
                    }
                }
                _ => {}
            }
        }
        extract(&mut value, String::new(), &mut contents, &mut bodies);
        let skeleton = serde_json::to_vec(&value)?;
        if contents.is_empty() && skeleton.len() <= THRESHOLD {
            return Ok(None);
        }
        if skeleton.len() > THRESHOLD {
            contents.insert(
                0,
                Reference {
                    pointer: String::new(),
                    content: Content::of(&skeleton),
                    json: true,
                },
            );
            bodies.insert(0, skeleton);
            value = Value::Null;
        }
        let total: usize = bodies.iter().map(Vec::len).sum();
        if total > TEXT_LIMIT || contents.len() > 64 {
            return Err(Error::Capacity);
        }
        Ok(Some(Self {
            begin: Frame::Begin {
                template: value,
                contents,
            },
            bodies,
        }))
    }
}

pub struct Verifier {
    content: Content,
    offset: u64,
    hash: Sha256,
}
impl Verifier {
    pub fn new(content: Content, limit: u64) -> Result<Self, Error> {
        content.validate(limit)?;
        Ok(Self {
            content,
            offset: 0,
            hash: Sha256::new(),
        })
    }
    pub fn push(&mut self, frame: Frame, sink: &mut impl Write) -> Result<(), Error> {
        let Frame::Chunk {
            sha256,
            offset,
            data,
        } = frame
        else {
            return Err(Error::Invalid);
        };
        if sha256 != self.content.sha256
            || offset != self.offset
            || data.is_empty()
            || data.len() > CHUNK_LEN * 2
            || data.len() % 2 != 0
        {
            return Err(Error::Invalid);
        }
        let mut bytes = Vec::with_capacity(data.len() / 2);
        for pair in data.as_bytes().chunks_exact(2) {
            fn nibble(b: u8) -> Result<u8, Error> {
                match b {
                    b'0'..=b'9' => Ok(b - b'0'),
                    b'a'..=b'f' => Ok(b - b'a' + 10),
                    _ => Err(Error::Invalid),
                }
            }
            bytes.push(nibble(pair[0])? * 16 + nibble(pair[1])?);
        }
        let next = self
            .offset
            .checked_add(bytes.len() as u64)
            .ok_or(Error::Invalid)?;
        if next > self.content.bytes {
            return Err(Error::Invalid);
        }
        self.hash.update(&bytes);
        sink.write_all(&bytes)?;
        self.offset = next;
        Ok(())
    }
    pub fn complete(&self) -> bool {
        self.offset == self.content.bytes
    }
    pub fn finish(self) -> Result<(), Error> {
        let hash = hex(&self.hash.finalize());
        if self.offset != self.content.bytes || hash != self.content.sha256 {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

pub struct Assembly {
    template: Value,
    contents: std::collections::VecDeque<Reference>,
    current: Option<Verifier>,
    bytes: Vec<u8>,
    reservation: Reservation,
    _transfer: Transfer,
}
impl Assembly {
    pub fn new(frame: Frame) -> Result<Self, Error> {
        let Frame::Begin { template, contents } = frame else {
            return Err(Error::Invalid);
        };
        if contents.is_empty()
            || contents.len() > 64
            || serde_json::to_vec(&template)?.len() > THRESHOLD
        {
            return Err(Error::Invalid);
        }
        validate(&template)?;
        let mut total = 0usize;
        let mut pointers = std::collections::BTreeSet::new();
        let staged_template = contents
            .first()
            .is_some_and(|reference| reference.json && reference.pointer.is_empty());
        for (index, reference) in contents.iter().enumerate() {
            reference.content.validate(TEXT_LIMIT as u64)?;
            if reference.content.bytes == 0
                || !pointers.insert(reference.pointer.clone())
                || reference.json && (index != 0 || !reference.pointer.is_empty())
                || !(staged_template && index > 0
                    || template
                        .pointer(&reference.pointer)
                        .is_some_and(Value::is_null))
            {
                return Err(Error::Invalid);
            }
            total = total
                .checked_add(reference.content.bytes as usize)
                .ok_or(Error::Capacity)?;
        }
        if total > TEXT_LIMIT {
            return Err(Error::Capacity);
        }
        Ok(Self {
            template,
            contents: contents.into(),
            current: None,
            bytes: Vec::new(),
            reservation: Reservation::new(total)?,
            _transfer: Transfer::new()?,
        })
    }
    pub fn push(&mut self, frame: Frame) -> Result<(), Error> {
        let reference = self.contents.front().ok_or(Error::Invalid)?;
        if self.current.is_none() {
            self.current = Some(Verifier::new(reference.content.clone(), TEXT_LIMIT as u64)?);
        }
        let verifier = self.current.as_mut().ok_or(Error::Invalid)?;
        verifier.push(frame, &mut self.bytes)?;
        if verifier.complete() {
            self.current.take().ok_or(Error::Invalid)?.finish()?;
            let reference = self.contents.pop_front().ok_or(Error::Invalid)?;
            let bytes = std::mem::take(&mut self.bytes);
            let value = if reference.json {
                let text = std::str::from_utf8(&bytes).map_err(|_| Error::Invalid)?;
                super::json::parse(text).map_err(|_| Error::Invalid)?
            } else {
                Value::String(String::from_utf8(bytes).map_err(|_| Error::Invalid)?)
            };
            let placeholder = self
                .template
                .pointer_mut(&reference.pointer)
                .ok_or(Error::Invalid)?;
            if !placeholder.is_null() {
                return Err(Error::Invalid);
            }
            *placeholder = value;
        }
        Ok(())
    }
    pub fn finish(self) -> Result<(Value, Reservation), Error> {
        if !self.contents.is_empty() || self.current.is_some() {
            return Err(Error::Invalid);
        }
        validate(&self.template)?;
        Ok((self.template, self.reservation))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_roundtrip_verifies_hash_and_utf8_ceiling() -> Result<(), Box<dyn std::error::Error>> {
        let value = serde_json::json!({"text":"λ".repeat(600_000)});
        let plan = Plan::new(value.clone())?.ok_or(Error::Invalid)?;
        let Frame::Begin { contents, .. } = &plan.begin else {
            return Err(Error::Invalid.into());
        };
        let descriptors = contents.clone();
        let mut assembly = Assembly::new(plan.begin)?;
        for (body, reference) in plan.bodies.iter().zip(descriptors) {
            for (i, bytes) in body.chunks(CHUNK_LEN).enumerate() {
                assembly.push(Frame::chunk(
                    &reference.content,
                    (i * CHUNK_LEN) as u64,
                    bytes,
                ))?;
            }
        }
        assert_eq!(assembly.finish()?.0, value);
        assert!(validate(&Value::String("x".repeat(TEXT_LIMIT + 1))).is_err());
        Ok(())
    }
    #[test]
    fn mixed_large_template_and_text_reassemble_before_use()
    -> Result<(), Box<dyn std::error::Error>> {
        let value =
            serde_json::json!({"text":"x".repeat(THRESHOLD + 1),"rows":vec!["metadata";70_000]});
        let plan = Plan::new(value.clone())?.ok_or(Error::Invalid)?;
        let Frame::Begin { contents, .. } = &plan.begin else {
            return Err(Error::Invalid.into());
        };
        let descriptors = contents.clone();
        assert_eq!(descriptors.len(), 2);
        let mut assembly = Assembly::new(plan.begin)?;
        for (body, reference) in plan.bodies.iter().zip(descriptors) {
            for (index, bytes) in body.chunks(CHUNK_LEN).enumerate() {
                assembly.push(Frame::chunk(
                    &reference.content,
                    (index * CHUNK_LEN) as u64,
                    bytes,
                ))?;
            }
        }
        assert_eq!(assembly.finish()?.0, value);
        Ok(())
    }

    #[test]
    fn declared_oversize_duplicate_references_and_invalid_utf8_are_refused()
    -> Result<(), Box<dyn std::error::Error>> {
        let body = [255u8];
        let reference = Reference {
            pointer: "/text".into(),
            content: Content::of(&body),
            json: false,
        };
        assert!(
            Assembly::new(Frame::Begin {
                template: serde_json::json!({"text":null}),
                contents: vec![reference.clone(), reference.clone()]
            })
            .is_err()
        );
        let mut oversized = reference.clone();
        oversized.content.bytes = TEXT_LIMIT as u64 + 1;
        assert!(
            Assembly::new(Frame::Begin {
                template: serde_json::json!({"text":null}),
                contents: vec![oversized]
            })
            .is_err()
        );
        let mut assembly = Assembly::new(Frame::Begin {
            template: serde_json::json!({"text":null}),
            contents: vec![reference.clone()],
        })?;
        assert!(
            assembly
                .push(Frame::chunk(&reference.content, 0, &body))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn corrupted_reordered_and_truncated_parts_are_rejected()
    -> Result<(), Box<dyn std::error::Error>> {
        let content = Content::of(b"abc");
        assert!(
            Verifier::new(content.clone(), 3)?
                .push(Frame::chunk(&content, 1, b"abc"), &mut Vec::new())
                .is_err()
        );
        let mut verifier = Verifier::new(content.clone(), 3)?;
        verifier.push(Frame::chunk(&content, 0, b"abd"), &mut Vec::new())?;
        assert!(verifier.finish().is_err());
        assert!(Verifier::new(content, 3)?.finish().is_err());
        Ok(())
    }
}
