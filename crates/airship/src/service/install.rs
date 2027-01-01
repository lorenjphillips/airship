use super::*;
use airship_engine::{
    identity::PeerCredentials,
    install::{self, Options, Resource},
};
use std::os::unix::fs::MetadataExt;

fn options(invocation: &Invocation) -> Result<Options, ErrorRecord> {
    if flag(invocation, "scheduler") && flag(invocation, "no_scheduler") {
        return Err(error("bad_args", "choose --scheduler or --no-scheduler"));
    }
    if flag(invocation, "unattended")
        && invocation
            .arguments
            .get("permissions")
            .is_some_and(|p| p != "unattended")
    {
        return Err(error("bad_args", "conflicting permission options"));
    }
    Ok(Options {
        framework: invocation
            .arguments
            .get("framework")
            .and_then(Value::as_str)
            .map(String::from),
        permissions: if flag(invocation, "unattended") {
            Some("unattended".into())
        } else {
            invocation
                .arguments
                .get("permissions")
                .and_then(Value::as_str)
                .map(String::from)
        },
        confirmation: invocation
            .arguments
            .get("confirm")
            .and_then(Value::as_str)
            .map(String::from),
        scheduler: if flag(invocation, "scheduler") {
            Some(true)
        } else if flag(invocation, "no_scheduler") {
            Some(false)
        } else {
            None
        },
        host_mode: flag(invocation, "host_mode"),
        controller_id: None,
    })
}
fn user_home() -> Result<PathBuf, ErrorRecord> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| error("invalid_value", "HOME must be absolute"))
}
fn request(
    invocation: &Invocation,
    authorization: Authorization,
    home: &Path,
) -> Result<install::Request, ErrorRecord> {
    Ok(install::Request {
        authorization,
        options: {
            let mut options = options(invocation)?;
            options.controller_id = Some(install::initial_host(home)?);
            options
        },
        resources: airship_framework_default::RESOURCES
            .iter()
            .map(|r| Resource {
                path: r.path.into(),
                bytes: r.bytes.into(),
                executable: r.executable,
            })
            .collect(),
        terminfo: if invocation.options.get("dry_run") == Some(&json!(true)) {
            Vec::new()
        } else {
            install::terminfo::compile(home)
        },
        user_home: user_home()?,
        executable: std::env::current_exe().map_err(|e| error("internal", e.to_string()))?,
        dry_run: invocation.options.get("dry_run") == Some(&json!(true)),
        manager: Arc::new(install::manager::NativeServiceManager),
        tmux_executable: None,
    })
}

pub(super) async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> DispatchResult {
    external(caller)?;
    if caller.restrictions().read_only {
        return Err(error("operator_only", "read-only caller cannot initialize"));
    }
    if service.host == "local"
        && service.home.join("identity").exists()
        && invocation.options.get("dry_run") != Some(&json!(true))
    {
        let target = install::initial_host(&service.home)?;
        config::rotate_controller(service, caller, &target).await?;
    }
    let request = request(
        invocation,
        Authorization::for_caller(caller, false, None)
            .map_err(storage_error)?
            .at_policy(framework::policy(service).await?),
        &service.home,
    )?;
    let reply = service
        .writer
        .submit(DbRequest::Install(request))
        .await
        .map_err(storage_error)?;
    match reply {
        DbReply::Installed(result) => {
            let mut data = result?;
            if data["scheduler"] == true && data["dry_run"] != true {
                data["services_pending"] = json!(true);
            }
            if data["dry_run"] != true {
                match airship_engine::transport::inventory::request(
                    &service.writer,
                    airship_engine::transport::inventory::Request::InitializeIdentity,
                )
                .await
                .map_err(storage_error)?
                {
                    airship_engine::transport::inventory::Reply::Identity(enrollment) => {
                        data["enrollment"] = serde_json::to_value(enrollment)
                            .map_err(|_| error("internal", "identity encoding failed"))?
                    }
                    _ => return Err(error("internal", "unexpected service identity reply")),
                }
            }
            if !data["controller_renamed"].is_null() {
                service.stop.send_replace(true);
            }
            Ok((data, None))
        }
        _ => Err(error("internal", "unexpected installation reply")),
    }
}

pub fn bootstrap(home: &Path, invocation: &Invocation) -> Result<Value, ErrorRecord> {
    bootstrap_inner(home, invocation, None)
}

pub fn bootstrap_enrolled(
    home: &Path,
    invocation: &Invocation,
    payload: airship_engine::host::deploy::Bootstrap,
) -> Result<Value, ErrorRecord> {
    if let Some(enrollment) =
        airship_engine::transport::inventory::existing_bootstrap(home, &payload)
            .map_err(storage_error)?
    {
        if std::os::unix::net::UnixStream::connect(home.join("run/service.sock")).is_err() {
            return bootstrap_inner(home, invocation, Some(payload));
        }

        return Ok(
            json!({"host":payload.document["self"],"enrollment":enrollment,"unchanged":true}),
        );
    }
    bootstrap_inner(home, invocation, Some(payload))
}

fn bootstrap_inner(
    home: &Path,
    invocation: &Invocation,
    bootstrap: Option<airship_engine::host::deploy::Bootstrap>,
) -> Result<Value, ErrorRecord> {
    let initial = if let Some(payload) = &bootstrap {
        payload.validate(home)?.to_owned()
    } else if home.join("state/control.sqlite3").exists() {
        Config::load(home)?.host
    } else {
        install::initial_host(home)?
    };
    let (own, roots) = if bootstrap.is_some() {
        install::manager::refuse_test_services().map_err(|_| {
            error(
                "invalid_value",
                "native bootstrap requires injected service operations in tests",
            )
        })?;
        (
            NativeProcessInspector
                .inspect(std::process::id())
                .map_err(|e| error("caller_unverified", e.to_string()))?,
            Vec::new(),
        )
    } else {
        admit_run(home, &initial, &NativeProcessInspector)?
    };
    let caller = identity::verify_local(
        PeerCredentials {
            uid: own.identity.uid,
            gid: own.gid,
            pid: Some(own.identity.pid),
        },
        &NativeProcessInspector,
        &scope(&initial, own.identity.uid, &roots),
    )
    .map_err(|e| error(e.code(), e.to_string()))?;
    if bootstrap.is_none() {
        external(&caller)?;
    }
    let options = options(invocation)?;
    let saved = install::state(home).map_err(storage_error)?;
    if invocation.options.get("dry_run") == Some(&json!(true)) {
        return install::preview(home, &initial, &options, &user_home()?, saved.as_ref());
    }
    let paths =
        Paths::resolve(home, own.identity.uid).map_err(|e| error("internal", e.to_string()))?;
    let writer = Writer::open(
        paths.clone(),
        initial,
        Arc::new(SystemClock),
        DecisionLimits::default(),
    )
    .map_err(storage_error)?;
    let (authorization, enrollment) = if let Some(payload) = bootstrap {
        match writer
            .submit_blocking(DbRequest::Transport(
                airship_engine::transport::inventory::Request::Bootstrap(payload),
            ))
            .map_err(storage_error)?
        {
            DbReply::Transport(airship_engine::transport::inventory::Reply::Bootstrap {
                enrollment,
                authorization,
            }) => (authorization, Some(enrollment)),
            _ => return Err(error("internal", "unexpected bootstrap enrollment reply")),
        }
    } else {
        (
            Authorization::for_caller(&caller, false, None).map_err(storage_error)?,
            None,
        )
    };
    let policy = match writer
        .submit_blocking(DbRequest::Framework(
            airship_engine::framework::jobs::Request::Policy,
        ))
        .map_err(storage_error)?
    {
        DbReply::Framework(airship_engine::framework::jobs::Reply::Policy(policy)) => policy,
        _ => return Err(error("internal", "unexpected policy reply")),
    };
    let reply = writer
        .submit_blocking(DbRequest::Install(request(
            invocation,
            authorization.at_policy(policy),
            paths.home(),
        )?))
        .map_err(storage_error)?;
    let mut data = match reply {
        DbReply::Installed(result) => result?,
        _ => return Err(error("internal", "unexpected installation reply")),
    };
    let enrollment = match enrollment {
        Some(enrollment) => enrollment,
        None => match writer
            .submit_blocking(DbRequest::Transport(
                airship_engine::transport::inventory::Request::InitializeIdentity,
            ))
            .map_err(storage_error)?
        {
            DbReply::Transport(airship_engine::transport::inventory::Reply::Identity(
                enrollment,
            )) => enrollment,
            _ => return Err(error("internal", "unexpected service identity reply")),
        },
    };
    data["enrollment"] = serde_json::to_value(enrollment)
        .map_err(|_| error("internal", "identity encoding failed"))?;
    drop(writer);
    if data["scheduler"] == true {
        let state = install::state(paths.home())
            .map_err(storage_error)?
            .ok_or_else(|| error("internal", "installation receipt is missing"))?;
        let tmux = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|p| p.is_absolute())
            .map(|p| p.join("tmux"))
            .find(|p| p.is_file())
            .ok_or_else(|| error("runtime_not_installed", "tmux is unavailable"))?;
        let environment = [
            ("HOME".into(), user_home()?.into_os_string()),
            (
                "AIRSHIP_TEST_NO_SERVICES".into(),
                std::env::var_os("AIRSHIP_TEST_NO_SERVICES").unwrap_or_default(),
            ),
        ]
        .into_iter()
        .collect();
        let socket = install::socket(&paths, &user_home()?)?;
        let client = airship_engine::host::tmux::Client::new(tmux, socket, environment)
            .map_err(|e| error("internal", e.to_string()))?;
        let running = client
            .foreign()
            .running()
            .map_err(|e| error("internal", e.to_string()))?;
        let deferred = install::manager::activate(
            &state,
            own.identity.uid,
            &install::manager::NativeServiceManager,
            running,
        )
        .map_err(|e| error("internal", e.to_string()))?;
        if deferred {
            data["rehost_pending"] = json!(true);
        }
    }
    Ok(data)
}

pub(super) async fn uninstall(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
) -> DispatchResult {
    external(caller)?;
    if caller.restrictions().read_only {
        return Err(error("operator_only", "read-only caller cannot uninstall"));
    }
    let dry_run = invocation.options.get("dry_run") == Some(&json!(true));
    if service.maintenance_owner && !dry_run {
        service
            .writer
            .submit(DbRequest::UninstallHandoff)
            .await
            .map_err(storage_error)?;
        let home = service.home.clone();
        let result = tokio::task::spawn_blocking(move || finish_uninstall(&home))
            .await
            .map_err(|e| error("internal", e.to_string()))?;
        service.stop.send_replace(true);
        return result.map(|data| (data, None));
    }
    let keep_data = flag(invocation, "keep_data");
    if let DbReply::Moves(airship_engine::moves::Reply::Active(true)) = service
        .writer
        .submit(DbRequest::Moves(airship_engine::moves::Request::Active))
        .await
        .map_err(storage_error)?
    {
        return Err(error(
            "move_in_progress",
            "resolve active moves before uninstalling",
        ));
    }
    let snapshot = units::snapshot(service).await?;
    let managed = snapshot
        .units
        .iter()
        .filter(|u| u.closed.is_none())
        .map(|u| (u.name.clone(), u.launch_id.clone()))
        .collect::<Vec<_>>();
    let live = snapshot
        .units
        .iter()
        .filter(|u| u.closed.is_none())
        .cloned()
        .collect::<Vec<_>>();
    if !live.is_empty() && !flag(invocation, "stop_units") {
        let mut failure = error(
            "units_running",
            "uninstall requires --stop-units while units exist",
        );
        failure.details = json!({"units":live.iter().map(|u| &u.name).collect::<Vec<_>>()});
        return Err(failure);
    }
    if dry_run && !live.is_empty() {
        let preview = install::uninstall::preview(&service.home, keep_data, true)
            .map_err(storage_error)??;
        return Ok((preview, None));
    }
    if !dry_run
        && install::state(&service.home)
            .map_err(storage_error)?
            .is_some_and(|s| s.outside.iter().any(|r| r.label != "terminfo"))
    {
        install::manager::refuse_test_services()
            .map_err(|e| error("invalid_value", e.to_string()))?;
    }
    if !dry_run {
        service
            .maintenance
            .store(true, std::sync::atomic::Ordering::Release);
    }
    let result = async {
        let context = service
            .units
            .as_ref()
            .ok_or_else(|| error("internal", "unit context unavailable"))?;
        let _guard = context.gate.lock().await;
        let server = context.launcher.server.clone();
        let uid = service.uid;
        let tmux = if dry_run {
            None
        } else if !units::executable("tmux").is_file() {
            if !managed.is_empty()
                || install::state(&service.home)
                    .map_err(storage_error)?
                    .is_some_and(|state| {
                        state
                            .outside
                            .iter()
                            .any(|record| record.label.contains("tmux"))
                    })
            {
                return Err(error(
                    "runtime_not_installed",
                    "tmux is needed to verify the installed server",
                ));
            }
            None
        } else {
            tokio::task::spawn_blocking(move || {
                server.record_teardown(&managed, uid, &std::env::temp_dir())
            })
            .await
            .map_err(|e| error("internal", e.to_string()))?
            .map_err(|e| error("not_managed", e.to_string()))?
        };
        for unit in live {
            let launcher = context.launcher.clone();
            tokio::task::spawn_blocking(move || launcher.close(&unit))
                .await
                .map_err(|e| error("internal", e.to_string()))?
                .map_err(storage_error)?;
        }
        let reply = service
            .writer
            .submit(DbRequest::Uninstall(install::uninstall::Request {
                authorization: Authorization::for_caller(caller, false, None)
                    .map_err(storage_error)?
                    .at_policy(framework::policy(service).await?),
                keep_data,
                dry_run,
                tmux,
            }))
            .await
            .map_err(storage_error)?;
        match reply {
            DbReply::Uninstalled(result) => {
                let (data, plan) = result?;
                if let Some(plan) = plan {
                    *service
                        .uninstall
                        .lock()
                        .map_err(|_| error("internal", "maintenance state unavailable"))? =
                        Some(plan);
                    start_maintenance_owner(&service.home)?;
                    service.stop.send_replace(true);
                }
                Ok((data, None))
            }
            _ => Err(error("internal", "unexpected uninstall reply")),
        }
    }
    .await;
    if result.is_err() {
        service
            .maintenance
            .store(false, std::sync::atomic::Ordering::Release);
    }
    result
}

pub fn offline_uninstall(home: &Path, invocation: &Invocation) -> Result<Value, ErrorRecord> {
    let host = Config::load(home)?.host;
    let (own, roots) = admit_run(home, &host, &NativeProcessInspector)?;
    let caller = identity::verify_local(
        PeerCredentials {
            uid: own.identity.uid,
            gid: own.gid,
            pid: Some(own.identity.pid),
        },
        &NativeProcessInspector,
        &scope(&host, own.identity.uid, &roots),
    )
    .map_err(|e| error(e.code(), e.to_string()))?;
    external(&caller)?;
    if invocation.options.get("dry_run") == Some(&json!(true)) {
        return install::uninstall::preview(
            home,
            flag(invocation, "keep_data"),
            flag(invocation, "stop_units"),
        )
        .map_err(storage_error)?;
    }
    if install::uninstall::pending(home).map_err(storage_error)?
        && !install::uninstall::completed(home).map_err(storage_error)?
    {
        return finish_uninstall(home);
    }
    if install::state(home)
        .map_err(storage_error)?
        .is_some_and(|state| {
            state
                .outside
                .iter()
                .any(|record| record.label != "terminfo")
        })
    {
        install::manager::refuse_test_services()
            .map_err(|e| error("invalid_value", e.to_string()))?;
    }
    let paths =
        Paths::resolve(home, own.identity.uid).map_err(|e| error("internal", e.to_string()))?;
    let writer = Arc::new(
        Writer::open(
            paths.clone(),
            host,
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )
        .map_err(storage_error)?,
    );
    let context = units::initialize(
        paths.clone(),
        writer.clone(),
        Arc::new(std::sync::RwLock::new(roots)),
        Config::load(home)?.framework,
    )?;
    let snapshot = match writer
        .submit_blocking(DbRequest::Units(airship_engine::units::Request::Read))
        .map_err(storage_error)?
    {
        DbReply::Units(airship_engine::units::Reply::Snapshot(snapshot)) => snapshot,
        _ => return Err(error("internal", "unexpected unit snapshot")),
    };
    let live = snapshot
        .units
        .iter()
        .filter(|u| u.closed.is_none())
        .collect::<Vec<_>>();
    if !live.is_empty() && !flag(invocation, "stop_units") {
        return Err(error(
            "units_running",
            "uninstall requires --stop-units while units exist",
        ));
    }
    let managed = live
        .iter()
        .map(|u| (u.name.clone(), u.launch_id.clone()))
        .collect::<Vec<_>>();
    let tmux = if units::executable("tmux").is_file() {
        context
            .launcher
            .server
            .record_teardown(&managed, own.identity.uid, &std::env::temp_dir())
            .map_err(|e| error("not_managed", e.to_string()))?
    } else {
        if install::state(home)
            .map_err(storage_error)?
            .is_some_and(|s| s.outside.iter().any(|r| r.label.contains("tmux")))
        {
            return Err(error(
                "runtime_not_installed",
                "tmux is needed to verify the installed server",
            ));
        }
        None
    };
    for unit in live {
        context.launcher.close(unit).map_err(storage_error)?;
    }
    drop(context);
    let policy = match writer
        .submit_blocking(DbRequest::Framework(
            airship_engine::framework::jobs::Request::Policy,
        ))
        .map_err(storage_error)?
    {
        DbReply::Framework(airship_engine::framework::jobs::Reply::Policy(policy)) => policy,
        _ => return Err(error("internal", "unexpected policy reply")),
    };
    let reply = writer
        .submit_blocking(DbRequest::Uninstall(install::uninstall::Request {
            authorization: Authorization::for_caller(&caller, false, None)
                .map_err(storage_error)?
                .at_policy(policy),
            keep_data: flag(invocation, "keep_data"),
            dry_run: invocation.options.get("dry_run") == Some(&json!(true)),
            tmux,
        }))
        .map_err(storage_error)?;
    let (data, plan) = match reply {
        DbReply::Uninstalled(result) => result?,
        _ => return Err(error("internal", "unexpected uninstall reply")),
    };
    drop(writer);
    if plan.is_some() {
        return finish_uninstall(home);
    }
    Ok(data)
}

pub fn finish_uninstall(home: &Path) -> Result<Value, ErrorRecord> {
    let uid = std::fs::metadata(home)
        .map_err(|e| error("internal", e.to_string()))?
        .uid();
    let paths = Paths::resolve(home, uid).map_err(|e| error("internal", e.to_string()))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut delay = retry::Delay::new(Duration::from_millis(25), Duration::from_secs(1));
    loop {
        match install::uninstall::complete(&paths, &install::manager::NativeServiceManager) {
            Ok(data) => return Ok(data),
            Err(airship_engine::storage::Error::Paths(airship_engine::paths::Error::OwnerBusy))
                if wait_for_owner(deadline, &mut delay) => {}
            Err(failure) => return Err(storage_error(failure)),
        }
    }
}

fn wait_for_owner(deadline: std::time::Instant, delay: &mut retry::Delay) -> bool {
    let left = deadline.saturating_duration_since(std::time::Instant::now());
    std::thread::sleep(delay.next().min(left));
    std::time::Instant::now() < deadline
}

fn start_maintenance_owner(home: &Path) -> Result<(), ErrorRecord> {
    use std::process::{Command, Stdio};
    let executable = std::env::current_exe().map_err(|e| error("internal", e.to_string()))?;
    Command::new(executable)
        .arg("_uninstall-owner")
        .env("AIRSHIP_HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| error("internal", e.to_string()))?;
    Ok(())
}

pub fn maintenance_owner() -> Result<Value, ErrorRecord> {
    let home = airship_engine::config::home();
    let config = Config::load(&home)?;
    let runtime = crate::client::runtime()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut delay = retry::Delay::new(Duration::from_millis(25), Duration::from_secs(1));
    loop {
        match runtime.block_on(super::run_inner(&home, &config, false, true)) {
            Err(failure)
                if failure.code == "store_busy" && wait_for_owner(deadline, &mut delay) => {}
            result => return result,
        }
    }
}
