mod codec;
mod json;
mod records;

pub use codec::{DecodeError, EncodeError, FrameDecoder, FrameReader, decode_payload, encode};
pub use records::{
    Cursor, InvalidOperationId, Invocation, Message, OperationId, Protocol, Record, RequestKey,
};

pub const PROTOCOL: &str = "airship-service/1";
pub const MAX_FRAME_LEN: usize = 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;
