use super::*;
use crate::{
    identity::{
        self, BoundaryProcess, CallerUnverified, Coverage, ManagedRoot, ManagedRoots,
        NativeStartIdentity, PeerCredentials, ProcessIdentity, ProcessInspector, ProcessSnapshot,
        PublicProcessIdentity, Restrictions, VerifiedCaller,
    },
    paths::Paths,
};
use airship_protocol::{
    CommandId,
    ipc::{
        self, CallerBinding, DelegatedPrincipal, DelegatedRequest, DelegatedRestrictions, Endpoint,
        HostHome, Invocation, Message, ProcessStart, RequestKey, TargetScope,
    },
    public::Envelope,
};
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::io::{AsyncWriteExt, DuplexStream};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Homes {
    root: PathBuf,
    a: Arc<ServiceIdentity>,
    b: Arc<ServiceIdentity>,
    ta: TrustStore,
    tb: TrustStore,
}
impl Homes {
    fn new() -> TestResult<Self> {
        let fixture = PathBuf::from(
            std::env::var_os("AIRSHIP_HOME").ok_or("contained AIRSHIP_HOME required")?,
        );
        if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1")
            || !fixture
                .components()
                .any(|part| part.as_os_str().to_string_lossy().starts_with("as-safe-"))
        {
            return Err("contained transport fixture required".into());
        }
        let root = fixture.join(format!("transport-{}", crate::operations::random_hex(8)?));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let uid = fs::metadata(&root)?.uid();
        let a = Arc::new(ServiceIdentity::generate(
            &Paths::resolve(&root.join("a"), uid)?,
            "box-a",
            "generation-a",
        )?);
        let b = Arc::new(ServiceIdentity::generate(
            &Paths::resolve(&root.join("b"), uid)?,
            "box-b",
            "generation-b",
        )?);
        let ta = TrustStore::new(&a);
        let tb = TrustStore::new(&b);
        ta.enroll(Enrollment {
            endpoint: b.endpoint().clone(),
            certificate: b.certificate(),
        })?;
        tb.enroll(Enrollment {
            endpoint: a.endpoint().clone(),
            certificate: a.certificate(),
        })?;
        Ok(Self { root, a, b, ta, tb })
    }
    async fn pair(
        &self,
    ) -> TestResult<(
        AuthenticatedChannel<DuplexStream>,
        AuthenticatedChannel<DuplexStream>,
    )> {
        self.pair_with_pool(ChannelPool::new()).await
    }
    async fn pair_with_pool(
        &self,
        pool: ChannelPool,
    ) -> TestResult<(
        AuthenticatedChannel<DuplexStream>,
        AuthenticatedChannel<DuplexStream>,
    )> {
        let (a, b) = tokio::io::duplex(65536);
        let id = self.b.clone();
        let trust = self.tb.clone();

        let task = tokio::spawn(async move {
            AuthenticatedChannel::accept_enrolled(b, &id, &trust, &pool).await
        });
        let client = AuthenticatedChannel::connect(
            a,
            &self.a,
            &self.ta,
            &self.b.endpoint().identity,
            &ChannelPool::new(),
        )
        .await?;
        Ok((client, task.await??))
    }
}
impl Drop for Homes {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn run(future: impl std::future::Future<Output = TestResult>) -> TestResult {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async { tokio::time::timeout(Duration::from_secs(25), future).await? })
}

struct Inspector;
fn process() -> ProcessIdentity {
    ProcessIdentity {
        boot_id: "synthetic-boot".into(),
        pid: 20,
        uid: 501,
        start: NativeStartIdentity::LinuxTicks(10),
    }
}
impl ProcessInspector for Inspector {
    fn inspect(&self, pid: u32) -> io::Result<ProcessSnapshot> {
        if pid != 20 {
            return Err(io::Error::other("missing synthetic PID"));
        }
        Ok(ProcessSnapshot {
            identity: process(),
            parent_pid: 1,
            gid: 501,
            executable: Some("/fixture/caller".into()),
        })
    }
    fn inspect_boundary(&self, pid: u32) -> io::Result<BoundaryProcess> {
        let identity = if pid == 20 {
            PublicProcessIdentity::from(&process())
        } else {
            PublicProcessIdentity {
                boot_id: "synthetic-boot".into(),
                pid,
                uid: 0,
            }
        };
        Ok(BoundaryProcess {
            identity,
            parent_pid: if pid == 20 { 1 } else { 0 },
            command: "fixture".into(),
            executable: Some("/fixture/caller".into()),
        })
    }
}
fn caller(unit: bool) -> std::result::Result<VerifiedCaller, CallerUnverified> {
    let roots = if unit {
        vec![ManagedRoot {
            process: process(),
            unit_id: "unit-a".into(),
            launch_id: "launch-a".into(),
            restrictions: Restrictions {
                capabilities: Some(["status".into(), "ask".into()].into()),
                oneshot: false,
                read_only: true,
            },
            known_descendants: vec![],
        }]
    } else {
        vec![]
    };
    identity::verify_local(
        PeerCredentials {
            uid: 501,
            gid: 501,
            pid: Some(20),
        },
        &Inspector,
        &ManagedRoots {
            origin_host: "box-a",
            owner_uid: 501,
            roots: &roots,
        },
    )
}
fn invocation() -> Invocation {
    Invocation {
        command: CommandId::Status,
        arguments: Default::default(),
        options: Default::default(),
    }
}
fn record(
    channel: &AuthenticatedChannel<DuplexStream>,
    sequence: u64,
) -> TestResult<DelegatedRequest> {
    let mut record = DelegatedRequest {
        binding: channel.binding().clone(),
        sequence,
        scope: TargetScope {
            host: "box-b".into(),
            unit: None,
        },
        remaining_ms: 30000,
        hop_count: 1,
        caller: CallerBinding {
            principal: DelegatedPrincipal::External {
                origin_host: "box-a".into(),
                boot_id: "synthetic-boot".into(),
                pid: 20,
                uid: 501,
                start: ProcessStart::Linux { ticks: 10 },
            },
            restrictions: DelegatedRestrictions::default(),
            evidence_digest: "a".repeat(64),
            policy_revision: 0,
        },
        request_key: RequestKey {
            random: "b".repeat(32),
            issued_at: 1,
        },
        invocation: invocation(),
        body: None,
        request_hash: String::new(),
    };
    record.request_hash = request_hash(&record)?;
    Ok(record)
}

#[test]
#[ignore = "requires contained cargo xtask test-transport"]
fn mutual_auth_forward_preserves_local_principal_and_restrictions() -> TestResult {
    run(async {
        let homes = Homes::new()?;
        let other = ServiceIdentity::generate(
            &Paths::resolve(&homes.root.join("other"), fs::metadata(&homes.root)?.uid())?,
            "box-0",
            "generation-other",
        )?;
        homes.tb.enroll(Enrollment {
            endpoint: other.endpoint().clone(),
            certificate: other.certificate(),
        })?;
        {
            let (_origin, _destination) = homes.pair().await?;
        }
        let name = match server_name(&other.endpoint().identity)? {
            rustls::pki_types::ServerName::DnsName(name) => name.as_ref().to_owned(),
            _ => return Err("DNS expected".into()),
        };
        let mut params = rcgen::CertificateParams::new(vec![name])?;
        params.not_before = rcgen::date_time_ymd(2000, 1, 1);
        params.not_after = (std::time::SystemTime::now() + Duration::from_secs(2)).into();
        params.extended_key_usages = vec![
            rcgen::ExtendedKeyUsagePurpose::ServerAuth,
            rcgen::ExtendedKeyUsagePurpose::ClientAuth,
        ];
        let cert = params.self_signed(&rcgen::KeyPair::generate()?)?;
        homes.tb.enroll(Enrollment {
            endpoint: other.endpoint().clone(),
            certificate: cert.der().to_vec(),
        })?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while super::identity::verify_certificate(cert.der(), &other.endpoint().identity).is_ok() {
            if Instant::now() >= deadline {
                return Err("short-lived enrollment did not expire".into());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (_origin, _destination) = homes.pair().await?;
        homes.tb.revoke(&other.endpoint().identity)?;
        let (_origin, _destination) = homes.pair().await?;
        for unit in [false, true] {
            let (mut origin, mut destination) = homes.pair().await?;
            let local = caller(unit)?;
            assert_eq!(local.evidence()?.coverage, Coverage::Complete);
            let expected = local.principal().clone();
            let expected_restrictions = local.restrictions().clone();
            let task = tokio::spawn(async move {
                let admitted = destination.receive_request().await?;
                assert_eq!(
                    admitted.request().body.as_deref(),
                    Some("{\"settings\":{\"label\":\"synthetic λ\"}}\n")
                );
                let mut delegated = identity::verify_delegate(&admitted, &Restrictions::default())?;
                assert_eq!(delegated.principal(), &expected);
                assert_eq!(delegated.restrictions(), &expected_restrictions);
                delegated.revalidate(
                    &Inspector,
                    &ManagedRoots {
                        origin_host: "box-b",
                        owner_uid: 999,
                        roots: &[],
                    },
                )?;
                assert!(delegated.delegation_binding("box-b", 0).is_err());
                let response = Message::Reply {
                    id: admitted.request().request_key.random.clone(),
                    exit: 0,
                    envelope: Envelope::success("status", "box-b", serde_json::json!({"hosts":[]})),
                    operation_id: None,
                };
                destination.respond(&admitted, response).await?;
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
            });
            let response = origin
                .forward(
                    ForwardRequest {
                        invocation: invocation(),
                        body: Some("{\"settings\":{\"label\":\"synthetic λ\"}}\n".into()),
                        request_key: RequestKey {
                            random: "b".repeat(32),
                            issued_at: 1,
                        },
                        scope: TargetScope {
                            host: "box-b".into(),
                            unit: None,
                        },
                        remaining: Duration::from_secs(5),
                        policy_revision: 0,
                    },
                    &local,
                )
                .await?;
            assert!(matches!(response, Message::Reply { exit: 0, .. }));
            task.await??;
        }
        let (mut origin, mut destination) = homes.pair().await?;
        let task = tokio::spawn(async move {
            let _accepted = destination.receive_request().await?;
            Ok::<_, Error>(())
        });
        let failure = origin
            .forward(
                ForwardRequest {
                    invocation: invocation(),
                    body: None,
                    request_key: RequestKey {
                        random: "e".repeat(32),
                        issued_at: 1,
                    },
                    scope: TargetScope {
                        host: "box-b".into(),
                        unit: None,
                    },
                    remaining: Duration::from_secs(5),
                    policy_revision: 0,
                },
                &caller(false)?,
            )
            .await;
        assert!(matches!(failure, Err(Error::OutcomeUnknown)));
        task.await??;
        Ok(())
    })
}

#[test]
#[ignore = "requires contained cargo xtask test-transport"]
fn replay_reorder_binding_generation_scope_and_hash_refused() -> TestResult {
    run(async {
        let homes = Homes::new()?;
        let (first, _first_peer) = homes.pair().await?;
        let (second, _second_peer) = homes.pair().await?;
        let original = record(&first, 1)?;
        let mut retry = record(&second, 9)?;
        retry.remaining_ms = 100;
        retry.request_key.random = "f".repeat(32);
        retry.request_key.issued_at = 2;
        retry.caller.evidence_digest = "e".repeat(64);
        assert_ne!(
            first.binding().connection_id,
            second.binding().connection_id
        );
        assert_eq!(request_hash(&original)?, request_hash(&retry)?);
        retry
            .invocation
            .arguments
            .insert("brief".into(), true.into());
        assert_ne!(request_hash(&original)?, request_hash(&retry)?);
        for fault in 0..10 {
            let (origin, mut destination) = homes.pair().await?;
            let mut request = record(&origin, 1)?;
            match fault {
                0 => {
                    destination.admit(request.clone())?;
                }
                1 => request.sequence = 2,
                2 => request.binding.connection_id = "c".repeat(32),
                3 => request.binding.destination.identity.host = "box-c".into(),
                4 => request.binding.destination.generation = "stale".into(),
                5 => request.binding.origin.generation = "stale".into(),
                6 => request.scope.host = "box-c".into(),
                7 => request.request_hash = "d".repeat(64),
                8 => request.hop_count = 2,
                _ => request.remaining_ms = 30001,
            }
            let error = destination.admit(request).err().ok_or("fault admitted")?;
            if fault <= 1 {
                assert!(matches!(error, Error::Replay));
            }
            if fault == 4 || fault == 5 {
                assert_eq!(error.code(), "idempotency_conflict");
            }
            assert!(destination.authority().revalidate().is_err());
        }
        for (command, millis, accepted) in [
            (CommandId::Move, 180000, true),
            (CommandId::MoveResume, 180001, false),
            (CommandId::Status, 30001, false),
        ] {
            let (origin, mut destination) = homes.pair().await?;
            let mut request = record(&origin, 1)?;
            request.invocation.command = command;
            request.remaining_ms = millis;
            request.request_hash = request_hash(&request)?;
            assert_eq!(destination.admit(request).is_ok(), accepted);
        }
        let (mut origin, mut destination) = homes.pair().await?;
        let task = tokio::spawn(async move {
            let admitted = destination.receive_request().await?;
            assert!(admitted.request().remaining_ms > 120000);
            destination
                .respond(
                    &admitted,
                    Message::Reply {
                        id: admitted.request().request_key.random.clone(),
                        exit: 0,
                        envelope: Envelope::success(
                            "move",
                            "box-b",
                            serde_json::json!({"move_id":"fixture-move","outcome":"moved"}),
                        ),
                        operation_id: None,
                    },
                )
                .await
        });
        origin
            .forward(
                ForwardRequest {
                    invocation: Invocation {
                        command: CommandId::Move,
                        ..invocation()
                    },
                    body: None,
                    request_key: RequestKey {
                        random: "c".repeat(32),
                        issued_at: 1,
                    },
                    scope: TargetScope {
                        host: "box-b".into(),
                        unit: None,
                    },
                    remaining: Duration::from_secs(180),
                    policy_revision: 0,
                },
                &caller(false)?,
            )
            .await?;
        task.await??;
        Ok(())
    })
}

#[test]
#[ignore = "requires contained cargo xtask test-transport"]
fn delegated_body_hash_bounds_and_local_refusal() -> TestResult {
    run(async {
        let homes = Homes::new()?;
        let (mut origin, mut destination) = homes.pair().await?;
        let mut request = record(&origin, 1)?;
        let absent_hash = request_hash(&request)?;
        request.body = Some(String::new());
        assert_ne!(absent_hash, request_hash(&request)?);
        request.body = Some("{\"self\":\"box-b\"}".into());
        request.request_hash = request_hash(&request)?;
        let encoded = ipc::encode_authenticated(&ipc::ChannelRecord::new(
            ipc::ChannelMessage::DelegatedRequest {
                request: Box::new(request.clone()),
            },
        ))?;
        let decoded = ipc::decode_authenticated_payload(&encoded[4..])?;
        assert!(
            matches!(decoded.message, ipc::ChannelMessage::DelegatedRequest { request: decoded } if *decoded == request)
        );
        request.body = Some("{\"self\":\"box-c\"}".into());
        assert!(matches!(destination.admit(request), Err(Error::Delegation)));

        let mut request = record(&origin, 1)?;
        let mut low = 0;
        let mut high = ipc::MAX_FRAME_LEN;
        while low < high {
            let length = low + (high - low).div_ceil(2);
            request.body = Some("x".repeat(length));
            if request_hash(&request).is_ok() {
                low = length;
            } else {
                high = length - 1;
            }
        }
        request.body = Some("x".repeat(low));
        request.request_hash = request_hash(&request)?;
        assert!(
            ipc::encode_authenticated(&ipc::ChannelRecord::new(
                ipc::ChannelMessage::DelegatedRequest {
                    request: Box::new(request.clone())
                },
            ))
            .is_err()
        );
        for body in [
            request.body.take(),
            Some("x".repeat(ipc::MAX_FRAME_LEN + 1)),
            Some("\"".repeat(ipc::MAX_FRAME_LEN / 2)),
        ] {
            request.body = body;
            request.request_hash = request_hash(&request)?;
            assert!(
                ipc::bulk::Plan::new(serde_json::to_value(ipc::ChannelRecord::new(
                    ipc::ChannelMessage::DelegatedRequest {
                        request: Box::new(request.clone()),
                    },
                ))?)?
                .is_some()
            );
        }
        for body in [
            "x".repeat(ipc::bulk::TEXT_LIMIT + 1),
            "λ".repeat(ipc::bulk::TEXT_LIMIT / 2 + 1),
            "\"".repeat(ipc::bulk::TEXT_LIMIT + 1),
        ] {
            let result = origin
                .forward(
                    ForwardRequest {
                        invocation: invocation(),
                        body: Some(body),
                        request_key: request.request_key.clone(),
                        scope: request.scope.clone(),
                        remaining: Duration::from_secs(5),
                        policy_revision: 0,
                    },
                    &caller(false)?,
                )
                .await;
            assert!(matches!(result, Err(Error::Codec)));
            origin.authority().revalidate()?;
        }

        let (mut origin, mut destination) = homes.pair().await?;
        let request = record(&origin, 1)?;
        let task = tokio::spawn(async move {
            let admitted = destination.receive_request().await?;
            assert_eq!(admitted.request().sequence, 1);
            assert_eq!(admitted.request().body.as_deref(), Some("{}\n"));
            let envelope = Envelope::success("status", "box-b", serde_json::json!({"hosts":[]}));
            destination
                .respond(
                    &admitted,
                    Message::Reply {
                        id: admitted.request().request_key.random.clone(),
                        exit: envelope.exit_code(),
                        envelope,
                        operation_id: None,
                    },
                )
                .await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        });
        assert!(matches!(
            origin
                .forward(
                    ForwardRequest {
                        invocation: invocation(),
                        body: Some("x".repeat(ipc::bulk::TEXT_LIMIT + 1)),
                        request_key: request.request_key.clone(),
                        scope: request.scope.clone(),
                        remaining: Duration::from_secs(5),
                        policy_revision: 0,
                    },
                    &caller(false)?
                )
                .await,
            Err(Error::Codec)
        ));
        origin
            .forward(
                ForwardRequest {
                    invocation: invocation(),
                    body: Some("{}\n".into()),
                    request_key: request.request_key,
                    scope: request.scope,
                    remaining: Duration::from_secs(5),
                    policy_revision: 0,
                },
                &caller(false)?,
            )
            .await?;
        task.await??;

        for body in [serde_json::Value::Null, serde_json::json!("{}\n")] {
            let local = serde_json::json!({
                "protocol": ipc::PROTOCOL, "kind": "request", "id": "body", "generation": "generation-a",
                "timeout_ms": 30000, "invocation": invocation(), "body": body,
            });
            assert!(matches!(ipc::decode_payload(&serde_json::to_vec(&local)?),
                Err(ipc::DecodeError::UnknownRequestField { field }) if field == "body"));
        }
        Ok(())
    })
}

#[test]
#[ignore = "requires contained cargo xtask test-transport"]
fn cross_origin_and_unknown_fields_cannot_construct_authority() -> TestResult {
    run(async {
        let homes = Homes::new()?;
        let (origin, mut destination) = homes.pair().await?;
        let mut request = record(&origin, 1)?;
        request.caller.principal = DelegatedPrincipal::Unit {
            served_unit: None,
            origin_host: "box-c".into(),
            unit_id: "unit-a".into(),
            launch_id: "launch-a".into(),
        };
        request.request_hash = request_hash(&request)?;
        assert!(destination.admit(request).is_err());
        let request = record(&origin, 2)?;
        let bytes = ipc::encode_authenticated(&ipc::ChannelRecord::new(
            ipc::ChannelMessage::DelegatedRequest {
                request: Box::new(request),
            },
        ))?;
        assert!(ipc::decode_payload(&bytes[4..]).is_err());
        let socket = std::env::temp_dir().join(format!("s{}", crate::operations::random_hex(4)?));
        let listener = std::os::unix::net::UnixListener::bind(&socket)?;
        let mut local = std::os::unix::net::UnixStream::connect(&socket)?;
        let (stream, _) = listener.accept()?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        std::io::Write::write_all(&mut local, &bytes)?;
        let mut reader = ipc::FrameReader::new(stream);
        assert!(matches!(
            reader.read_record(),
            Err(ipc::DecodeError::UnknownKind)
        ));
        assert!(matches!(
            ipc::decode_authenticated_payload(&[]),
            Err(ipc::DecodeError::ZeroLength)
        ));
        assert!(matches!(
            ipc::decode_authenticated_payload(&vec![b'x'; ipc::MAX_FRAME_LEN + 1]),
            Err(ipc::DecodeError::FrameTooLarge { .. })
        ));
        let mut value: serde_json::Value = serde_json::from_slice(&bytes[4..])?;
        value["request"]["caller"]["operator"] = true.into();
        assert!(ipc::decode_authenticated_payload(&serde_json::to_vec(&value)?).is_err());
        let duplicate =
            br#"{"protocol":"airship-service/1","kind":"channel_hello","binding":{},"binding":{}}"#;
        assert!(matches!(
            ipc::decode_authenticated_payload(duplicate),
            Err(ipc::DecodeError::DuplicateKey)
        ));
        let raw = br#"{"protocol":"airship-service/1","kind":"request","id":"x","generation":"g","timeout_ms":10,"invocation":{"command":"status","arguments":{},"options":{}},"caller":{}}"#;
        assert!(matches!(
            ipc::decode_payload(raw),
            Err(ipc::DecodeError::AuthorityField { .. })
        ));
        Ok(())
    })
}

#[test]
#[ignore = "requires contained cargo xtask test-transport"]
fn narrowing_revocation_generation_and_channel_drop_invalidate_callers() -> TestResult {
    run(async {
        let homes = Homes::new()?;
        for fault in 0..4 {
            let (origin, mut destination) = homes.pair().await?;
            let admitted = destination.admit(record(&origin, 1)?)?;
            let limits = Restrictions {
                capabilities: Some(["status".into()].into()),
                read_only: true,
                oneshot: true,
            };
            let mut caller = identity::verify_delegate(&admitted, &limits)?;
            assert_eq!(caller.restrictions(), &limits);
            match fault {
                0 => homes.tb.revoke(&homes.a.endpoint().identity)?,
                1 => {
                    fs::remove_dir_all(homes.root.join("a/identity"))?;
                    let rotated = ServiceIdentity::generate(
                        &Paths::resolve(&homes.root.join("a"), fs::metadata(&homes.root)?.uid())?,
                        "box-a",
                        "generation-a",
                    )?;
                    assert_ne!(rotated.certificate(), homes.a.certificate());
                    homes.tb.enroll(Enrollment {
                        endpoint: rotated.endpoint().clone(),
                        certificate: rotated.certificate(),
                    })?;
                }
                2 => homes.tb.set_generation("next-generation".into())?,
                _ => destination.close(),
            }
            assert!(
                caller
                    .revalidate(
                        &Inspector,
                        &ManagedRoots {
                            origin_host: "box-b",
                            owner_uid: 501,
                            roots: &[]
                        }
                    )
                    .is_err()
            );
            assert!(!caller.verified());
            homes.tb.set_generation("generation-b".into())?;
            homes.tb.enroll(Enrollment {
                endpoint: homes.a.endpoint().clone(),
                certificate: homes.a.certificate(),
            })?;
        }
        let (origin, mut destination) = homes.pair().await?;
        let admitted = destination.admit(record(&origin, 1)?)?;
        let mut caller = identity::verify_delegate(&admitted, &Restrictions::default())?;
        drop(destination);
        assert!(
            caller
                .revalidate(
                    &Inspector,
                    &ManagedRoots {
                        origin_host: "box-b",
                        owner_uid: 501,
                        roots: &[]
                    }
                )
                .is_err()
        );
        let (_origin, mut destination) = homes.pair().await?;
        let task = tokio::spawn(async move { destination.receive_request().await });
        tokio::task::yield_now().await;
        homes.tb.revoke(&homes.a.endpoint().identity)?;
        let result = tokio::time::timeout(Duration::from_millis(500), task).await??;
        assert!(matches!(result, Err(Error::Revoked)));
        Ok(())
    })
}

#[test]
#[ignore = "requires contained cargo xtask test-transport"]
fn unknown_wrong_cert_home_and_expired_anchor_refused() -> TestResult {
    run(async {
        let homes = Homes::new()?;
        let wrong = HostHome {
            host: "box-c".into(),
            home: homes.b.endpoint().identity.home.clone(),
        };
        assert!(
            homes
                .ta
                .enroll(Enrollment {
                    endpoint: Endpoint {
                        identity: wrong,
                        generation: "g".into()
                    },
                    certificate: homes.b.certificate()
                })
                .is_err()
        );
        let unknown = TrustStore::new(&homes.a);
        let (a, _b) = tokio::io::duplex(65536);
        assert!(matches!(
            AuthenticatedChannel::connect(
                a,
                &homes.a,
                &unknown,
                &homes.b.endpoint().identity,
                &ChannelPool::new()
            )
            .await,
            Err(Error::Authentication)
        ));
        let bad = Arc::new(ServiceIdentity::generate(
            &Paths::resolve(&homes.root.join("wrong"), fs::metadata(&homes.root)?.uid())?,
            "box-b",
            "generation-b",
        )?);
        let (a, b) = tokio::io::duplex(65536);
        let trust = TrustStore::new(&bad);
        trust.enroll(Enrollment {
            endpoint: homes.a.endpoint().clone(),
            certificate: homes.a.certificate(),
        })?;
        let peer = homes.a.endpoint().identity.clone();
        let task = tokio::spawn(async move {
            AuthenticatedChannel::accept(b, &bad, &trust, &peer, &ChannelPool::new()).await
        });
        assert!(
            AuthenticatedChannel::connect(
                a,
                &homes.a,
                &homes.ta,
                &homes.b.endpoint().identity,
                &ChannelPool::new()
            )
            .await
            .is_err()
        );
        assert!(task.await?.is_err());
        let name = match server_name(&homes.b.endpoint().identity)? {
            rustls::pki_types::ServerName::DnsName(name) => name.as_ref().to_owned(),
            _ => return Err("DNS expected".into()),
        };
        let mut params = rcgen::CertificateParams::new(vec![name])?;
        params.not_before = rcgen::date_time_ymd(2000, 1, 1);
        params.not_after = rcgen::date_time_ymd(2001, 1, 1);
        params.extended_key_usages = vec![
            rcgen::ExtendedKeyUsagePurpose::ServerAuth,
            rcgen::ExtendedKeyUsagePurpose::ClientAuth,
        ];
        let cert = params.self_signed(&rcgen::KeyPair::generate()?)?;
        assert!(
            homes
                .ta
                .enroll(Enrollment {
                    endpoint: homes.b.endpoint().clone(),
                    certificate: cert.der().to_vec()
                })
                .is_err()
        );
        assert!(
            ServiceIdentity::generate(
                &Paths::resolve(&homes.root.join("a"), fs::metadata(&homes.root)?.uid())?,
                "box-a",
                "generation-a"
            )
            .is_err()
        );
        for name in ["service.der", "service.pk8"] {
            let path = homes.root.join("a/identity").join(name);
            let saved = fs::read(&path)?;
            fs::remove_file(&path)?;
            nix::unistd::mkfifo(
                &path,
                nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
            )?;
            let paths = Paths::resolve(&homes.root.join("a"), fs::metadata(&homes.root)?.uid())?;
            let start = Instant::now();
            assert!(matches!(
                ServiceIdentity::load(&paths, homes.a.endpoint().clone()),
                Err(Error::Identity)
            ));
            assert!(start.elapsed() < Duration::from_secs(1));
            fs::remove_file(&path)?;
            fs::write(&path, saved)?;
            fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        }
        for failure in 0..=4 {
            let paths = Paths::resolve(
                &homes.root.join(format!("sync-{failure}")),
                fs::metadata(&homes.root)?.uid(),
            )?;
            let mut synced = Vec::new();
            let identity = ServiceIdentity::generate_with_sync(
                &paths,
                "box-sync",
                "generation-sync",
                &mut |path, file| {
                    if synced.len() == failure {
                        return Err(io::Error::other("injected sync failure"));
                    }
                    file.sync_all()?;
                    synced.push(path.to_owned());
                    Ok(())
                },
            );
            let expected = [
                paths.home().join("identity/service.der"),
                paths.home().join("identity/service.pk8"),
                paths.home().join("identity"),
                paths.home().to_owned(),
            ];
            assert_eq!(synced, expected[..failure]);
            if failure < 4 {
                assert!(matches!(identity, Err(Error::Io(_))));
            } else {
                let identity = identity?;
                assert_eq!(
                    ServiceIdentity::load(&paths, identity.endpoint().clone())?.certificate(),
                    identity.certificate()
                );
            }
        }
        assert_ne!(homes.a.certificate(), homes.b.certificate());
        Ok(())
    })
}

#[test]
#[ignore = "requires contained cargo xtask test-transport"]
fn idle_handshake_deadline_raw_json_and_eight_channel_bound() -> TestResult {
    run(async {
        let homes = Homes::new()?;
        multiplexed_routing(&homes).await?;
        let pool = ChannelPool::new();
        let mut channels = Vec::new();
        for _ in 0..8 {
            channels.push(homes.pair_with_pool(pool.clone()).await?);
        }
        let (_a, b) = tokio::io::duplex(65536);
        assert!(matches!(
            AuthenticatedChannel::accept(
                b,
                &homes.b,
                &homes.tb,
                &homes.a.endpoint().identity,
                &pool
            )
            .await,
            Err(Error::Capacity)
        ));
        drop(channels);
        let (_a, b) = tokio::io::duplex(65536);
        let start = Instant::now();
        assert!(matches!(
            AuthenticatedChannel::accept(
                b,
                &homes.b,
                &homes.tb,
                &homes.a.endpoint().identity,
                &pool
            )
            .await,
            Err(Error::Deadline)
        ));
        assert!(
            start.elapsed() >= Duration::from_secs(2) && start.elapsed() < Duration::from_secs(3)
        );

        let (mut a, b) = tokio::io::duplex(65536);
        a.write_all(b"{\"caller\":\"external\"}\n").await?;
        a.shutdown().await?;
        assert!(matches!(
            AuthenticatedChannel::accept(
                b,
                &homes.b,
                &homes.tb,
                &homes.a.endpoint().identity,
                &pool
            )
            .await,
            Err(Error::Authentication)
        ));
        Ok(())
    })
}

#[test]
#[ignore = "requires contained cargo xtask test-transport"]
fn persisted_inventory_and_origin_helper_scope() -> TestResult {
    run(async {
        let homes = Homes::new()?;
        let root = identity::HelperRoot {
            job_id: "helper-job".into(),
            process: process(),
            restrictions: Restrictions::default(),
            scope: identity::CallbackScope {
                framework_label: "framework:sample".into(),
                served: Some(identity::ServedUnit {
                    origin_host: None,
                    unit_id: "origin-unit".into(),
                    launch_id: "origin-launch".into(),
                    parent: Some("origin-parent".into()),
                }),
            },
            active: true,
        };
        let local = identity::verify_local_with_helpers(
            PeerCredentials {
                uid: 501,
                gid: 501,
                pid: Some(20),
            },
            &Inspector,
            &ManagedRoots {
                origin_host: "box-a",
                owner_uid: 501,
                roots: &[],
            },
            std::slice::from_ref(&root),
        )?;
        let binding = local.delegation_binding("box-a", 0)?;
        for command in &[
            CommandId::Status,
            CommandId::Ls,
            CommandId::Show,
            CommandId::Whoami,
            CommandId::Guide,
            CommandId::Transcript,
            CommandId::DecisionsLs,
            CommandId::DecisionsGet,
        ] {
            let (mut origin, mut destination) = homes.pair().await?;
            let command = *command;
            let mut expected = root.scope.clone();
            if let Some(served) = &mut expected.served {
                served.origin_host = Some("box-a".into());
            }
            let task = tokio::spawn(async move {
                let request = destination.receive_request().await?;
                let caller = identity::verify_delegate(&request, &Restrictions::default())?;
                assert_eq!(caller.callback_scope(), Some(&expected));
                assert!(
                    crate::operations::authorize_callback(
                        &caller,
                        &request.request().invocation,
                        None
                    )
                    .is_ok()
                );
                for command in [
                    CommandId::Ask,
                    CommandId::Send,
                    CommandId::Start,
                    CommandId::Stop,
                    CommandId::ConfigSet,
                    CommandId::Answer,
                    CommandId::OperationShow,
                ] {
                    assert!(
                        crate::operations::authorize_callback(
                            &caller,
                            &Invocation {
                                command,
                                arguments: Default::default(),
                                options: Default::default()
                            },
                            Some("origin-unit")
                        )
                        .is_err()
                    );
                }
                destination
                    .respond(
                        &request,
                        Message::Reply {
                            id: request.request().request_key.random.clone(),
                            exit: 0,
                            envelope: Envelope::success(
                                command.wire(),
                                "box-b",
                                serde_json::json!({}),
                            ),
                            operation_id: None,
                        },
                    )
                    .await?;
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
            });
            origin
                .forward(
                    ForwardRequest {
                        invocation: Invocation {
                            command,
                            arguments: Default::default(),
                            options: Default::default(),
                        },
                        body: None,
                        request_key: RequestKey {
                            random: "a".repeat(32),
                            issued_at: 1,
                        },
                        scope: TargetScope {
                            host: "box-b".into(),
                            unit: None,
                        },
                        remaining: Duration::from_secs(5),
                        policy_revision: 0,
                    },
                    &local,
                )
                .await?;
            task.await??;
        }
        let (_origin, mut destination) = homes.pair().await?;
        let mut request = record(&destination, 1)?;
        request.caller = binding;
        request.request_hash = request_hash(&request)?;
        let original = request.request_hash.clone();
        if let DelegatedPrincipal::Helper {
            served_unit: Some(unit),
            ..
        } = &mut request.caller.principal
        {
            unit.unit_id = "changed".into();
        }
        assert_ne!(request_hash(&request)?, original);
        assert!(destination.admit(request).is_err());
        let uid = fs::metadata(&homes.root)?.uid();
        let paths = Paths::resolve(&homes.root.join("persisted"), uid)?;
        let writer = crate::storage::Writer::open(
            paths.clone(),
            "box-c".into(),
            Arc::new(crate::storage::SystemClock),
            crate::decisions::DecisionLimits::default(),
        )?;
        use inventory::{Reply, Request};
        assert!(matches!(
            inventory::request(&writer, Request::Open).await?,
            Reply::Context(None)
        ));
        let Reply::Identity(document) =
            inventory::request(&writer, Request::InitializeIdentity).await?
        else {
            return Err("identity reply".into());
        };
        inventory::request(
            &writer,
            Request::Enroll(Enrollment {
                endpoint: homes.a.endpoint().clone(),
                certificate: homes.a.certificate(),
            }),
        )
        .await?;
        drop(writer);
        let writer = crate::storage::Writer::open(
            paths,
            "box-c".into(),
            Arc::new(crate::storage::SystemClock),
            crate::decisions::DecisionLimits::default(),
        )?;
        let Reply::Context(Some(context)) = inventory::request(&writer, Request::Open).await?
        else {
            return Err("persisted context".into());
        };
        assert_eq!(context.identity.certificate(), document.certificate);
        assert_eq!(
            context.trust.enrollment("box-a")?.certificate,
            homes.a.certificate()
        );
        inventory::request(
            &writer,
            Request::Rotate(Enrollment {
                endpoint: homes.a.endpoint().clone(),
                certificate: homes.a.certificate(),
            }),
        )
        .await?;
        inventory::request(
            &writer,
            Request::Revoke(homes.a.endpoint().identity.clone()),
        )
        .await?;
        assert!(context.trust.enrollment("box-a").is_err());
        let Reply::Inventory(records) = inventory::request(&writer, Request::List).await? else {
            return Err("inventory reply".into());
        };
        assert_eq!(
            records
                .iter()
                .map(|record| record.state.as_str())
                .collect::<Vec<_>>(),
            vec!["active", "rotated", "revoked"]
        );
        assert!(
            records
                .windows(2)
                .all(|rows| rows[0].revision < rows[1].revision)
        );
        Ok(())
    })
}

#[test]
#[ignore = "requires contained cargo xtask test-transport"]
fn bulk_text_and_binary_upload_remain_bound_to_the_authenticated_request() -> TestResult {
    run(async {
        let homes = Homes::new()?;
        let (mut origin, mut destination) = homes.pair().await?;
        let text = "λ\n".repeat(400_000);
        let expected = text.clone();
        let task = tokio::spawn(async move {
            let admitted = destination.receive_request().await?;
            assert_eq!(admitted.request().body.as_deref(), Some(expected.as_str()));
            destination
                .respond(
                    &admitted,
                    Message::Reply {
                        id: admitted.request().request_key.random.clone(),
                        exit: 0,
                        envelope: Envelope::success(
                            "status",
                            "box-b",
                            serde_json::json!({"text":expected}),
                        ),
                        operation_id: None,
                    },
                )
                .await?;
            Ok::<_, Error>(())
        });
        let response = origin
            .forward(
                ForwardRequest {
                    invocation: invocation(),
                    body: Some(text.clone()),
                    request_key: RequestKey {
                        random: "a".repeat(32),
                        issued_at: 1,
                    },
                    scope: TargetScope {
                        host: "box-b".into(),
                        unit: None,
                    },
                    remaining: Duration::from_secs(30),
                    policy_revision: 0,
                },
                &caller(false)?,
            )
            .await?;
        assert!(
            matches!(response, Message::Reply { envelope, .. } if envelope.data["text"] == text)
        );
        task.await??;
        let (mut origin, mut destination) = homes.pair().await?;
        let binary: Vec<u8> = (0..1024 * 1024).map(|i| (i % 256) as u8).collect();
        let expected = binary.clone();
        let content = ipc::bulk::Content::of(&binary);
        let task = tokio::spawn(async move {
            let admitted = destination.receive_request().await?;
            assert!(admitted.upload().is_some());
            assert!(identity::verify_delegate(&admitted, &Restrictions::default()).is_ok());
            let mut bytes = Vec::new();
            destination.receive_upload(&admitted, &mut bytes).await?;
            assert_eq!(bytes, expected);
            destination
                .respond(
                    &admitted,
                    Message::Reply {
                        id: admitted.request().request_key.random.clone(),
                        exit: 0,
                        envelope: Envelope::success(
                            "_upload",
                            "box-b",
                            serde_json::json!({"paths":[]}),
                        ),
                        operation_id: None,
                    },
                )
                .await?;
            Ok::<_, Error>(())
        });
        let request = ForwardRequest {
            invocation: Invocation {
                command: CommandId::InternalUpload,
                arguments: Default::default(),
                options: Default::default(),
            },
            body: Some(serde_json::to_string(&content)?),
            request_key: RequestKey {
                random: "b".repeat(32),
                issued_at: 1,
            },
            scope: TargetScope {
                host: "box-b".into(),
                unit: None,
            },
            remaining: Duration::from_secs(30),
            policy_revision: 0,
        };
        let response = origin
            .forward_upload_observed(
                request,
                &caller(false)?,
                content,
                &mut io::Cursor::new(binary),
                |_| async { Ok(()) },
            )
            .await?;
        assert!(matches!(response, Message::Reply { exit: 0, .. }));
        task.await??;
        Ok(())
    })
}

async fn multiplexed_routing(homes: &Homes) -> TestResult {
    let (origin, destination) = homes.pair().await?;
    let origin = origin.multiplex()?;
    let (mut incoming, responder) = destination.requests()?;
    let (first_seen, seen) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let first = incoming.receive().await?;
        let _ = first_seen.send(());
        let second = incoming.receive().await?;
        let verified = identity::verify_delegate(&second, &Restrictions::default())?;
        assert!(matches!(
            verified.principal(),
            identity::Principal::Unit { .. }
        ));
        for request in [&second, &first] {
            responder
                .respond(
                    request,
                    Message::Reply {
                        id: request.request().request_key.random.clone(),
                        exit: 0,
                        envelope: Envelope::success(
                            "status",
                            "box-b",
                            serde_json::json!({"sequence":request.request().sequence}),
                        ),
                        operation_id: None,
                    },
                )
                .await?;
        }
        let third = incoming.receive().await?;
        responder
            .respond(
                &third,
                Message::Reply {
                    id: third.request().request_key.random.clone(),
                    exit: 0,
                    envelope: Envelope::success(
                        "status",
                        "box-b",
                        serde_json::json!({"sequence":third.request().sequence}),
                    ),
                    operation_id: None,
                },
            )
            .await?;
        let _waiting = incoming.receive().await?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    });
    let request = |digit: &str| ForwardRequest {
        invocation: invocation(),
        body: None,
        request_key: RequestKey {
            random: digit.repeat(32),
            issued_at: 1,
        },
        scope: TargetScope {
            host: "box-b".into(),
            unit: None,
        },
        remaining: Duration::from_secs(5),
        policy_revision: 0,
    };
    let first_caller = caller(false)?;
    let second_caller = caller(true)?;
    let first_origin = origin.clone();
    let first_request = request("a");
    let first =
        tokio::spawn(async move { first_origin.forward(first_request, &first_caller).await });
    seen.await?;
    let second = origin.forward(request("b"), &second_caller).await;
    let first = first.await?;
    let first_caller = caller(false)?;
    assert!(
        matches!(first?, Message::Reply { ref envelope, .. } if envelope.data["sequence"] == 1)
    );
    assert!(
        matches!(second?, Message::Reply { ref envelope, .. } if envelope.data["sequence"] == 2)
    );
    assert!(
        matches!(origin.forward(request("c"), &first_caller).await?, Message::Reply { ref envelope, .. } if envelope.data["sequence"] == 3)
    );
    assert!(matches!(
        origin.forward(request("d"), &first_caller).await,
        Err(Error::OutcomeUnknown)
    ));
    server.await??;
    Ok(())
}
