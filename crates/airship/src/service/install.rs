use super::*;
use airship_engine::{
    identity::PeerCredentials,
    install::{self, Options, Resource},
};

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
        options: options(invocation)?,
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
    })
}

pub(super) async fn dispatch(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
) -> DispatchResult {
    external(caller)?;
    if caller.restrictions().read_only {
        return Err(error("operator_only", "read-only caller cannot initialize"));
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
            Ok((data, None))
        }
        _ => Err(error("internal", "unexpected installation reply")),
    }
}

pub fn bootstrap(home: &Path, invocation: &Invocation) -> Result<Value, ErrorRecord> {
    let initial = install::initial_host(home)?;
    let (own, roots) = admit_run(home, &initial, &NativeProcessInspector)?;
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
    external(&caller)?;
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
            Authorization::for_caller(&caller, false, None)
                .map_err(storage_error)?
                .at_policy(policy),
            paths.home(),
        )?))
        .map_err(storage_error)?;
    let data = match reply {
        DbReply::Installed(result) => result?,
        _ => return Err(error("internal", "unexpected installation reply")),
    };
    drop(writer);
    if data["scheduler"] == true {
        let state = install::state(paths.home())
            .map_err(storage_error)?
            .ok_or_else(|| error("internal", "installation receipt is missing"))?;
        for registration in state.outside.iter().filter(|r| r.label.contains("service")) {
            let backend = if cfg!(target_os = "macos") {
                install::manager::Backend::Launchd
            } else {
                install::manager::Backend::Systemd
            };
            let manager = install::manager::NativeManager::new(install::manager::OwnedDefinition {
                path: registration.path.clone(),
                digest: registration.digest.clone(),
                label: registration.label.clone(),
                uid: own.identity.uid,
                backend,
            });
            manager
                .apply(install::manager::Action::Register)
                .and_then(|()| manager.apply(install::manager::Action::Start))
                .map_err(|e| error("internal", e.to_string()))?;
        }
    }
    Ok(data)
}
