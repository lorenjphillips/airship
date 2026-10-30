pub mod bulk;
mod codec;
mod delegation;
mod json;
mod records;

pub use codec::{DecodeError, EncodeError, FrameDecoder, FrameReader, decode_payload, encode};
pub use records::{
    Cursor, InvalidOperationId, Invocation, MAX_SECRET_INPUT, Message, OperationId, Protocol,
    Record, RequestKey, SecretInput,
};

pub const PROTOCOL: &str = "airship-service/1";
pub const MAX_FRAME_LEN: usize = 1024 * 1024;
pub const MAX_JSON_DEPTH: usize = 64;

pub use codec::{decode_authenticated_payload, encode_authenticated};
pub use delegation::{
    CallerBinding, ChannelBinding, ChannelMessage, ChannelRecord, DelegatedPrincipal,
    DelegatedRequest, DelegatedRestrictions, DelegatedServedUnit, Endpoint, HostHome, MoveJobScope,
    ProcessStart, TargetScope,
};

pub use codec::{decode_authenticated_value, decode_value};
