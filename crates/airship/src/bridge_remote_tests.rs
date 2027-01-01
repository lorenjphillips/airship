use super::*;
use crate::service::tests::{HANG_GUARD, with_frozen_time};
use std::{fs, os::unix::fs::PermissionsExt};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(mut paths) = SEARCH_PATHS.lock() {
            paths.remove(&self.0.join("home"));
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    fn new(shim: &str) -> TestResult<Self> {
        let root = std::env::temp_dir().join(format!(
            "airship-remote-{}",
            airship_engine::operations::random_hex(6)?
        ));
        fs::create_dir_all(root.join("bin"))?;
        fs::create_dir_all(root.join("home"))?;
        let ssh = root.join("bin/ssh");
        fs::write(
            &ssh,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\n{shim}\n",
                root.join("calls").display()
            ),
        )?;
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700))?;
        SEARCH_PATHS
            .lock()
            .map_err(|_| "search path registry poisoned")?
            .insert(root.join("home"), root.join("bin"));
        Ok(Self(root))
    }

    fn calls(&self) -> usize {
        fs::read_to_string(self.0.join("calls"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    async fn service(&self) -> TestResult<Arc<Service>> {
        let home = self.0.join("home");
        let uid = NativeProcessInspector
            .inspect(std::process::id())?
            .identity
            .uid;
        let paths = Paths::resolve(&home, uid)?;
        fs::write(
            home.join("config.json"),
            serde_json::to_vec(&json!({
                "self":"box-a","controller":"box-a","framework":"none","tmux":{"watch":[]},
                "hosts":{"box-a":{"ssh":"box-a"},"box-b":{"ssh":"box-b"},"box-c":{}}
            }))?,
        )?;
        let writer = Arc::new(Writer::open(
            paths.clone(),
            "box-a".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )?);
        let Reply::Identity(enrollment) =
            inventory::request(&writer, Request::InitializeIdentity).await?
        else {
            return Err("fixture enrollment missing".into());
        };
        let peer = transport::ServiceIdentity::generate(
            &Paths::resolve(&self.0.join("peer"), uid)?,
            "box-b",
            "generation-b",
        )?;
        inventory::request(
            &writer,
            Request::Enroll(transport::Enrollment {
                endpoint: peer.endpoint().clone(),
                certificate: peer.certificate(),
            }),
        )
        .await?;
        let roots = Arc::new(std::sync::RwLock::new(Vec::new()));
        let units =
            super::super::units::initialize(paths, writer.clone(), roots.clone(), "none".into())
                .map_err(|failure| failure.message)?;
        let (stop, _) = watch::channel(false);
        Ok(Arc::new(Service {
            writer,
            home,
            host: "box-a".into(),
            uid,
            roots,
            units: Some(units),
            generation: enrollment.endpoint.generation.clone(),
            stop,
            ingress: Arc::new(Semaphore::new(8 * 1024 * 1024)),
            jobs: Default::default(),
            tick_gate: Default::default(),
            completion_schedule: Default::default(),
            maintenance: false.into(),
            maintenance_owner: false,
            identity_maintenance: false.into(),
            upgrade_maintenance: false.into(),
            connections: Default::default(),
            uninstall: Default::default(),
        }))
    }
}

fn caller(service: &Service) -> TestResult<VerifiedCaller> {
    local_caller(&service.host, service.uid)
}

fn local_caller(host: &str, uid: u32) -> TestResult<VerifiedCaller> {
    let process = NativeProcessInspector.inspect(std::process::id())?;
    Ok(identity::verify_local(
        PeerCredentials {
            uid,
            gid: process.gid,
            pid: Some(process.identity.pid),
        },
        &NativeProcessInspector,
        &scope(host, uid, &[]),
    )?)
}

async fn all_hosts(service: &Arc<Service>, command: CommandId) -> TestResult<Envelope> {
    let mut caller = caller(service)?;
    let key = airship_engine::operations::RequestKey::generate(now())?;
    let (accepted, _held) = tokio::sync::mpsc::channel(8);
    let invocation = Invocation {
        command,
        arguments: Default::default(),
        options: serde_json::Map::from_iter([("host".into(), json!("all"))]),
    };
    Box::pin(fanout(
        service,
        &mut caller,
        &invocation,
        airship_protocol::ipc::RequestKey {
            random: key.random,
            issued_at: key.issued_at,
        },
        accepted,
    ))
    .await
    .map_err(|failure| failure.message.into())
}

fn row<'a>(envelope: &'a Envelope, host: &str) -> TestResult<&'a Value> {
    envelope.data["hosts"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == host))
        .ok_or_else(|| format!("missing {host} row").into())
}

#[test]
fn status_fanout_answers_within_the_deadline_while_a_peer_hangs() -> TestResult {
    let fixture = Fixture::new("exec cat >/dev/null")?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let service = fixture.service().await?;
            let first = with_frozen_time(async {
                let stalled = async {
                    while fixture.calls() == 0 {
                        tokio::task::yield_now().await;
                    }
                    tokio::time::advance(deadline::FANOUT_DEADLINE + Duration::from_millis(1))
                        .await;
                };
                tokio::join!(all_hosts(&service, CommandId::Status), stalled).0
            })
            .await??;
            assert_eq!(first.exit_code(), 8);
            let local = row(&first, "box-a")?;
            assert_ne!(local["reachable"], false);
            assert!(local["units"].is_array());
            assert!(local["framework"]["stale_s"].is_null());
            let hung = row(&first, "box-b")?;
            assert_eq!(hung["reachable"], false);
            assert_eq!(hung["error"]["code"], "unreachable");
            let unrouted = row(&first, "box-c")?;
            assert_eq!(unrouted["reachable"], false);
            assert!(unrouted["error"]["code"].is_string());
            let second = with_frozen_time(async {
                tokio::time::advance(transport::ssh::HANDSHAKE).await;
                all_hosts(&service, CommandId::Status).await
            })
            .await??;
            assert_eq!(row(&second, "box-b")?["error"]["code"], "unreachable");
            assert_eq!(fixture.calls(), 1);
            let peers = health::peers(&service.home);
            let peer = peers
                .as_array()
                .and_then(|peers| peers.iter().find(|peer| peer["host"] == "box-b"))
                .ok_or("peer health missing")?;
            assert_eq!(peer["reachable"], false);
            assert_eq!(peer["error"]["code"], "unreachable");
            Ok(())
        })
}

#[test]
fn unchanged_status_repeats_exactly_and_watch_sends_a_beat() -> TestResult {
    let fixture = Fixture::new("exit 255")?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let service = fixture.service().await?;
            let mut caller = caller(&service)?;
            let invocation = Invocation {
                command: CommandId::Status,
                arguments: serde_json::Map::from_iter([("no_history".into(), json!(true))]),
                options: Default::default(),
            };
            let mut last = Value::Null;
            tokio::time::pause();
            let mut seen = Vec::new();
            let mut kinds = Vec::new();
            for _ in 0..2 {
                let mut reply = dispatch(&service, &mut caller, &invocation, None, None)
                    .await
                    .map_err(|failure| failure.message)?;
                let host = &mut reply.data["hosts"][0];
                host["metrics"].take();
                assert!(host.get("history").is_none());
                assert_eq!(host["history_count"], 0);
                seen.push(host.clone());
                let envelope = Envelope::success("status", "box-a", reply.data);
                kinds.push(watch_hosts::frame_kind(Ok(envelope), "box-a", &mut last));
                tokio::time::advance(Duration::from_millis(1100)).await;
            }
            assert_eq!(seen[0], seen[1]);
            assert_eq!(kinds, ["host", "host_beat"]);
            Ok(())
        })
}

#[tokio::test]
async fn remote_status_waits_for_change_and_keeps_changes_between_requests() -> TestResult {
    let fixture = Fixture::new("exit 255")?;
    let service = fixture.service().await?;
    let mut caller = caller(&service)?;
    let invocation = watch_invocation("box-a");
    let first = read_status(&service, &mut caller, &invocation, &Value::Null, true).await?;
    let pushed = {
        let mut waiting = std::pin::pin!(read_status(
            &service,
            &mut caller,
            &invocation,
            &first,
            true
        ));
        assert!(matches!(
            race(waiting.as_mut(), std::future::ready(())).await,
            Right(())
        ));
        airship_engine::notifications::request(
            &service.writer,
            airship_engine::notifications::Request::AppSeen,
        )
        .await?;
        with_frozen_time(waiting).await??
    };
    assert_eq!(pushed["hosts"][0]["id"], "box-a");
    assert_ne!(
        pushed["watch_cursor"]["revision"],
        first["watch_cursor"]["revision"]
    );
    let replayed = with_frozen_time(read_status(
        &service,
        &mut caller,
        &invocation,
        &first,
        true,
    ))
    .await??;
    assert_eq!(replayed["hosts"], pushed["hosts"]);
    assert_eq!(replayed["watch_cursor"], pushed["watch_cursor"]);
    Ok(())
}

#[test]
fn unreachable_hosts_become_rows_in_host_listings() -> TestResult {
    let answered = Envelope::success(
        "ls",
        "box-a",
        json!({"hosts":[{"host":"box-a","reachable":true}],"units":[]}),
    );
    let partial = aggregate(
        CommandId::Ls,
        "box-a",
        vec!["box-a".into(), "box-b".into()],
        BTreeMap::from([
            ("box-a".into(), Ok(answered)),
            ("box-b".into(), Err(error("unreachable", "fixture offline"))),
        ]),
    )
    .map_err(|failure| failure.message)?;
    assert_eq!(partial.exit_code(), 8);
    assert_eq!(partial.data["hosts"][0]["host"], "box-a");
    assert_eq!(partial.data["hosts"][1]["host"], "box-b");
    assert_eq!(partial.data["hosts"][1]["reachable"], false);
    assert_eq!(partial.data["hosts"][1]["error"]["code"], "unreachable");
    Ok(())
}

pub(super) struct RoutingProbe {
    home: PathBuf,
    pub(super) forwarded: std::cell::RefCell<Option<Invocation>>,
}

tokio::task_local! {
    pub(super) static ROUTING: RoutingProbe;
}

pub(super) fn account_home() -> io::Result<PathBuf> {
    ROUTING
        .try_with(|probe| probe.home.clone())
        .map_or_else(|_| airship_engine::paths::account_home(), Ok)
}

#[test]
fn remote_lane_commands_forward_home_relative_cwd() -> TestResult {
    let fixture = Fixture::new("exit 255")?;
    let home = fixture.0.join("account");
    let project = home.join("work/sample project");
    fs::create_dir_all(&project)?;
    let probe = RoutingProbe {
        home,
        forwarded: Default::default(),
    };
    crate::client::runtime()
        .map_err(|failure| failure.message)?
        .block_on(ROUTING.scope(probe, async {
            let service = fixture.service().await?;
            for (command, arguments) in [
                (CommandId::Lane, json!({"role":"build","ref":"task","flags":{"destination-only":"a,b","draft":true}})),
                (
                    CommandId::LaneRun,
                    json!({"name":"sample","argv":["synthetic"]}),
                ),
            ] {
                let invocation = Invocation {
                    command,
                    arguments: serde_json::from_value(arguments)?,
                    options: serde_json::from_value(if command == CommandId::Lane {
                        json!({"host":"box-b","caller_cwd":project,"caller_name":"forged"})
                    } else {
                        json!({"host":"box-b","caller_cwd":project})
                    })?,
                };
                let mut caller = caller(&service)?;
                let key = airship_engine::operations::RequestKey::generate(now())?;
                let (mut stream, _client) = UnixStream::pair()?;
                assert!(
                    Box::pin(route(
                        &service,
                        &mut caller,
                        &invocation,
                        Some(airship_protocol::ipc::RequestKey {
                            random: key.random,
                            issued_at: key.issued_at,
                        }),
                        None,
                        crate::service::requests::Reply {
                            stream: &mut stream,
                            id: "request",
                            started: &Default::default(),
                        },
                    ))
                    .await?
                );
                let forwarded = ROUTING
                    .with(|probe| probe.forwarded.take())
                    .ok_or("missing forwarded invocation")?;
                assert_eq!(forwarded.command, command);
                assert_eq!(forwarded.arguments.get("flags"), invocation.arguments.get("flags"));
                assert_eq!(forwarded.options["caller_cwd"], "~/work/sample project");
                assert!(!forwarded.options.contains_key("caller_name"));
            }
            Ok(())
        }))
}

async fn contexts(fixture: &Fixture, service: &Service) -> TestResult<(Context, Context)> {
    let local = context(service).await.map_err(|failure| failure.message)?;
    let peer = transport::ServiceIdentity::load(
        &Paths::resolve(&fixture.0.join("peer"), service.uid)?,
        local.trust.enrollment("box-b")?.endpoint,
    )?;
    let trust = transport::TrustStore::new(&peer);
    trust.enroll(transport::Enrollment {
        endpoint: local.identity.endpoint().clone(),
        certificate: local.identity.certificate(),
    })?;
    Ok((
        local,
        Context {
            identity: Arc::new(peer),
            trust,
            pool: Default::default(),
        },
    ))
}

async fn bridge_pair(
    origin: &Context,
    target: &Context,
    bulk: bool,
) -> TestResult<(
    transport::MultiplexedChannel,
    transport::ChannelRequests<tokio::io::DuplexStream>,
    transport::ChannelResponder,
)> {
    let (near, far) = tokio::io::duplex(4096);
    let (client, server) = tokio::join!(
        AuthenticatedChannel::connect(
            near,
            &origin.identity,
            &origin.trust,
            &target.identity.endpoint().identity,
            &origin.pool,
        ),
        AuthenticatedChannel::accept_enrolled(far, &target.identity, &target.trust, &target.pool),
    );
    let (requests, responder) = server?.requests()?;
    let channel = if bulk {
        client?.multiplex_bulk(&origin.pool)?
    } else {
        client?.multiplex()?
    };
    Ok((channel, requests, responder))
}

fn watch_invocation(host: &str) -> Invocation {
    Invocation {
        command: CommandId::Status,
        arguments: serde_json::Map::from_iter([
            ("watch".into(), json!(true)),
            ("interval".into(), json!("5")),
        ]),
        options: serde_json::Map::from_iter([("host".into(), json!(host))]),
    }
}

fn peer_reply(id: String, command: &str, host: &str, data: Value) -> Message {
    Message::Reply {
        id,
        envelope: Envelope::success(command, host, data),
        exit: 0,
        operation_id: None,
    }
}

async fn answer(
    responder: &transport::ChannelResponder,
    request: &transport::DelegatedCaller,
    data: Value,
) -> TestResult {
    let delegated = request.request();
    let reply = peer_reply(
        delegated.request_key.random.clone(),
        delegated.invocation.command.wire(),
        &delegated.scope.host,
        data,
    );
    responder.respond(request, reply).await?;
    Ok(())
}

async fn event(stream: &mut UnixStream, kind: &str) -> TestResult<Value> {
    let Message::Event {
        entity_id,
        event_type,
        data,
        ..
    } = wire::receive(stream).await?
    else {
        return Err("expected status event".into());
    };
    assert_eq!(entity_id, "box-b");
    assert_eq!(event_type, kind, "{data}");
    Ok(data)
}

#[tokio::test]
async fn remote_status_refresh_overtakes_held_poll_and_discards_late_rows() -> TestResult {
    let fixture = Fixture::new("exit 255")?;
    let service = fixture.service().await?;
    let (local, peer) = contexts(&fixture, &service).await?;
    let (channel, mut requests, responder) = bridge_pair(&local, &peer, false).await?;
    let (replace, current) = watch::channel(channel);
    let (mut client, server) = UnixStream::pair()?;
    let watching = watch_hosts::watch_with(
        server,
        service.clone(),
        caller(&service)?,
        "status".into(),
        watch_invocation("box-b"),
        move |_, _| std::future::ready(Ok(current.borrow().clone())),
    );
    let exercise = async {
        let cursor = |n: u64| json!({"generation":"b","revision":n,"snapshot":n,"all":false,"no_history":false});
        let full = |n: u64| json!({"hosts":[{"id":"box-b","units":[n]}],"watch_cursor":cursor(n)});
        let first = requests.receive().await?;
        let legacy = json!({"generation":"b","revision":1});
        let mut initial = full(1);
        initial["watch_cursor"] = legacy.clone();
        answer(&responder, &first, initial).await?;
        assert_eq!(event(&mut client, "host").await?["units"], json!([1]));
        let held = requests.receive().await?;
        assert_eq!(held.request().body, Some(legacy.to_string()));
        let refresh = Message::Subscribe {
            id: "status".into(),
            view: json!({"command":"status","refresh":true}),
            cursor: None,
        };
        for _ in 0..3 {
            wire::send(&mut client, refresh.clone()).await?;
        }
        let forced = requests.receive().await?;
        assert_eq!(forced.request().body.as_deref(), Some("null"));
        answer(&responder, &forced, full(3)).await?;
        assert_eq!(event(&mut client, "host").await?["units"], json!([3]));
        let next = requests.receive().await?;
        assert_eq!(next.request().body, Some(cursor(3).to_string()));
        answer(&responder, &held, full(2)).await?;
        answer(
            &responder,
            &next,
            json!({"watch_cursor":cursor(3),"unchanged":true}),
        )
        .await?;
        assert!(event(&mut client, "host_beat").await?.is_null());

        tokio::time::pause();
        assert!(
            tokio::time::timeout(Duration::from_secs(1), requests.receive())
                .await
                .is_err()
        );
        tokio::time::resume();
        wire::send(&mut client, refresh).await?;
        let poll = with_frozen_time(requests.receive()).await??;
        assert_eq!(poll.request().body.as_deref(), Some("null"));
        let (new, mut incoming, reply) = bridge_pair(&local, &peer, false).await?;
        replace.send_replace(new);
        answer(&responder, &poll, full(3)).await?;
        event(&mut client, "host").await?;
        let reconnected = incoming.receive().await?;
        assert_eq!(reconnected.request().body.as_deref(), Some("null"));
        answer(&reply, &reconnected, full(3)).await?;
        assert_eq!(event(&mut client, "host").await?["units"], json!([3]));
        let invalid = incoming.receive().await?;
        answer(
            &reply,
            &invalid,
            json!({"watch_cursor":cursor(4),"unchanged":true}),
        )
        .await?;
        event(&mut client, "host_error").await?;
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    };
    match tokio::time::timeout(HANG_GUARD, race(watching, exercise)).await? {
        Left(result) => Err(format!("watch ended early: {result:?}").into()),
        Right(result) => result,
    }
}

fn reply_bytes(data: &Value) -> TestResult<usize> {
    use airship_protocol::ipc::{ChannelMessage, ChannelRecord, encode_authenticated};
    let record = ChannelRecord::new(ChannelMessage::DelegatedReply {
        sequence: "2".into(),
        response: Box::new(peer_reply("a".repeat(32), "status", "box-a", data.clone())),
    });
    Ok(encode_authenticated(&record)?.len())
}

async fn read_status(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    previous: &Value,
    heartbeat: bool,
) -> TestResult<Value> {
    let body = previous["watch_cursor"].to_string();
    Ok(
        watch_hosts::changed_status(service, caller, invocation, Some(&body), heartbeat)
            .await
            .map_err(|failure| failure.message)?
            .data,
    )
}

#[tokio::test(start_paused = true)]
async fn remote_status_idle_bytes_and_snapshot_fallbacks() -> TestResult {
    let fixture = Fixture::new("exit 255")?;
    let service = fixture.service().await?;
    let mut caller = caller(&service)?;
    let mut invocation = watch_invocation("box-a");
    let full = read_status(&service, &mut caller, &invocation, &Value::Null, true).await?;
    assert_eq!(full["hosts"][0]["id"], "box-a");
    let start = tokio::time::Instant::now();
    let beat = read_status(&service, &mut caller, &invocation, &full, true).await?;
    assert!(start.elapsed() >= Duration::from_secs(5));
    assert_eq!(beat["unchanged"], true);
    assert_eq!(beat["watch_cursor"], full["watch_cursor"]);
    assert!(beat.get("hosts").is_none());

    let legacy = read_status(&service, &mut caller, &invocation, &Value::Null, false).await?;
    let start = tokio::time::Instant::now();
    let idle = read_status(&service, &mut caller, &invocation, &legacy, false).await?;
    assert!(start.elapsed() >= Duration::from_secs(5));
    assert_eq!(idle["hosts"], full["hosts"]);
    assert_eq!(
        idle["watch_cursor"],
        json!({
            "generation": service.generation, "revision":full["watch_cursor"]["revision"]
        })
    );
    let (before, after, snapshot) = (
        reply_bytes(&idle)?,
        reply_bytes(&beat)?,
        reply_bytes(&full)?,
    );
    println!(
        "remote status bridge reply bytes before TLS  legacy_idle={before} heartbeat={after} snapshot={snapshot} saved={}",
        before.saturating_sub(after)
    );
    assert!(after < before);
    let refreshed = read_status(&service, &mut caller, &invocation, &Value::Null, true).await?;
    assert_eq!(refreshed["hosts"], full["hosts"]);

    invocation
        .arguments
        .insert("no_history".into(), json!(true));
    let shaped = read_status(&service, &mut caller, &invocation, &beat, true).await?;
    assert_eq!(shaped["hosts"][0]["history_count"], 0);
    invocation.options.insert("client".into(), json!("app"));
    let maintained = read_status(&service, &mut caller, &invocation, &shaped, true).await?;
    assert_eq!(maintained["hosts"][0]["id"], "box-a");
    assert_ne!(
        maintained["watch_cursor"]["revision"],
        shaped["watch_cursor"]["revision"]
    );

    invocation.options.remove("client");
    tokio::time::advance(Duration::from_secs(31)).await;
    let expired = read_status(&service, &mut caller, &invocation, &maintained, true).await?;
    assert_eq!(expired["hosts"][0]["id"], "box-a");
    assert_eq!(
        expired["watch_cursor"]["revision"],
        maintained["watch_cursor"]["revision"]
    );
    let older = read_status(&service, &mut caller, &invocation, &maintained, true).await?;
    assert_eq!(older["hosts"], expired["hosts"]);
    let mut restarted = expired.clone();
    restarted["watch_cursor"]["generation"] = json!("earlier");
    let snapshot = read_status(&service, &mut caller, &invocation, &restarted, true).await?;
    assert_eq!(snapshot["hosts"], expired["hosts"]);
    Ok(())
}

fn peer_request(invocation: Invocation, body: Option<String>) -> TestResult<ForwardRequest> {
    let key = airship_engine::operations::RequestKey::generate(now())?;
    Ok(ForwardRequest {
        invocation,
        request_key: airship_protocol::ipc::RequestKey {
            random: key.random,
            issued_at: key.issued_at,
        },
        scope: TargetScope {
            host: "box-a".into(),
            unit: None,
        },
        body,
        remaining: Duration::from_secs(8),
        policy_revision: 0,
    })
}

fn status_request(body: String) -> TestResult<ForwardRequest> {
    peer_request(watch_invocation("box-a"), Some(body))
}

#[tokio::test(start_paused = true)]
async fn bulk_reads_take_turns_with_follow_and_release_cancelled_requests() -> TestResult {
    use tokio::time::timeout;
    let fixture = Fixture::new("exit 255")?;
    let service = fixture.service().await?;
    let (local, peer) = contexts(&fixture, &service).await?;
    let (channel, mut requests, responder) = bridge_pair(&peer, &local, true).await?;
    let caller = local_caller("box-b", service.uid)?;
    let read = async |command, arguments: Value| -> TestResult {
        let invocation = Invocation {
            command,
            arguments: serde_json::from_value(arguments.clone())?,
            options: Default::default(),
        };
        let reply = channel
            .forward(peer_request(invocation, None)?, &caller)
            .await?;
        assert!(
            matches!(reply, Message::Reply { envelope, .. } if envelope.data == arguments["target"])
        );
        Ok(())
    };
    let follow = async {
        for _ in 0..2 {
            read(
                CommandId::Transcript,
                json!({"target":"live","follow":true,"after":"cursor"}),
            )
            .await?;
        }
        TestResult::Ok(())
    };
    let peek = read(CommandId::Peek, json!({"target":"screen"}));
    let switch = async {
        let old = read(CommandId::Transcript, json!({"target":"old","follow":true}));
        assert!(timeout(Duration::from_secs(2), old).await.is_err());
        TestResult::Ok(())
    };
    let page = read(
        CommandId::Transcript,
        json!({"target":"saved","before":"cursor","session":"older","tail":100}),
    );
    let serve = async {
        let first = requests.receive().await?;
        for _ in 0..20 {
            let cancelled = read(CommandId::Peek, json!({"target":"cancelled"}));
            assert!(timeout(Duration::from_millis(50), cancelled).await.is_err());
        }
        answer(&responder, &first, json!("live")).await?;
        let screen = requests.receive().await?;
        assert_eq!(screen.request().invocation.command, CommandId::Peek);
        assert!(screen.request().remaining_ms <= 7000);
        answer(&responder, &screen, json!("screen")).await?;
        let held = requests.receive().await?;
        let history = requests.receive().await?;
        answer(&responder, &held, json!("late")).await?;
        answer(&responder, &history, json!("saved")).await?;
        let next = requests.receive().await?;
        answer(&responder, &next, json!("live")).await?;
        TestResult::Ok(())
    };
    timeout(Duration::from_secs(4), async {
        tokio::try_join!(biased; follow, peek, switch, page, serve)
    })
    .await??;
    Ok(())
}

async fn interrupt(
    service: &Service,
    channel: &transport::MultiplexedChannel,
    body: String,
) -> TestResult<bool> {
    let (tx, mut refresh) = watch::channel(0);
    let (slot, _) = tokio::join!(biased;
        watch_hosts::reserve(channel, &mut refresh),
        async { tx.send_replace(1) },
    );
    let Some(slot) = slot? else { return Ok(false) };
    let caller = local_caller("box-b", service.uid)?;
    let request = status_request(body)?;
    let reply = watch_hosts::poll(&service.jobs, slot, request, caller, &mut refresh).await?;
    assert!(reply.is_none());
    Ok(true)
}

#[tokio::test]
async fn interrupted_polls_leave_inbound_room_for_refresh_and_commands() -> TestResult {
    let fixture = Fixture::new("exit 255")?;
    let service = fixture.service().await?;
    let (local, peer) = contexts(&fixture, &service).await?;
    let (client, server) = UnixStream::pair()?;
    let exercise = async {
        let channel = AuthenticatedChannel::connect(
            client,
            &peer.identity,
            &peer.trust,
            &local.identity.endpoint().identity,
            &peer.pool,
        )
        .await?
        .multiplex()?;
        let caller = local_caller("box-b", service.uid)?;
        let mut cursor = Value::Null;
        let mut interrupted = 0;
        let attempts = 12;
        for _ in 0..=attempts {
            if !cursor.is_null() && interrupt(&service, &channel, cursor.to_string()).await? {
                interrupted += 1;
            }
            let request = status_request("null".into())?;
            let Message::Reply { envelope, .. } = channel.forward(request, &caller).await? else {
                return Err("expected refreshed status".into());
            };
            assert_eq!(envelope.data["hosts"][0]["id"], "box-a");
            cursor = envelope.data["watch_cursor"].clone();
        }
        assert!((2..attempts).contains(&interrupted));
        let mut other = status_request("null".into())?;
        other.body = None;
        other.invocation.command = CommandId::Ls;
        other.invocation.arguments.clear();
        assert!(matches!(
            channel.forward(other, &caller).await?,
            Message::Reply { exit: 0, .. }
        ));
        airship_engine::notifications::request(
            &service.writer,
            airship_engine::notifications::Request::AppSeen,
        )
        .await?;
        service.jobs.drain().await;
        assert!(interrupt(&service, &channel, cursor.to_string()).await?);
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    };
    let serving = inbound(server, service.clone());
    match tokio::time::timeout(HANG_GUARD, race(exercise, serving)).await? {
        Left(result) => result,
        Right(result) => Err(format!("inbound ended early: {result:?}").into()),
    }
}

#[tokio::test(start_paused = true)]
async fn interrupted_polls_without_replies_release_capacity_at_deadline() -> TestResult {
    let fixture = Fixture::new("exit 255")?;
    let service = fixture.service().await?;
    let (local, peer) = contexts(&fixture, &service).await?;
    let (channel, mut requests, _responder) = bridge_pair(&peer, &local, false).await?;
    let start = tokio::time::Instant::now();
    for _ in 0..8 {
        if !interrupt(&service, &channel, "{}".into()).await? {
            break;
        }
        requests.receive().await?;
    }
    tokio::time::timeout(Duration::from_secs(9), channel.reserve_poll()).await??;
    assert!(start.elapsed() >= Duration::from_secs(8));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn remote_status_revalidates_delegation_after_waiting() -> TestResult {
    let fixture = Fixture::new("exit 255")?;
    let service = fixture.service().await?;
    let (local, peer) = contexts(&fixture, &service).await?;
    let (channel, mut requests, _responder) = bridge_pair(&peer, &local, false).await?;
    let invocation = watch_invocation("box-a");
    let mut operator = caller(&service)?;
    let full = read_status(&service, &mut operator, &invocation, &Value::Null, true).await?;
    let body = " ".repeat(8192) + &full["watch_cursor"].to_string();
    let (sent, received) = tokio::join!(
        interrupt(&service, &channel, body),
        tokio::time::timeout(Duration::from_secs(2), requests.receive()),
    );
    assert!(sent?);
    let admitted = received??;
    let mut delegated = identity::verify_delegate(&admitted, &Restrictions::default())?;
    let mut waiting = std::pin::pin!(watch_hosts::changed_status(
        &service,
        &mut delegated,
        &invocation,
        admitted.request().body.as_deref(),
        true,
    ));
    assert!(matches!(
        race(waiting.as_mut(), std::future::ready(())).await,
        Right(())
    ));
    local.trust.revoke(&peer.identity.endpoint().identity)?;
    let failure = waiting
        .await
        .err()
        .ok_or("revoked caller received status")?;
    assert_eq!(failure.code, "caller_unverified");
    Ok(())
}
