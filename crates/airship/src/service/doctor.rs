use super::*;
use airship_engine::{
    config::{document::Document, permissions::Mode},
    doctor::{
        Check, Level, Report, power,
        probe::{self, NativeRunner, Runner},
    },
    framework::Loader,
    runtimes::{ReadAdapter, roster, signin},
};

fn framework_row(home: &Path, settings: &Value) -> Check {
    let mut loader = Loader::new(home);
    loader.bundled = airship_framework_default::RESOURCES
        .iter()
        .map(|r| (r.path, r.bytes))
        .collect();
    loader.native_modes = airship_framework_default::NATIVE_MODES
        .iter()
        .copied()
        .collect();
    loader.setting_overrides = settings["framework_settings"].clone();
    match loader.load(
        settings["framework"].as_str().unwrap_or("default"),
        &settings["framework_overrides"],
    ) {
        Ok(_) => Check::new("framework", Level::Pass, "Configured framework is valid"),
        Err(failure) => Check::new("framework", Level::Fail, "Configured framework is invalid")
            .detail(failure.message)
            .remedy(failure.hint),
    }
}

fn local_files(home: &Path, host: &str, uid: u32, runner: &dyn Runner) -> Vec<Check> {
    let mut rows = Vec::new();
    match airship_engine::install::state(home) {
        Ok(Some(state)) => {
            rows.push(Check::new("init", Level::Pass, "Airship is initialized"));
            rows.push(Check::new(
                "scheduler",
                if state.scheduler {
                    Level::Pass
                } else {
                    Level::Info
                },
                if state.scheduler {
                    "Host service manager is configured"
                } else {
                    "Host service manager registration is disabled"
                },
            ));
        }
        Ok(None) => rows.push(
            Check::new("init.missing", Level::Fail, "Airship is not initialized")
                .remedy("airship init"),
        ),
        Err(_) => rows.push(
            Check::new("init", Level::Fail, "Installation state could not be read")
                .remedy("airship migrate check"),
        ),
    }
    match Document::load(home).and_then(|document| {
        document
            .resolved(Some(host), "", home)
            .map(|resolved| (document, resolved))
    }) {
        Ok((document, settings)) => {
            rows.push(Check::new("config", Level::Pass, "Configuration is valid"));
            if !document.controller {
                rows.push(Check::new(
                    "config.digest",
                    Level::Pass,
                    "host.json digest matches",
                ));
            }
            rows.extend(
                document
                    .warnings
                    .into_iter()
                    .map(|warning| Check::new("config.unknown", Level::Warn, warning.message)),
            );
            let mode = Mode::parse(
                settings["hosts"][host]["permissions"]["mode"]
                    .as_str()
                    .unwrap_or("ask"),
            );
            match mode {
                Ok(mode) => rows.push(
                    Check::new(
                        "permissions",
                        if mode == Mode::Unattended {
                            Level::Warn
                        } else {
                            Level::Pass
                        },
                        format!("Permission mode: {}", mode.label()),
                    )
                    .remedy(format!("airship host set {host} --permissions ask")),
                ),
                Err(_) => rows.push(Check::new(
                    "permissions",
                    Level::Fail,
                    "Host permission mode is invalid",
                )),
            }
            rows.push(framework_row(home, &settings));
        }
        Err(failure) => rows.push(
            Check::new("config.invalid", Level::Fail, "Configuration is invalid")
                .detail(failure.message)
                .remedy("airship config validate"),
        ),
    }
    for (id, path) in [
        ("storage.home", home.to_owned()),
        ("storage.run", home.join("run")),
        ("storage.state", home.join("state")),
    ] {
        let valid = std::fs::symlink_metadata(path).is_ok_and(|m| {
            m.is_dir() && !m.file_type().is_symlink() && m.uid() == uid && m.mode() & 0o077 == 0
        });
        rows.push(
            Check::new(
                id,
                if valid { Level::Pass } else { Level::Fail },
                if valid {
                    "Private state directory is owned and protected"
                } else {
                    "Private state directory ownership or mode is invalid"
                },
            )
            .remedy("restore owner-only state directory access after inspecting ownership"),
        );
    }
    let version = probe::text(runner, "tmux", &["-V"]);
    let tmux_ok = version
        .as_deref()
        .is_some_and(|value| airship_engine::doctor::version_at_least(value, (3, 2)));
    rows.push(
        Check::new(
            "tmux.version",
            if tmux_ok { Level::Pass } else { Level::Fail },
            if tmux_ok {
                "tmux 3.2 or newer"
            } else {
                "tmux is unavailable or too old"
            },
        )
        .remedy("install tmux 3.2 or newer"),
    );
    if cfg!(target_os = "macos") {
        rows.extend(power::rows(power::probe(
            runner,
            true,
            &std::env::var("USER").unwrap_or_default(),
        )));
    } else if cfg!(target_os = "linux") {
        let lingering = probe::text(
            runner,
            "loginctl",
            &[
                "show-user",
                &uid.to_string(),
                "--property=Linger",
                "--value",
            ],
        );
        rows.push(
            Check::new(
                "scheduler.linger",
                if lingering
                    .as_deref()
                    .is_some_and(|value| value.trim() == "yes")
                {
                    Level::Pass
                } else {
                    Level::Warn
                },
                "User service lingering",
            )
            .remedy("ask an administrator to enable user lingering"),
        );
    }
    rows
}

async fn shell_probe(
    adapter: ReadAdapter,
    kind: &str,
) -> Result<airship_engine::host::probe::Output, ErrorRecord> {
    let argv = roster::native_argv(adapter, kind);
    tokio::task::spawn_blocking(move || {
        let mut arguments = vec![
            "-c".into(),
            "exec \"$@\" 2>&1".into(),
            "airship-probe".into(),
        ];
        arguments.extend(argv);
        NativeRunner
            .run("/bin/sh", &arguments, Duration::from_secs(5))
            .map(|output| airship_engine::host::probe::Output {
                stdout: output.stdout,
                stderr: Vec::new(),
                exit: Some(if output.success { 0 } else { 1 }),
            })
            .map_err(|_| error("not_ready", "shell-context runtime probe is unavailable"))
    })
    .await
    .map_err(|_| error("internal", "runtime diagnostic worker failed"))?
}

pub(super) async fn local(service: &Service) -> Result<Vec<Check>, ErrorRecord> {
    let home = service.home.clone();
    let host = service.host.clone();
    let uid = service.uid;
    let mut rows =
        tokio::task::spawn_blocking(move || local_files(&home, &host, uid, &NativeRunner))
            .await
            .map_err(|_| error("internal", "local diagnostic worker failed"))?;
    rows.push(Check::new("service", Level::Pass, "Host service answered"));
    match service.status().await {
        Ok(status) => {
            rows.push(Check::new(
                "storage",
                Level::Pass,
                "Storage writer answered",
            ));
            rows.push(Check::new(
                "storage.generation",
                if status.cursor.generation == service.generation {
                    Level::Pass
                } else {
                    Level::Fail
                },
                "Storage generation matches the running service",
            ));
            rows.push(Check::new(
                "storage.schema",
                Level::Pass,
                "Storage schema is compatible with the running service",
            ));
            rows.push(airship_engine::doctor::clock(
                status.clock_lag,
                status.clock_floor,
                SystemClock.now(),
            ));
        }
        Err(failure) => rows.push(
            Check::new("storage", Level::Fail, "Storage writer could not answer")
                .detail(failure.message),
        ),
    }
    let Some(context) = &service.units else {
        rows.push(Check::new(
            "runtime.context",
            Level::Warn,
            "Runtime diagnostic context is unavailable",
        ));
        return Ok(rows);
    };
    let managed = context
        .launcher
        .server
        .on_blocking_pool(|server| server.read().running())
        .await;
    for (name, adapter) in &context.read_adapters {
        if !roster::visible(name, std::env::var("AIRSHIP_TEST").as_deref() == Ok("1")) {
            continue;
        }
        let version = match &managed {
            Ok(true) => super::runtime_cmds::native_probe(service, *adapter, "version", None).await,
            Ok(false) => shell_probe(*adapter, "version").await,
            Err(_) => Err(error(
                "not_ready",
                "managed tmux context could not be inspected",
            )),
        };
        let installed = version.as_ref().is_ok_and(|output| output.exit == Some(0));
        rows.push(
            Check::new(
                &format!("runtime.{name}"),
                if installed { Level::Pass } else { Level::Warn },
                if installed {
                    format!("{name} is installed")
                } else {
                    format!("{name} is unavailable in the selected context")
                },
            )
            .remedy(format!("install {name} and check the runtime PATH")),
        );
        let status = if installed {
            match &managed {
                Ok(true) => {
                    super::runtime_cmds::native_probe(service, *adapter, "status", None).await
                }
                Ok(false) => shell_probe(*adapter, "status").await,
                Err(_) => Err(error("not_ready", "managed context unavailable")),
            }
            .ok()
            .and_then(|output| {
                signin::status(*adapter, output.exit, &output.stdout, &output.stderr)
            })
        } else {
            None
        };
        let scope = if matches!(&managed, Ok(false)) {
            "calling shell"
        } else {
            "managed tmux"
        };
        rows.push(
            Check::new(
                &format!("runtime.{name}.login"),
                match status {
                    Some(true) => Level::Pass,
                    Some(false) => Level::Warn,
                    None => Level::Info,
                },
                match status {
                    Some(true) => format!("{name} is signed in ({scope})"),
                    Some(false) => format!("{name} is not signed in ({scope})"),
                    None => format!("{name} sign-in is unknown ({scope})"),
                },
            )
            .remedy(format!(
                "airship runtimes sign-in {name} --host {}",
                service.host
            )),
        );
    }
    Ok(rows)
}

pub(super) async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> DispatchResult {
    if flag(invocation, "live") && !flag(invocation, "canary") {
        return Err(error("bad_args", "--live requires --canary"));
    }
    if flag(invocation, "repair") {
        external(caller)?;
        return Err(ErrorRecord::not_implemented(
            "audited recovery of missing unit state from verified terminal evidence",
        ));
    }
    if flag(invocation, "canary") {
        return Err(ErrorRecord::not_implemented(
            "durable canary lifecycle and owned teardown",
        ));
    }
    let mut rows = local(service).await?;
    if flag(invocation, "mesh") {
        rows.extend(super::host_cmds::mesh(service, caller).await?);
    }
    Ok((Report::new(rows, flag(invocation, "strict")).value()?, None))
}
