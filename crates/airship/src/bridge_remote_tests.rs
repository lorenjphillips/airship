use super::*;
use std::{fs, os::unix::fs::PermissionsExt, time::Instant};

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
                "self":"box-a","controller":"box-a","framework":"none",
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
    let process = NativeProcessInspector.inspect(std::process::id())?;
    Ok(identity::verify_local(
        PeerCredentials {
            uid: service.uid,
            gid: process.gid,
            pid: Some(process.identity.pid),
        },
        &NativeProcessInspector,
        &scope(&service.host, service.uid, &[]),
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
    let fixture = Fixture::new("exec sleep 30")?;
    crate::client::runtime()
        .map_err(|failure| failure.message)?
        .block_on(async {
            let service = fixture.service().await?;
            let started = Instant::now();
            let first = all_hosts(&service, CommandId::Status).await?;
            assert!(started.elapsed() < Duration::from_millis(3800));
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
            let started = Instant::now();
            let second = all_hosts(&service, CommandId::Status).await?;
            assert!(started.elapsed() < Duration::from_millis(1500));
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
    crate::client::runtime()
        .map_err(|failure| failure.message)?
        .block_on(async {
            let service = fixture.service().await?;
            let mut caller = caller(&service)?;
            let invocation = Invocation {
                command: CommandId::Status,
                arguments: serde_json::Map::from_iter([("no_history".into(), json!(true))]),
                options: Default::default(),
            };
            let mut last = Value::Null;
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
                tokio::time::sleep(Duration::from_millis(1100)).await;
            }
            assert_eq!(seen[0], seen[1]);
            assert_eq!(kinds, ["host", "host_beat"]);
            Ok(())
        })
}

#[test]
fn remote_status_waits_for_change_and_keeps_changes_between_requests() -> TestResult {
    let fixture = Fixture::new("exit 255")?;
    crate::client::runtime()
        .map_err(|failure| failure.message)?
        .block_on(async {
            let service = fixture.service().await?;
            let mut caller = caller(&service)?;
            let invocation = Invocation {
                command: CommandId::Status,
                arguments: serde_json::Map::from_iter([
                    ("watch".into(), json!(true)),
                    ("interval".into(), json!("5")),
                ]),
                options: Default::default(),
            };
            let first = watch_hosts::changed_status(&service, &mut caller, &invocation, None)
                .await
                .map_err(|failure| failure.message)?;
            let cursor = first.data["watch_cursor"].to_string();
            let mut changes = service.writer.changes();
            changes.borrow_and_update();
            assert!(
                tokio::time::timeout(Duration::from_millis(60), changes.changed())
                    .await
                    .is_err()
            );
            let started = Instant::now();
            let write = async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                airship_engine::notifications::request(
                    &service.writer,
                    airship_engine::notifications::Request::AppSeen,
                )
                .await
            };
            let waiting =
                watch_hosts::changed_status(&service, &mut caller, &invocation, Some(&cursor));
            let (written, pushed) = tokio::join!(write, waiting);
            written?;
            let pushed = pushed.map_err(|failure| failure.message)?;
            assert!(started.elapsed() < Duration::from_millis(500));
            assert_ne!(pushed.data["watch_cursor"], first.data["watch_cursor"]);
            let started = Instant::now();
            let replayed =
                watch_hosts::changed_status(&service, &mut caller, &invocation, Some(&cursor))
                    .await
                    .map_err(|failure| failure.message)?;
            assert!(started.elapsed() < Duration::from_millis(500));
            assert_eq!(replayed.data["watch_cursor"], pushed.data["watch_cursor"]);
            Ok(())
        })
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
                (CommandId::Lane, json!({"role":"build","ref":"task"})),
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
                        "request",
                        &mut stream,
                    ))
                    .await?
                );
                let forwarded = ROUTING
                    .with(|probe| probe.forwarded.take())
                    .ok_or("missing forwarded invocation")?;
                assert_eq!(forwarded.command, command);
                assert_eq!(forwarded.options["caller_cwd"], "~/work/sample project");
                assert!(!forwarded.options.contains_key("caller_name"));
            }
            for reference in ["HEAD", "HEAD~2", "@", "@{1}"] {
                let mut lane = Invocation {
                    command: CommandId::Lane,
                    arguments: serde_json::from_value(json!({"role":"gate","ref":reference}))?,
                    options: Default::default(),
                };
                let refused = routes::attribute_lane(&service, &caller(&service)?, &mut lane).await;
                assert_eq!(refused.err().ok_or("cross-host ref")?.code, "invalid_value");
            }
            Ok(())
        }))
}
