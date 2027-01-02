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
    CallerBinding, ChannelBinding, ChannelMessage, ChannelPurpose, ChannelRecord, ChannelSession,
    DelegatedPrincipal, DelegatedRequest, DelegatedRestrictions, DelegatedServedUnit, Endpoint,
    HostHome, MoveJobScope, ProcessStart, TargetScope,
};

pub use codec::{decode_authenticated_value, decode_value};

pub const CHANNEL_MINORS: &[u32] = &[0];
pub const STATUS_HEARTBEAT: &str = "status-heartbeat-v1";
pub const CHANNEL_LIVENESS: &str = "channel-liveness-v1";
pub const CHANNEL_CAPABILITIES: &[&str] = &[
    "delegation-v1",
    "multiplex-v1",
    "bulk-v1",
    "move-preflight-v1",
    STATUS_HEARTBEAT,
    CHANNEL_LIVENESS,
];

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
    fn negotiated_hello_passes_authenticated_codec() -> Result<(), Box<dyn std::error::Error>> {
        let endpoint = |host: &str| Endpoint {
            identity: HostHome {
                host: host.into(),
                home: format!("/fixture/{host}"),
            },
            generation: "fixture-generation".into(),
        };
        let record = ChannelRecord::new(ChannelMessage::ChannelHello {
            binding: ChannelBinding {
                origin: endpoint("box-a"),
                destination: endpoint("box-b"),
                connection_id: "a".repeat(32),
                minor: 0,
            },
            supported_minor: CHANNEL_MINORS.to_vec(),
            session: None,
            capabilities: CHANNEL_CAPABILITIES
                .iter()
                .map(|value| (*value).into())
                .collect(),
        });
        let bytes = encode_authenticated(&record)?;
        assert_eq!(decode_authenticated_payload(&bytes[4..])?, record);
        Ok(())
    }

    #[test]
    fn unknown_channel_frames_are_rejected() {
        assert!(matches!(
            decode_authenticated_value(serde_json::json!({"protocol": PROTOCOL, "kind": "future"})),
            Err(DecodeError::UnknownKind)
        ));
    }

    #[test]
    fn move_preflight_capability_is_negotiated_without_breaking_older_peers() {
        let offered = vec![
            "delegation-v1".into(),
            "multiplex-v1".into(),
            "move-preflight-v1".into(),
        ];
        assert!(
            negotiate_channel(&[0], &offered).is_some_and(|(_, capabilities)| capabilities
                .iter()
                .any(|capability| capability == "move-preflight-v1"))
        );
        assert_eq!(
            negotiate_channel(&[0], &["delegation-v1".into()]),
            Some((0, vec!["delegation-v1".into()]))
        );
    }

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
