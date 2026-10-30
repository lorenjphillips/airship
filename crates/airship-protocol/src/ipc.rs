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

pub const CHANNEL_MINORS: &[u32] = &[0];
pub const CHANNEL_CAPABILITIES: &[&str] = &["delegation-v1", "multiplex-v1", "bulk-v1"];

pub fn negotiate_channel(minors: &[u32], capabilities: &[String]) -> Option<(u32, Vec<String>)> {
    let minor = CHANNEL_MINORS
        .iter()
        .copied()
        .filter(|minor| minors.contains(minor))
        .max()?;
    let capabilities: Vec<String> = CHANNEL_CAPABILITIES
        .iter()
        .filter(|capability| capabilities.iter().any(|offered| offered == **capability))
        .map(|capability| (*capability).into())
        .collect();
    capabilities
        .iter()
        .any(|capability| capability == "delegation-v1")
        .then_some((minor, capabilities))
}

#[cfg(test)]
mod negotiation_tests {
    use super::*;

    #[test]
    fn intersects_versions_and_capabilities() {
        assert_eq!(
            negotiate_channel(
                &[9, 0],
                &[
                    "future".into(),
                    "multiplex-v1".into(),
                    "delegation-v1".into()
                ]
            ),
            Some((0, vec!["delegation-v1".into(), "multiplex-v1".into()]))
        );
        assert!(negotiate_channel(&[9], &["delegation-v1".into()]).is_none());
        assert!(negotiate_channel(&[0], &["multiplex-v1".into()]).is_none());
    }
}
