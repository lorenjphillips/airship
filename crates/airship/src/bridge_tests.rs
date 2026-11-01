use super::*;
use airship_engine::{
    decisions::DecisionLimits,
    framework::jobs,
    identity::{CallbackScope, Restrictions},
    storage::LaunchRoot,
};
use airship_protocol::ipc::RequestKey;
use std::{
    fs,
    os::unix::fs::symlink,
    process::{Child, Command, Output, Stdio},
    time::Instant,
};
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Owned {
    child: Child,
    identity: identity::ProcessIdentity,
}
impl Owned {
    fn spawn(command: &mut Command) -> TestResult<Self> {
        Self::spawn_input(command, Stdio::null())
    }
    fn spawn_input(command: &mut Command, input: Stdio) -> TestResult<Self> {
        let child = command
            .stdin(input)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let identity = NativeProcessInspector.inspect(child.id())?.identity;
        Ok(Self { child, identity })
    }
    fn output(mut self) -> TestResult<Output> {
        use std::io::Read;
        let deadline = Instant::now() + Duration::from_secs(12);
        let status = loop {
            if let Some(status) = self.child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                return Err("owned CLI timeout".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        if let Some(mut pipe) = self.child.stdout.take() {
            pipe.read_to_end(&mut stdout)?;
        }
        if let Some(mut pipe) = self.child.stderr.take() {
            pipe.read_to_end(&mut stderr)?;
        }
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none()
            && NativeProcessInspector
                .inspect(self.identity.pid)
                .is_ok_and(|current| current.identity == self.identity)
            && self.child.kill().is_ok()
        {
            let _ = self.child.wait();
        }
    }
}
fn fixture() -> TestResult<(PathBuf, PathBuf, PathBuf)> {
    let home = PathBuf::from(std::env::var_os("AIRSHIP_HOME").ok_or("fixture home missing")?);
    if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1")
        || !home.to_string_lossy().contains("/as-safe-")
    {
        return Err("containment required".into());
    }
    let root = home
        .parent()
        .and_then(Path::parent)
        .ok_or("fixture root")?
        .to_path_buf();
    let debug = std::env::current_exe()?
        .parent()
        .and_then(Path::parent)
        .ok_or("debug root")?
        .to_path_buf();
    Ok((root, debug.join("airship"), debug.join("xtask")))
}
fn cli(binary: &Path, home: &Path, args: &[&str]) -> TestResult<Envelope> {
    let output = Owned::spawn(
        Command::new(binary)
            .env("AIRSHIP_HOME", home)
            .args(args)
            .arg("--json"),
    )?
    .output()?;
    serde_json::from_slice(&output.stdout).map_err(|failure| {
        format!(
            "{failure}: stdout {} stderr {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into()
    })
}
fn watch_cli(binary: &Path, home: &Path, host: &str, expected: usize) -> TestResult {
    use std::io::{BufRead, Write};
    let mut owned = Owned::spawn_input(
        Command::new(binary).env("AIRSHIP_HOME", home).args([
            "status",
            "--watch",
            "--interval",
            "2",
            "--host",
            host,
            "--json",
        ]),
        Stdio::piped(),
    )?;
    let stdout = owned.child.stdout.take().ok_or("watch stdout missing")?;
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    let result = (|| {
        for pass in 0..2 {
            let mut hosts = std::collections::BTreeSet::new();
            for _ in 0..expected {
                let line = rx.recv_timeout(Duration::from_secs(12))??;
                let frame: Value = serde_json::from_str(&line)?;
                assert!(frame.get("ok").is_none(), "{frame}");
                let event = &frame["event"];
                let host = event["host"].as_str().ok_or("watch host missing")?;
                assert!(hosts.insert(host.to_owned()));
                if host == "box-c" {
                    assert_eq!(event["type"], "host_error");
                    assert!(event["error"].is_object());
                } else {
                    assert_eq!(event["type"], "host");
                    assert_eq!(event["data"]["id"], host);
                }
            }
            if pass == 0 {
                owned
                    .child
                    .stdin
                    .as_mut()
                    .ok_or("watch stdin missing")?
                    .write_all(b"refresh\n")?;
            }
        }
        Ok(())
    })();
    drop(owned);
    reader.join().map_err(|_| "watch reader failed")?;
    result
}

async fn make(home: &Path, host: &str) -> TestResult<Arc<Service>> {
    let uid = NativeProcessInspector
        .inspect(std::process::id())?
        .identity
        .uid;
    let paths = Paths::resolve(home, uid)?;
    let writer = Arc::new(Writer::open(
        paths,
        host.into(),
        Arc::new(SystemClock),
        DecisionLimits::default(),
    )?);
    inventory::request(&writer, Request::InitializeIdentity).await?;
    let generation = match writer.submit(DbRequest::ReadStatus).await? {
        DbReply::Status(status) => status.cursor.generation,
        _ => return Err("status reply".into()),
    };
    let (stop, _) = watch::channel(false);
    Ok(Arc::new(Service {
        writer,
        home: home.into(),
        host: host.into(),
        uid,
        roots: Arc::new(std::sync::RwLock::new(Vec::new())),
        units: None,
        generation,
        stop,
        ingress: Arc::new(Semaphore::new(8 * 1024 * 1024)),
        jobs: tokio::sync::Mutex::new(JoinSet::new()),
        tick_gate: tokio::sync::Mutex::new(()),
        maintenance: std::sync::atomic::AtomicBool::new(false),
        maintenance_owner: false,
        identity_maintenance: std::sync::atomic::AtomicBool::new(false),
        upgrade_maintenance: std::sync::atomic::AtomicBool::new(false),
        config_retry: std::sync::atomic::AtomicBool::new(false),
        uninstall: std::sync::Mutex::new(None),
    }))
}
fn serve(service: Arc<Service>, tasks: &mut JoinSet<()>) -> TestResult<Listener> {
    let paths = Paths::resolve(&service.home, service.uid)?;
    let bridge = Listener::bind(&paths).map_err(|e| e.message)?;
    let local = UnixListener::bind(service.home.join("run/service.sock"))?;
    tasks.spawn(async move {
        let mut clients = JoinSet::new();
        loop {
            if let Ok((stream, _)) = local.accept().await {
                while clients.try_join_next().is_some() {}
                let service = service.clone();
                clients.spawn(async move {
                    let _ = connection(stream, service).await;
                });
            }
        }
    });
    Ok(bridge)
}

async fn callback(
    service: &Arc<Service>,
    binary: &Path,
    xtask: &Path,
    root: &Path,
    index: usize,
    args: &[&str],
) -> TestResult<Envelope> {
    callback_scoped(service, binary, xtask, root, index, args, None).await
}

async fn callback_scoped(
    service: &Arc<Service>,
    binary: &Path,
    xtask: &Path,
    root: &Path,
    index: usize,
    args: &[&str],
    served: Option<identity::ServedUnit>,
) -> TestResult<Envelope> {
    let gate = root.join(format!("helper-release-{index}"));
    let mut command = Command::new(xtask);
    command
        .env("AIRSHIP_HOME", &service.home)
        .arg("transport-helper")
        .arg(&gate)
        .arg(binary)
        .args(args)
        .arg("--json");
    let helper = Owned::spawn(&mut command)?;
    let process = NativeProcessInspector.inspect(helper.identity.pid)?;
    let job = format!("job-remote-{index}");
    jobs::request(
        &service.writer,
        jobs::Request::Begin(jobs::Intent {
            id: job.clone(),
            framework: "none".into(),
            hook: "tick.check".into(),
            hook_id: job.clone(),
            scope: CallbackScope {
                framework_label: "framework:sample".into(),
                served,
            },
            policy_revision: 0,
            deadline: now() + 30,
        }),
    )
    .await?;
    jobs::request(
        &service.writer,
        jobs::Request::Bind {
            job: job.clone(),
            root: LaunchRoot::from_managed(
                &ManagedRoot {
                    process: process.identity,
                    unit_id: "helper-scope".into(),
                    launch_id: job.clone(),
                    restrictions: Restrictions::default(),
                    known_descendants: Vec::new(),
                },
                process.gid,
                now(),
            ),
        },
    )
    .await?;
    fs::write(&gate, b"release")?;
    let output = tokio::task::spawn_blocking(move || helper.output()).await??;
    jobs::request(
        &service.writer,
        jobs::Request::Complete {
            job,
            response: None,
            failure: Some("fixture complete".into()),
            logs: Vec::new(),
        },
    )
    .await?;
    serde_json::from_slice(&output.stdout).map_err(|failure| {
        format!(
            "{failure}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into()
    })
}

async fn collision_units(
    service: &Service,
    original_name: &str,
) -> TestResult<(airship_engine::units::Unit, airship_engine::units::Unit)> {
    use airship_engine::units as managed;
    let process = NativeProcessInspector.inspect(std::process::id())?;
    let caller = identity::verify_local(
        PeerCredentials {
            uid: service.uid,
            gid: process.gid,
            pid: Some(process.identity.pid),
        },
        &NativeProcessInspector,
        &scope(&service.host, service.uid, &[]),
    )?;
    let mut original: Option<managed::Unit> = None;
    for _ in 0..2 {
        let name = original
            .as_ref()
            .map(|unit| unit.id.as_str())
            .unwrap_or(original_name);
        let spec = serde_json::from_value(
            json!({"role":"agent","runtime":"fixture","cwd":"/fixture","permissions":"ask","framework":"none","tags":{},"capabilities":[],"oneshot":false,
            "launch":{"unit":name,"cwd":"/fixture","unit_dir":"/fixture/unit","mode":"tui","permission":"ask","allow":[],"extra_dirs":[],"env":{}}}),
        )?;
        let request = managed::Begin {
            authorization: airship_engine::operations::Authorization::for_caller(
                &caller,
                false,
                Some("fixture"),
            )?,
            generation: service.generation.clone(),
            key: airship_engine::operations::RequestKey::generate(now())?,
            command: "start".into(),
            payload: json!({"name":name}),
            name: name.into(),
            spec: Some(Box::new(spec)),
            launch_id: managed::new_launch_id()?,
            slots: 4,
            heavy_slots: 4,
            dry_run: false,
        };
        let managed::Reply::Accepted { unit, .. } =
            managed::request(&service.writer, managed::Request::Begin(Box::new(request))).await?
        else {
            return Err("unit fixture admission".into());
        };
        if let Some(original) = original {
            return Ok((original, *unit));
        }
        original = Some(*unit);
    }
    Err("unit fixture collision".into())
}

fn served(unit: &airship_engine::units::Unit) -> identity::ServedUnit {
    identity::ServedUnit {
        unit_id: unit.id.clone(),
        launch_id: unit.launch_id.clone(),
        parent: unit.spec.parent.clone(),
    }
}

async fn close_fixture_unit(service: &Service, unit: &airship_engine::units::Unit) -> TestResult {
    airship_engine::units::request(
        &service.writer,
        airship_engine::units::Request::Transition {
            unit: unit.id.clone(),
            operation: unit.operation_id.clone(),
            phase: "closed".into(),
            diagnostic: None,
        },
    )
    .await?;
    Ok(())
}

async fn queued_count(service: &Service, unit: &str) -> TestResult<usize> {
    match airship_engine::delivery::request(
        &service.writer,
        airship_engine::delivery::Request::Queue(unit.into()),
    )
    .await?
    {
        airship_engine::delivery::Reply::Queue(queue) => Ok(queue.messages.len()),
        _ => Err("queue fixture reply".into()),
    }
}

#[test]
#[ignore = "requires contained cargo xtask test-transport"]
fn cli_two_homes_and_live_trust() -> TestResult {
    let (root, binary, xtask) = fixture()?;
    let runtime = crate::client::runtime().map_err(|e| e.message)?;
    runtime.block_on(async {
        let a = make(&root.join("a"),"box-a").await?;
        let b = make(&root.join("b"),"box-b").await?;
        for home in [&a.home,&b.home] { fs::create_dir(home.join("bin"))?; symlink(&binary,home.join("bin/airship"))?; }
        fs::write(root.join("cluster.json"),json!({"box-b":b.home}).to_string())?;
        fs::write(a.home.join("config.json"),json!({"self":"box-a","framework":"none","hosts":{"box-a":{},"box-b":{"ssh":"box-b"},"box-c":{"ssh":"box-c"}}}).to_string())?;
        fs::write(b.home.join("config.json"),json!({"self":"box-b","framework":"none","hosts":{"box-b":{}}}).to_string())?;
        let ca = context(&a).await.map_err(|e|e.message)?; let cb = context(&b).await.map_err(|e|e.message)?;
        let ea = transport::Enrollment { endpoint:ca.identity.endpoint().clone(),certificate:ca.identity.certificate() };
        let eb = transport::Enrollment { endpoint:cb.identity.endpoint().clone(),certificate:cb.identity.certificate() };
        inventory::request(&a.writer,Request::Enroll(eb.clone())).await?;
        inventory::request(&b.writer,Request::Enroll(ea.clone())).await?;
        let mut listeners = Vec::new(); let mut tasks = JoinSet::new();
        for service in [&a,&b] {
            let listener = serve(service.clone(),&mut tasks)?;
            let listener = Arc::new(listener);
            let accept = listener.clone(); let service = service.clone();
            tasks.spawn(async move { let mut clients=JoinSet::new(); loop { if let Ok((stream,_)) = accept.listener.accept().await { while clients.try_join_next().is_some() {} let service = service.clone(); clients.spawn(async move { let _ = inbound(stream,service).await; }); } } });
            listeners.push(listener);
        }
        let call = |args:Vec<&'static str>| { let binary=binary.clone(); let home=a.home.clone(); tokio::task::spawn_blocking(move ||cli(&binary,&home,&args)) };
        let read=call(vec!["status","--brief","--host","box-b"]).await??;
        assert!(read.ok,"{read:?}"); assert_eq!(read.host,"box-b"); assert_eq!(read.data["hosts"][0]["id"],"box-b");
        for (host, expected) in [("box-b",1),("all",3)] {
            let binary=binary.clone(); let home=a.home.clone();
            tokio::task::spawn_blocking(move ||watch_cli(&binary,&home,host,expected)).await??;
        }
        let ask=call(vec!["ask","--as","sample","--question","remote λ\nquestion","--rec","yes","--host","box-b"]).await??;
        assert!(ask.ok,"{ask:?}"); assert_eq!(ask.host,"box-b");
        assert_eq!(b.status().await.map_err(|e|e.message)?.decisions.len(),1);
        assert_eq!(b.status().await.map_err(|e|e.message)?.decisions[0].input.question,"remote λ\nquestion");
        assert!(a.status().await.map_err(|e|e.message)?.decisions.is_empty());
        let partial=call(vec!["status","--brief","--host","all"]).await??;
        assert!(!partial.ok); assert_eq!(partial.exit_code(),8); assert_eq!(partial.data["hosts"].as_array().ok_or("partial hosts")?.iter().filter(|host|host["reachable"]==true).count(),2); assert!(partial.error.ok_or("partial error")?.details["hosts"]["box-c"].is_object());
        let config_path=a.home.join("config.json");
        let original_config=fs::read(&config_path)?;
        let mut document:Value=serde_json::from_slice(&original_config)?;
        document["hosts"].as_object_mut().ok_or("fixture hosts")?.remove("box-c");
        fs::write(&config_path,serde_json::to_vec(&document)?)?;
        let decision_id=ask.data["decision"]["id"].as_str().ok_or("remote decision id")?.to_owned();
        let lookup_binary=binary.clone(); let lookup_home=a.home.clone();
        let discovered=tokio::task::spawn_blocking(move ||cli(&lookup_binary,&lookup_home,&["decisions","get",&decision_id])).await??;
        assert!(discovered.ok,"{discovered:?}"); assert_eq!(discovered.host,"box-b");
        fs::write(&config_path,original_config)?;
        let local=call(vec!["ask","--as","sample","--question","local question","--rec","yes"]).await??;
        assert!(local.ok,"{local:?}");
        let decision_id=local.data["decision"]["id"].as_str().ok_or("local decision id")?.to_owned();
        let lookup_binary=binary.clone(); let lookup_home=a.home.clone();
        let local_first=tokio::task::spawn_blocking(move ||cli(&lookup_binary,&lookup_home,&["decisions","get",&decision_id])).await??;
        assert!(local_first.ok,"{local_first:?}"); assert_eq!(local_first.host,"box-a");
        b.stop.send_replace(true);
        tokio::time::sleep(Duration::from_millis(20)).await;
        fs::write(root.join("down-box-b"),b"unavailable")?;
        let unavailable=call(vec!["status","--brief","--host","all"]).await??;
        assert_eq!(unavailable.exit_code(),8);
        assert_eq!(unavailable.data["hosts"].as_array().ok_or("unavailable hosts")?.iter().filter(|host|host["reachable"]==true).count(),1);
        assert!(unavailable.data["hosts"].as_array().ok_or("unavailable hosts")?.iter().any(|host|host["id"]=="box-b" && host["reachable"]==false && host["error"].is_object()));
        fs::remove_file(root.join("down-box-b"))?;
        b.stop.send_replace(false);
        assert!(root.join("ssh-used").is_file());
        let helper=callback(&a,&binary,&xtask,&root,0,&["whoami","--host","box-b"]).await?;
        assert!(helper.ok,"{helper:?}"); assert_eq!(helper.data["callback"]["scope"]["framework_label"],"framework:sample"); assert_eq!(helper.data["may"]["ask"],false); assert_eq!(helper.data["may"]["send"],false);
        for (index,args) in [
            vec!["status","--brief","--host","box-b"],
            vec!["guide","--host","box-b"],
            vec!["ask","--question","remote","--rec","yes","--host","box-b"],
            vec!["send","box-b:other","--queue","--text","sample"],
            vec!["start","sample","--host","box-b"],
            vec!["stop","box-b:other"],
            vec!["providers","key","sample","--remove","--host","box-b"],
        ].iter().enumerate() {
            let envelope=callback(&a,&binary,&xtask,&root,index+1,args).await?;
            assert_eq!(envelope.ok,index<2,"{envelope:?}");
            if index>=2 { assert_eq!(envelope.error.ok_or("helper refusal")?.code,"operator_only"); }
        }
        let (original, collision) = collision_units(&a, "z-original").await?;
        for (index, target) in [original.id.clone(), format!("box-a:{}", original.id)].iter().enumerate() {
            let denied = callback_scoped(&a, &binary, &xtask, &root, 20 + index, &["send",target,"--queue","--text","must remain refused"], Some(served(&collision))).await?;
            assert!(!denied.ok, "colliding helper scope accepted input: {denied:?}");
            assert_eq!(queued_count(&a, &original.id).await?, 0);
            assert_eq!(queued_count(&a, &collision.id).await?, 0);
        }
        let accepted = callback_scoped(&a, &binary, &xtask, &root, 22, &["send",&original.id,"--queue","--text","owned queued input"], Some(served(&original))).await?;
        assert!(accepted.ok, "{accepted:?}");
        assert_eq!(queued_count(&a, &original.id).await?, 1);
        close_fixture_unit(&a, &original).await?;
        let denied = callback_scoped(&a, &binary, &xtask, &root, 23, &["send",&original.id,"--queue","--text","closed identity must remain refused"], Some(served(&collision))).await?;
        assert!(!denied.ok, "{denied:?}");
        assert_eq!(queued_count(&a, &collision.id).await?, 0);
        close_fixture_unit(&a, &collision).await?;
        let (remote_original, remote_collision) = collision_units(&b, &original.id).await?;
        let closed_binary=binary.clone(); let closed_home=a.home.clone(); let closed_id=original.id.clone();
        let closed=tokio::task::spawn_blocking(move ||cli(&closed_binary,&closed_home,&["send",&closed_id,"--queue","--text","no cross-host fallback"])).await??;
        assert_eq!(closed.error.ok_or("closed target refusal")?.code,"unit_not_found");
        assert_eq!(queued_count(&a, &original.id).await?, 1);
        assert_eq!(queued_count(&b, &remote_original.id).await?, 0);
        let stream=UnixStream::connect(b.home.join("run/bridge.sock")).await?;
        let mut channel=AuthenticatedChannel::connect(stream,&ca.identity,&ca.trust,&cb.identity.endpoint().identity,&ca.pool).await?;
        let peer=PeerCredentials {uid:a.uid,gid:NativeProcessInspector.inspect(std::process::id())?.gid,pid:Some(std::process::id())};
        let caller=identity::verify_local(peer,&NativeProcessInspector,&scope("box-a",a.uid,&[]))?;
        let request=||ForwardRequest {invocation:Invocation { command:CommandId::Status,arguments:Default::default(),options:Default::default() },body:None,request_key:RequestKey{random:"c".repeat(32),issued_at:now()},scope:TargetScope{host:"box-b".into(),unit:None},remaining:Duration::from_secs(5),policy_revision:0};
        assert!(matches!(channel.forward(request(),&caller).await?,Message::Reply {exit:0,..}));
        for target in [remote_original.id.clone(), format!("box-b:{}", remote_original.id)] {
            let mut scoped=request();
            scoped.invocation.command=CommandId::Send;
            scoped.invocation.arguments=json!({"target":target,"queue":true,"text":"delegated exact owner"}).as_object().ok_or("send arguments")?.clone();
            scoped.scope.unit=Some(remote_collision.id.clone());
            assert!(!matches!(channel.forward(scoped,&caller).await?,Message::Reply {exit:0,..}), "delegated collision accepted wrong scope");
            let mut scoped=request();
            scoped.invocation.command=CommandId::Send;
            scoped.invocation.arguments=json!({"target":target,"queue":true,"text":"delegated exact owner"}).as_object().ok_or("send arguments")?.clone();
            scoped.scope.unit=Some(remote_original.id.clone());
            scoped.request_key.random=airship_engine::operations::RequestKey::generate(now())?.random;
            assert!(matches!(channel.forward(scoped,&caller).await?,Message::Reply {exit:0,..}));
        }
        assert_eq!(queued_count(&b, &remote_collision.id).await?, 0);
        assert_eq!(queued_count(&b, &remote_original.id).await?, 2);
        close_fixture_unit(&b, &remote_original).await?;
        let mut closed=request(); closed.invocation.command=CommandId::Send; closed.invocation.arguments=json!({"target":remote_original.id,"queue":true,"text":"closed delegated owner"}).as_object().ok_or("send arguments")?.clone(); closed.scope.unit=Some(remote_collision.id.clone());
        assert!(!matches!(channel.forward(closed,&caller).await?,Message::Reply {exit:0,..}));
        assert_eq!(queued_count(&b, &remote_collision.id).await?, 0);
        let mut scoped=request(); scoped.scope.unit=Some("restricted-unit".into());
        assert!(matches!(channel.forward(scoped,&caller).await?,Message::Reply {exit:6,..}));
        inventory::request(&b.writer,Request::Rotate(ea.clone())).await?;
        assert!(channel.forward(request(),&caller).await.is_err());
        let stream=UnixStream::connect(b.home.join("run/bridge.sock")).await?;
        let mut channel=AuthenticatedChannel::connect(stream,&ca.identity,&ca.trust,&cb.identity.endpoint().identity,&ca.pool).await?;
        inventory::request(&b.writer,Request::Revoke(ea.endpoint.identity.clone())).await?;
        assert!(channel.forward(request(),&caller).await.is_err());
        tasks.abort_all(); while tasks.join_next().await.is_some() {}
        drop(listeners);
        assert!(!a.home.join("run/bridge.sock").exists()); assert!(!b.home.join("run/bridge.sock").exists());
        Ok::<_,Box<dyn std::error::Error+Send+Sync>>(())
    })
}

#[test]
#[ignore = "requires contained cargo xtask test-transport"]
fn foreground_bridge_lifecycle_and_cli() -> TestResult {
    let (root, binary, _) = fixture()?;
    let runtime = crate::client::runtime().map_err(|e| e.message)?;
    let (a, b) = runtime.block_on(async {
        let a = make(&root.join("source-account/.airship"), "box-a").await?;
        let b = make(&root.join("destination-account/.airship"), "box-b").await?;
        let ca = context(&a).await.map_err(|e| e.message)?;
        let cb = context(&b).await.map_err(|e| e.message)?;
        inventory::request(
            &a.writer,
            Request::Enroll(transport::Enrollment {
                endpoint: cb.identity.endpoint().clone(),
                certificate: cb.identity.certificate(),
            }),
        )
        .await?;
        inventory::request(
            &b.writer,
            Request::Enroll(transport::Enrollment {
                endpoint: ca.identity.endpoint().clone(),
                certificate: ca.identity.certificate(),
            }),
        )
        .await?;
        let homes = (a.home.clone(), b.home.clone());
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(homes)
    })?;
    fs::write(root.join("cluster.json"), json!({"box-b":b}).to_string())?;
    for (home, host) in [(&a, "box-a"), (&b, "box-b")] {
        fs::create_dir(home.join("bin"))?;
        symlink(&binary, home.join("bin/airship"))?;
        fs::write(home.join("config.json"),json!({"self":host,"framework":"none","hosts":{"box-a":{},"box-b":{"ssh":"box-b"},"box-c":{"ssh":"box-c"}}}).to_string())?;
    }
    let mut services = Vec::new();
    for home in [&a, &b] {
        let mut child = Owned::spawn(
            Command::new(&binary)
                .env("HOME", home.parent().ok_or("account home missing")?)
                .env(
                    "USER",
                    if home == &a {
                        "source-account"
                    } else {
                        "destination-account"
                    },
                )
                .env("AIRSHIP_HOME", home)
                .args(["service", "run", "--json"]),
        )?;
        let deadline = Instant::now() + Duration::from_secs(8);
        while !home.join("run/bridge.sock").exists() {
            if child.child.try_wait()?.is_some() {
                return Err(format!("service exited: {:?}", child.output()?).into());
            }
            if Instant::now() >= deadline {
                return Err("bridge readiness timeout".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            fs::metadata(home.join("run/bridge.sock"))?.mode() & 0o777,
            0o600
        );
        services.push(child);
    }
    let read = cli(&binary, &a, &["status", "--brief", "--host", "box-b"])?;
    assert!(read.ok, "{read:?}");
    assert_eq!(read.host, "box-b");
    let destination = b.parent().ok_or("destination home missing")?;
    fs::create_dir_all(destination.join("project/.git"))?;
    fs::write(destination.join("project/draft.txt"), "exact unsent answer")?;
    for requested in ["", "~", "~/"] {
        let folders = cli(
            &binary,
            &a,
            &["folders", "--path", requested, "--host", "box-b"],
        )?;
        assert!(folders.ok, "{folders:?}");
        assert_eq!(folders.host, "box-b");
        assert_eq!(folders.data["home"], json!(destination));
        assert_eq!(folders.data["path"], json!(destination));
        assert!(
            folders.data["entries"]
                .as_array()
                .ok_or("folder entries")?
                .iter()
                .any(|entry| entry["name"] == "project" && entry["repository"] == true)
        );
    }
    let project = cli(
        &binary,
        &a,
        &["folders", "--path", "~/project", "--host", "box-b"],
    )?;
    assert!(project.ok, "{project:?}");
    assert_eq!(project.data["path"], json!(destination.join("project")));
    let missing = cli(
        &binary,
        &a,
        &["folders", "--path", "~/missing", "--host", "box-b"],
    )?;
    assert_eq!(
        missing.error.ok_or("missing folder failure")?.code,
        "invalid_value"
    );
    assert_eq!(
        fs::read_to_string(destination.join("project/draft.txt"))?,
        "exact unsent answer"
    );
    let unchanged = cli(&binary, &a, &["status", "--host", "box-b"])?;
    assert!(unchanged.ok, "{unchanged:?}");
    assert_eq!(unchanged.data["hosts"][0]["units"], json!([]));
    let mutation = cli(
        &binary,
        &a,
        &[
            "ask",
            "--as",
            "sample",
            "--question",
            "remote",
            "--rec",
            "yes",
            "--host",
            "box-b",
        ],
    )?;
    assert!(mutation.ok, "{mutation:?}");
    assert_eq!(mutation.host, "box-b");
    let partial = cli(&binary, &a, &["status", "--brief", "--host", "all"])?;
    assert_eq!(partial.exit_code(), 8);
    assert_eq!(
        partial.data["hosts"]
            .as_array()
            .ok_or("hosts")?
            .iter()
            .filter(|host| host["reachable"] == true)
            .count(),
        2
    );
    assert!(
        partial.data["hosts"]
            .as_array()
            .ok_or("hosts")?
            .iter()
            .any(|host| host["id"] == "box-c"
                && host["reachable"] == false
                && host["error"].is_object())
    );
    let identity = fs::symlink_metadata(a.join("run/bridge.sock"))?;
    let duplicate = cli(&binary, &a, &["service", "run"])?;
    assert_eq!(duplicate.error.ok_or("owner error")?.code, "store_busy");
    let current = fs::symlink_metadata(a.join("run/bridge.sock"))?;
    assert_eq!(
        (identity.dev(), identity.ino()),
        (current.dev(), current.ino())
    );
    for home in [&a, &b] {
        let result = cli(&binary, home, &["service", "stop", "--operator"])?;
        assert!(result.ok, "{result:?}");
    }
    for child in services {
        assert!(child.output()?.status.success());
    }
    for home in [&a, &b] {
        assert!(!home.join("run/bridge.sock").exists());
        assert!(!home.join("run/service.sock").exists());
    }
    Ok(())
}

#[test]
fn fanout_retains_answered_reports_and_transport_errors() -> TestResult {
    let mut failed = Envelope::failure(
        "doctor",
        "box-b",
        error("requirement_missing", "missing fixture"),
    );
    failed.data =
        json!({"verdict":"fail","checks":[{"id":"fixture","title":"fixture","verdict":"fail"}]});
    let report = aggregate(
        CommandId::Doctor,
        "box-a",
        vec!["box-b".into()],
        BTreeMap::from([("box-b".into(), Ok(failed.clone()))]),
    )
    .map_err(|failure| failure.message)?;
    assert_eq!(report.exit_code(), 6);
    assert_eq!(report.data["verdict"], "fail");
    assert_eq!(report.data["checks"][0]["id"], "box-b.fixture");
    assert_eq!(report.data["hosts"][0]["host"], "box-b");
    let partial = aggregate(
        CommandId::Doctor,
        "box-a",
        vec!["box-b".into(), "box-c".into()],
        BTreeMap::from([
            ("box-b".into(), Ok(failed)),
            ("box-c".into(), Err(error("unreachable", "fixture offline"))),
        ]),
    )
    .map_err(|failure| failure.message)?;
    assert_eq!(partial.exit_code(), 8);
    assert_eq!(
        partial.data["checks"]
            .as_array()
            .ok_or("missing checks")?
            .len(),
        1
    );
    let failure = partial.error.ok_or("missing partial failure")?;
    assert_eq!(failure.details["hosts"]["box-c"]["code"], "unreachable");
    assert_eq!(failure.details["unreachable"], json!(["box-c"]));
    assert!(failure.details["hosts"].get("box-b").is_none());
    Ok(())
}

#[test]
fn fanout_framework_failure_keeps_validation_exit() -> TestResult {
    let mut failed = Envelope::failure(
        "framework validate",
        "box-b",
        error("framework_checks_failed", "fixture checks failed"),
    );
    failed.data = json!({"verdict":"fail","checks":[{"id":"fixture","title":"fixture"}]});
    let report = aggregate(
        CommandId::FrameworkValidate,
        "box-a",
        vec!["box-b".into()],
        BTreeMap::from([("box-b".into(), Ok(failed))]),
    )
    .map_err(|failure| failure.message)?;
    assert_eq!(report.exit_code(), 14);
    assert_eq!(report.data["checks"][0]["title"], "box-b.fixture");
    Ok(())
}
