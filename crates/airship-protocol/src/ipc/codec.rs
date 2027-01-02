use super::{MAX_FRAME_LEN, PROTOCOL, Record, json};
use std::{
    fmt,
    io::{self, Read, Write},
};

#[derive(Debug)]
pub enum DecodeError {
    ZeroLength,
    FrameTooLarge { length: u32 },
    InvalidUtf8,
    NestingTooDeep,
    DuplicateKey,
    UnsupportedVersion,
    UnknownKind,
    AuthorityField { field: String },
    UnknownRequestField { field: String },
    InvalidJson(serde_json::Error),
    InvalidRecord(serde_json::Error),
    TruncatedFrame,
    DecoderFailed,
    Io(io::Error),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroLength => f.write_str("zero-length IPC frame"),
            Self::FrameTooLarge { length } => write!(f, "IPC frame length {length} exceeds limit"),
            Self::InvalidUtf8 => f.write_str("IPC payload is not UTF-8"),
            Self::NestingTooDeep => f.write_str("IPC JSON nesting exceeds limit"),
            Self::DuplicateKey => f.write_str("duplicate IPC JSON object key"),
            Self::UnsupportedVersion => f.write_str("unsupported IPC protocol version"),
            Self::UnknownKind => f.write_str("unknown IPC record kind"),
            Self::AuthorityField { field } => write!(f, "rejected authority field: {field}"),
            Self::UnknownRequestField { field } => {
                write!(f, "unknown request header field: {field}")
            }
            Self::InvalidJson(error) => write!(f, "invalid IPC JSON: {error}"),
            Self::InvalidRecord(error) => write!(f, "invalid IPC record: {error}"),
            Self::TruncatedFrame => f.write_str("truncated IPC frame"),
            Self::DecoderFailed => f.write_str("IPC decoder already failed"),
            Self::Io(error) => write!(f, "IPC read failed: {error}"),
        }
    }
}

impl std::error::Error for DecodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidJson(error) | Self::InvalidRecord(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

pub fn decode_payload(payload: &[u8]) -> Result<Record, DecodeError> {
    check_length(payload.len() as u64)?;
    let text = std::str::from_utf8(payload).map_err(|_| DecodeError::InvalidUtf8)?;
    let value = json::parse(text)?;
    decode_value(value)
}

pub fn decode_value(value: serde_json::Value) -> Result<Record, DecodeError> {
    super::bulk::validate(&value).map_err(|_| DecodeError::NestingTooDeep)?;
    if value.get("protocol").and_then(|value| value.as_str()) != Some(PROTOCOL) {
        return Err(DecodeError::UnsupportedVersion);
    }
    let kind = value.get("kind").and_then(|value| value.as_str());
    match kind {
        Some(
            "upload_request" | "upload_ready" | "bulk" | "hello" | "request" | "provider_execution"
            | "accepted" | "reply" | "subscribe" | "snapshot_begin" | "snapshot_chunk"
            | "snapshot_end" | "event" | "caught_up" | "cancel" | "resync_required",
        ) => {}
        _ => return Err(DecodeError::UnknownKind),
    }
    if let Some(fields) = value.as_object() {
        for field in [
            "caller",
            "operator_identity",
            "pid",
            "unit",
            "caps",
            "forwarded",
        ] {
            if fields.contains_key(field) {
                return Err(DecodeError::AuthorityField {
                    field: field.into(),
                });
            }
        }
        if kind == Some("request") {
            for field in fields.keys() {
                if ![
                    "protocol",
                    "kind",
                    "id",
                    "generation",
                    "request_key",
                    "timeout_ms",
                    "invocation",
                    "secret_input",
                ]
                .contains(&field.as_str())
                {
                    return Err(DecodeError::UnknownRequestField {
                        field: field.clone(),
                    });
                }
            }
        }
    }
    serde_json::from_value(value).map_err(DecodeError::InvalidRecord)
}

fn check_length(length: u64) -> Result<usize, DecodeError> {
    if length == 0 {
        return Err(DecodeError::ZeroLength);
    }
    if length > MAX_FRAME_LEN as u64 {
        return Err(DecodeError::FrameTooLarge {
            length: u32::try_from(length).unwrap_or(u32::MAX),
        });
    }
    Ok(length as usize)
}

#[derive(Debug)]
pub enum EncodeError {
    FrameTooLarge,
    Json(serde_json::Error),
    InvalidRecord(DecodeError),
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameTooLarge => f.write_str("encoded IPC frame exceeds limit"),
            Self::Json(error) => write!(f, "IPC encoding failed: {error}"),
            Self::InvalidRecord(error) => write!(f, "IPC encoding rejected: {error}"),
        }
    }
}

impl std::error::Error for EncodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            Self::InvalidRecord(error) => Some(error),
            Self::FrameTooLarge => None,
        }
    }
}

struct BoundedOutput {
    bytes: Vec<u8>,
    exceeded: bool,
}

impl Write for BoundedOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_FRAME_LEN + 4 - self.bytes.len() {
            self.exceeded = true;
            return Err(io::Error::other("IPC frame limit exceeded"));
        }
        let length = self.bytes.len() + bytes.len();
        if length > self.bytes.capacity() {
            let capacity = length.max(self.bytes.capacity() * 2).min(MAX_FRAME_LEN + 4);
            self.bytes.reserve_exact(capacity - self.bytes.len());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn encode(record: &Record) -> Result<Vec<u8>, EncodeError> {
    let mut output = BoundedOutput {
        bytes: Vec::with_capacity(256),
        exceeded: false,
    };
    output.bytes.extend_from_slice(&[0; 4]);
    if let Err(error) = serde_json::to_writer(&mut output, record) {
        return Err(if output.exceeded {
            EncodeError::FrameTooLarge
        } else {
            EncodeError::Json(error)
        });
    }
    decode_payload(&output.bytes[4..]).map_err(EncodeError::InvalidRecord)?;
    let length = (output.bytes.len() - 4) as u32;
    output.bytes[..4].copy_from_slice(&length.to_be_bytes());
    Ok(output.bytes)
}

#[derive(Default)]
pub struct FrameDecoder {
    header: [u8; 4],
    header_len: usize,
    payload: Vec<u8>,
    expected: Option<usize>,
    failed: bool,
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn buffered_len(&self) -> usize {
        self.header_len + self.payload.len()
    }
    pub fn payload_capacity(&self) -> usize {
        self.payload.capacity()
    }

    fn needed(&self) -> usize {
        self.expected
            .map_or(4 - self.header_len, |length| length - self.payload.len())
    }

    pub fn push(&mut self, input: &[u8]) -> Result<(usize, Option<Record>), DecodeError> {
        if self.failed {
            return Err(DecodeError::DecoderFailed);
        }
        match self.consume(input) {
            Ok(result) => Ok(result),
            Err(error) => {
                self.failed = true;
                self.payload = Vec::new();
                Err(error)
            }
        }
    }

    fn consume(&mut self, mut input: &[u8]) -> Result<(usize, Option<Record>), DecodeError> {
        let initial = input.len();
        if self.expected.is_none() {
            let count = input.len().min(4 - self.header_len);
            self.header[self.header_len..self.header_len + count].copy_from_slice(&input[..count]);
            self.header_len += count;
            input = &input[count..];
            if self.header_len != 4 {
                return Ok((count, None));
            }
            let length = check_length(u64::from(u32::from_be_bytes(self.header)))?;
            self.expected = Some(length);
            if self.payload.capacity() < length {
                self.payload = Vec::with_capacity(length);
            }
        }
        let count = input.len().min(self.needed());
        self.payload.extend_from_slice(&input[..count]);
        if self.needed() != 0 {
            return Ok((initial - input.len() + count, None));
        }
        let record = decode_payload(&self.payload)?;
        self.header_len = 0;
        self.expected = None;
        self.payload.clear();
        Ok((initial - input.len() + count, Some(record)))
    }

    pub fn finish(&mut self) -> Result<(), DecodeError> {
        if self.failed {
            return Err(DecodeError::DecoderFailed);
        }
        if self.header_len != 0 {
            self.failed = true;
            self.payload = Vec::new();
            return Err(DecodeError::TruncatedFrame);
        }
        Ok(())
    }
}

pub struct FrameReader<R> {
    reader: R,
    decoder: FrameDecoder,
    buffer: [u8; 8192],
    start: usize,
    end: usize,
}

impl<R: Read> FrameReader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            decoder: FrameDecoder::new(),
            buffer: [0; 8192],
            start: 0,
            end: 0,
        }
    }
    pub fn into_inner(self) -> R {
        self.reader
    }

    pub fn read_record(&mut self) -> Result<Option<Record>, DecodeError> {
        if self.decoder.failed {
            return Err(DecodeError::DecoderFailed);
        }
        loop {
            if self.start == self.end {
                let count = if self.decoder.expected.is_none() {
                    self.decoder.needed()
                } else {
                    self.buffer.len()
                };
                let read = match self.reader.read(&mut self.buffer[..count]) {
                    Ok(read) => read,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        self.decoder.failed = true;
                        return Err(DecodeError::Io(error));
                    }
                };
                if read == 0 {
                    self.decoder.finish()?;
                    return Ok(None);
                }
                self.start = 0;
                self.end = read;
            }
            let (used, record) = self.decoder.push(&self.buffer[self.start..self.end])?;
            self.start += used;
            if record.is_some() {
                return Ok(record);
            }
        }
    }
}

pub fn decode_authenticated_payload(payload: &[u8]) -> Result<super::ChannelRecord, DecodeError> {
    check_length(payload.len() as u64)?;
    let text = std::str::from_utf8(payload).map_err(|_| DecodeError::InvalidUtf8)?;
    let value = json::parse(text)?;
    decode_authenticated_value(value)
}

pub fn decode_authenticated_value(
    value: serde_json::Value,
) -> Result<super::ChannelRecord, DecodeError> {
    super::bulk::validate(&value).map_err(|_| DecodeError::NestingTooDeep)?;
    if value.get("protocol").and_then(|value| value.as_str()) != Some(PROTOCOL) {
        return Err(DecodeError::UnsupportedVersion);
    }
    let fields = value.as_object().ok_or(DecodeError::UnknownKind)?;
    let allowed: &[&str] = match value.get("kind").and_then(|value| value.as_str()) {
        Some("upload_request") => &["protocol", "kind", "request", "content"],
        Some("upload_ready") => &["protocol", "kind", "sequence"],
        Some("bulk") => &["protocol", "kind", "frame"],
        Some("channel_ready" | "channel_capacity" | "ping" | "pong") => &["protocol", "kind"],
        Some("channel_hello") => &[
            "session",
            "protocol",
            "kind",
            "binding",
            "supported_minor",
            "capabilities",
        ],
        Some("delegated_request") => &["protocol", "kind", "request"],
        Some("delegated_reply") => &["protocol", "kind", "sequence", "response"],
        _ => return Err(DecodeError::UnknownKind),
    };
    for field in fields.keys() {
        if !allowed.contains(&field.as_str()) {
            return Err(DecodeError::UnknownRequestField {
                field: field.clone(),
            });
        }
    }
    serde_json::from_value(value).map_err(DecodeError::InvalidRecord)
}

pub fn encode_authenticated(record: &super::ChannelRecord) -> Result<Vec<u8>, EncodeError> {
    let mut output = BoundedOutput {
        bytes: vec![0; 4],
        exceeded: false,
    };
    if let Err(error) = serde_json::to_writer(&mut output, record) {
        return Err(if output.exceeded {
            EncodeError::FrameTooLarge
        } else {
            EncodeError::Json(error)
        });
    }
    decode_authenticated_payload(&output.bytes[4..]).map_err(EncodeError::InvalidRecord)?;
    let length = (output.bytes.len() - 4) as u32;
    output.bytes[..4].copy_from_slice(&length.to_be_bytes());
    Ok(output.bytes)
}
