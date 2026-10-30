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

async fn runtime_rows(
    service: &Service,
    name: &str,
    adapter: ReadAdapter,
    managed: Option<bool>,
) -> Vec<Check> {
    let mut rows = Vec::new();
    let version = match managed {
        Some(true) => super::runtime_cmds::native_probe(service, adapter, "version", None).await,
        Some(false) => shell_probe(adapter, "version").await,
        None => Err(error(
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
        .detail(
            version
                .as_ref()
                .ok()
                .and_then(|output| roster::native_version(&output.stdout, &output.stderr))
                .unwrap_or_default(),
        )
        .remedy(format!("install {name} and check the runtime PATH")),
    );
    let status = if installed {
        match managed {
            Some(true) => super::runtime_cmds::native_probe(service, adapter, "status", None).await,
            Some(false) => shell_probe(adapter, "status").await,
            None => Err(error("not_ready", "managed context unavailable")),
        }
        .ok()
        .and_then(|output| signin::status(adapter, output.exit, &output.stdout, &output.stderr))
    } else {
        None
    };
    let scope = if matches!(managed, Some(false)) {
        "calling shell"
    } else {
        "managed tmux"
    };
    let comparison = if cfg!(target_os = "macos")
        && managed == Some(true)
        && signin::compare_shell_context(adapter)
    {
        let shell = shell_probe(adapter, "status")
            .await
            .ok()
            .and_then(|output| {
                signin::status(adapter, output.exit, &output.stdout, &output.stderr)
            });
        signin::context_diagnostic(adapter, status, shell)
    } else {
        None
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
    if let Some(detail) = comparison
        && let Some(row) = rows.last_mut()
    {
        row.detail = detail;
    }
    rows
}

pub(super) async fn local(service: &Service) -> Result<Vec<Check>, ErrorRecord> {
    let home = service.home.clone();
    let host = service.host.clone();
    let uid = service.uid;
    let files = tokio::task::spawn_blocking(move || local_files(&home, &host, uid, &NativeRunner));
    let mut rows = Vec::new();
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
        rows.extend(
            files
                .await
                .map_err(|_| error("internal", "local diagnostic worker failed"))?,
        );
        return Ok(rows);
    };
    let managed = context
        .launcher
        .server
        .on_blocking_pool(|server| server.read().running())
        .await;
    let managed = managed.ok();
    let probes = context
        .read_adapters
        .iter()
        .filter(|(name, _)| {
            roster::visible(name, std::env::var("AIRSHIP_TEST").as_deref() == Ok("1"))
        })
        .map(|(name, adapter)| runtime_rows(service, name, *adapter, managed))
        .collect();
    for checks in super::runtime_cmds::gather(probes).await {
        rows.extend(checks);
    }
    rows.extend(
        files
            .await
            .map_err(|_| error("internal", "local diagnostic worker failed"))?,
    );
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
    let mut canary = if flag(invocation, "canary") {
        canaries(service, caller, flag(invocation, "live")).await?
    } else {
        Vec::new()
    };
    let mut repaired = if flag(invocation, "repair") {
        external(caller)?;
        repair(service, caller).await?
    } else {
        Vec::new()
    };
    let mut rows = local(service).await?;
    rows.append(&mut repaired);
    rows.append(&mut canary);
    if flag(invocation, "mesh") {
        rows.extend(super::host_cmds::mesh(service, caller).await?);
    }
    Ok((Report::new(rows, flag(invocation, "strict")).value()?, None))
}

fn canary_rows(runtime: &str, data: &Value) -> Result<Vec<Check>, ErrorRecord> {
    let steps = data["steps"]
        .as_array()
        .filter(|steps| !steps.is_empty())
        .ok_or_else(|| error("internal", "canary returned no steps"))?;
    let mut rows = Vec::new();
    for step in steps {
        let name = step["name"]
            .as_str()
            .filter(|name| !name.is_empty() && name.len() <= 200)
            .ok_or_else(|| error("internal", "canary omitted its step name"))?;
        let ok = step["ok"]
            .as_bool()
            .ok_or_else(|| error("internal", "canary omitted its step outcome"))?;
        let ms = step["ms"]
            .as_u64()
            .ok_or_else(|| error("internal", "canary omitted its step duration"))?;
        let slug: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        rows.push(
            Check::new(
                &format!("canary.{runtime}.{}", slug.trim_matches('-')),
                if ok { Level::Pass } else { Level::Fail },
                format!("{runtime} canary: {name} ({ms} ms)"),
            )
            .detail(step["detail"].as_str().unwrap_or_default())
            .remedy(format!("airship tour --runtime {runtime}")),
        );
    }
    Ok(rows)
}

async fn canaries(
    service: &Service,
    caller: &mut VerifiedCaller,
    live: bool,
) -> Result<Vec<Check>, ErrorRecord> {
    let runtimes = if live {
        service
            .units
            .as_ref()
            .ok_or_else(|| error("not_ready", "runtime context is unavailable"))?
            .runtimes
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    } else {
        vec!["stub".into()]
    };
    let mut rows = Vec::new();
    for runtime in runtimes {
        let invocation = Invocation {
            command: CommandId::Tour,
            arguments: [
                ("runtime".into(), json!(runtime)),
                ("keep".into(), json!(false)),
            ]
            .into_iter()
            .collect(),
            options: Default::default(),
        };
        let key = RequestKey::generate(SystemClock.now()).map_err(storage_error)?;
        let key = airship_protocol::ipc::RequestKey {
            random: key.random,
            issued_at: key.issued_at,
        };
        let reply = Box::pin(super::dispatch(
            service,
            caller,
            &invocation,
            Some(key),
            None,
        ))
        .await?;
        if let Some(failure) = reply.failure {
            return Err(failure);
        }
        if reply.receipt.is_some() {
            return Err(ErrorRecord::not_implemented(
                "canary completion through durable tour operation receipts",
            ));
        }
        rows.extend(canary_rows(&runtime, &reply.data)?);
    }
    if rows.is_empty() {
        return Err(error(
            "runtime_not_installed",
            "no runtimes are available for live canaries",
        ));
    }
    Ok(rows)
}

async fn repair(service: &Service, caller: &mut VerifiedCaller) -> Result<Vec<Check>, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("not_ready", "verified terminal context is unavailable"))?;
    let _guard = context.gate.lock().await;
    super::host_cmds::revalidate_mutation(service, caller).await?;
    external(caller)?;
    let snapshot = units::snapshot(service).await?;
    let launcher = context.launcher.clone();
    tokio::task::spawn_blocking(move || {
        let mut rows=Vec::new();
        let mut recovered=0;
        for unit in snapshot.units.iter().filter(|unit|unit.closed.is_none() && unit.phase == "launch_unknown") {
            if airship_engine::units::move_hooks::reconciliation_held(&launcher.writer,&unit.id).map_err(storage_error)? { continue; }
            let Some(launch)=snapshot.launches.iter().find(|launch|launch.id==unit.launch_id && launch.phase=="released" && launch.root.is_some()) else { continue; };
            match launcher.receipt(unit,launch,false) {
                Ok(())=>recovered+=1,
                Err(_) => rows.push(Check::new("state.repair",Level::Warn,"Stored launch evidence could not be reconciled").detail(unit.name.clone()).remedy("inspect the unit and its launch evidence before retrying")),
            }
        }
        let panes=launcher.server.read().panes().map_err(|_|error("not_ready","managed terminal inventory could not be read"))?;
        for pane in panes.iter().filter(|pane| !pane.unit.is_empty() && !snapshot.units.iter().any(|unit|unit.name==pane.unit && unit.closed.is_none())) {
            rows.push(Check::new("state.orphan",Level::Fail,"Terminal tags have no corresponding verified unit record").detail(pane.unit.clone()).remedy("restore the verified unit and launch records from a backup; terminal tags alone cannot establish launch identity"));
        }
        rows.push(Check::new("state.repair",Level::Pass,format!("Recovered {recovered} verified unit projections")).detail("Each recovered projection uses the stored launch identity and records a unit state event"));
        Ok(rows)
    }).await.map_err(|_|error("internal","repair worker failed"))?
}

pub(crate) fn envelope(host: &str, data: Value) -> Envelope {
    let failure = Report::failure(&data);
    let mut envelope = Envelope::success("doctor", host, data);
    if let Some(failure) = failure {
        envelope.ok = false;
        envelope.error = Some(failure);
    }
    envelope
}

pub(crate) fn offline(
    home: &Path,
    host: &str,
    invocation: &Invocation,
) -> Result<Envelope, ErrorRecord> {
    if ["repair", "canary", "mesh"]
        .into_iter()
        .any(|name| flag(invocation, name))
    {
        return Err(error(
            "service_unavailable",
            "this diagnostic mode requires an explicitly running host service",
        ));
    }
    if flag(invocation, "live") {
        return Err(error("bad_args", "--live requires --canary"));
    }
    let own = NativeProcessInspector
        .inspect(std::process::id())
        .map_err(|_| {
            error(
                "caller_unverified",
                "current process identity is unavailable",
            )
        })?;
    let mut rows = local_files(home, host, own.identity.uid, &NativeRunner);
    rows.push(
        Check::new("service", Level::Fail, "Host service is unavailable")
            .remedy("start the configured host service, or explicitly run airship service run"),
    );
    rows.push(Check::new(
        "storage.schema",
        Level::Info,
        "Storage schema could not be checked by the host service",
    ));
    rows.push(Check::new(
        "storage.generation",
        Level::Info,
        "Storage generation could not be checked by the host service",
    ));
    rows.push(Check::new(
        "clock.lag",
        Level::Info,
        "Persisted clock lag could not be checked by the host service",
    ));
    Ok(envelope(
        host,
        Report::new(rows, flag(invocation, "strict")).value()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use airship_engine::doctor::probe::Output;

    struct OfflineRunner;
    impl Runner for OfflineRunner {
        fn run(
            &self,
            _executable: &str,
            _arguments: &[String],
            _timeout: Duration,
        ) -> io::Result<Output> {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "fixture probe unavailable",
            ))
        }
    }

    #[test]
    fn local_rows_with_no_installation_keep_all_findings_and_make_no_native_calls()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-doctor-{}",
            RequestKey::generate(SystemClock.now())?.random
        ));
        std::fs::create_dir(&root)?;
        let uid = std::fs::metadata(&root)?.uid();
        let paths = Paths::resolve(&root.join("home"), uid)?;
        let rows = local_files(paths.home(), "local", uid, &OfflineRunner);
        let report = Report::new(rows, false);
        assert_eq!(report.verdict, "fail");
        assert!(report.checks.iter().any(|row| row.id == "init.missing"));
        assert!(report.checks.iter().any(|row| row.id == "tmux.version"));
        assert!(
            report
                .checks
                .iter()
                .any(|row| row.id == "storage.home" && row.level == Level::Pass)
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn synthetic_canary_steps_keep_failures_and_cleanup_outcomes() -> Result<(), ErrorRecord> {
        let rows = canary_rows(
            "synthetic",
            &json!({"steps":[{"name":"Start unit","ok":true,"ms":2},{"name":"Send input","ok":false,"ms":3,"detail":"fixture refusal"},{"name":"Cleanup","ok":true,"ms":4}]}),
        )?;
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].id, "canary.synthetic.start-unit");
        assert_eq!(rows[1].level, Level::Fail);
        assert_eq!(rows[1].detail, "fixture refusal");
        assert_eq!(rows[2].level, Level::Pass);
        assert!(canary_rows("synthetic", &json!({"steps":[]})).is_err());
        assert!(canary_rows("synthetic", &json!({"steps":[{"name":"Unknown","ms":1}]})).is_err());
        Ok(())
    }

    #[test]
    fn failed_doctor_envelope_keeps_every_check() -> Result<(), ErrorRecord> {
        let data = Report::new(
            vec![
                Check::new("service", Level::Fail, "Service unavailable"),
                Check::new("config", Level::Pass, "Valid configuration"),
            ],
            false,
        )
        .value()?;
        let response = envelope("box-a", data.clone());
        assert_eq!(response.exit_code(), 6);
        assert_eq!(response.data, data);
        Ok(())
    }
}
