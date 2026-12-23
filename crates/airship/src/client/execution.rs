use super::*;

pub fn execute(
    home: &Path,
    config: &airship_engine::config::Config,
    invocation: Invocation,
) -> airship_protocol::public::Envelope {
    let command = invocation.command;
    if command == CommandId::MobileServe
        && invocation.options.get("dry_run") != Some(&Value::Bool(true))
    {
        let result = runtime().and_then(|runtime| {
            runtime.block_on(async {
                let plan = request(home, invocation).await?;
                crate::mobile::serve(home, &config.host, plan).await
            })
        });
        return match result {
            Ok(data) => {
                airship_protocol::public::Envelope::success(command.wire(), &config.host, data)
            }
            Err(failure) => {
                airship_protocol::public::Envelope::failure(command.wire(), &config.host, failure)
            }
        };
    }
    if command == CommandId::Tour && invocation.options.get("dry_run") != Some(&Value::Bool(true)) {
        let result = runtime().and_then(|runtime| {
            runtime.block_on(async {
                request(home, invocation.clone()).await?;
                service::server_cmds::live_tour(home, &config.host, &invocation).await
            })
        });
        return match result {
            Ok(data) => {
                airship_protocol::public::Envelope::success(command.wire(), &config.host, data)
            }
            Err(failure) => {
                let retained = failure.details.get("data").cloned();
                let mut envelope = airship_protocol::public::Envelope::failure(
                    command.wire(),
                    &config.host,
                    failure,
                );
                if let Some(data) = retained {
                    envelope.data = data;
                }
                envelope
            }
        };
    }
    if command == CommandId::Transcript
        && invocation.arguments.get("follow") == Some(&Value::Bool(true))
    {
        return match runtime()
            .and_then(|runtime| runtime.block_on(transcript_follow::run(home, invocation)))
        {
            Ok(data) => {
                airship_protocol::public::Envelope::success(command.wire(), &config.host, data)
            }
            Err(failure) => {
                airship_protocol::public::Envelope::failure(command.wire(), &config.host, failure)
            }
        };
    }
    let envelope = if matches!(
        command,
        CommandId::Init
            | CommandId::Uninstall
            | CommandId::ServiceRun
            | CommandId::ServiceStatus
            | CommandId::ServiceEnsure
            | CommandId::Upload
            | CommandId::InternalUpload
    ) || command == CommandId::Status
        && invocation.arguments.get("watch") == Some(&Value::Bool(true))
    {
        return match run(home, config, invocation) {
            Ok(data) => {
                airship_protocol::public::Envelope::success(command.wire(), &config.host, data)
            }
            Err(error) => {
                airship_protocol::public::Envelope::failure(command.wire(), &config.host, error)
            }
        };
    } else {
        runtime().and_then(|runtime| runtime.block_on(request_envelope(home, invocation)))
    };
    envelope.unwrap_or_else(|failure| {
        airship_protocol::public::Envelope::failure(command.wire(), &config.host, failure)
    })
}

pub fn run(
    home: &Path,
    config: &airship_engine::config::Config,
    invocation: Invocation,
) -> Result<Value, ErrorRecord> {
    if invocation.command == CommandId::Init {
        if let Some(payload) = service::host_cmds::bootstrap_input(home, &invocation)? {
            return service::install::bootstrap_enrolled(home, &invocation, payload);
        }
        let runtime = runtime()?;
        if runtime.block_on(connect(home)).is_ok() {
            return runtime.block_on(request(home, invocation));
        }
        return service::install::bootstrap(home, &invocation);
    }
    if invocation.command == CommandId::Uninstall {
        let runtime = runtime()?;
        if runtime.block_on(connect(home)).is_ok() {
            let data = runtime.block_on(request(home, invocation.clone()))?;
            if data["maintenance"] == true {
                return runtime.block_on(finish_uninstall_request(home, invocation));
            }
            return Ok(data);
        }
        return service::install::offline_uninstall(home, &invocation);
    }
    let runtime = runtime()?;
    match invocation.command {
        CommandId::Upload => service::session_cmds::controller_upload(home, config, &invocation),
        CommandId::InternalUpload => {
            let mut file = service::session_cmds::upload::spool()
                .map_err(|e| error("invalid_value", e.to_string()))?;
            let copied = io::copy(
                &mut io::stdin()
                    .lock()
                    .take(airship_protocol::ipc::bulk::BINARY_LIMIT + 1),
                &mut file,
            )
            .map_err(|e| error("invalid_value", e.to_string()))?;
            if copied > airship_protocol::ipc::bulk::BINARY_LIMIT {
                let mut failure = error("upload_too_large", "upload tar exceeds 512 MiB");
                failure.details =
                    json!({"bytes":copied,"limit":airship_protocol::ipc::bulk::BINARY_LIMIT});
                return Err(failure);
            }
            let content = service::session_cmds::upload::content(&mut file)?;
            runtime.block_on(upload(
                home,
                &config.host,
                content,
                &mut file,
                invocation.options.get("dry_run") == Some(&Value::Bool(true)),
            ))
        }
        CommandId::ServiceRun => runtime.block_on(service::run(
            home,
            config,
            invocation.options.get("dry_run") == Some(&Value::Bool(true)),
        )),
        CommandId::ServiceStatus => runtime.block_on(status(home, &config.host)),
        CommandId::ServiceEnsure => runtime.block_on(ensure(home, &config.host, &invocation)),
        CommandId::Status if invocation.arguments.get("watch") == Some(&Value::Bool(true)) => {
            let interval = invocation
                .arguments
                .get("interval")
                .and_then(Value::as_str)
                .and_then(|text| text.parse::<f64>().ok())
                .filter(|value| value.is_finite() && *value >= 2.0)
                .unwrap_or(5.0);
            runtime.block_on(watch(home, &invocation, Duration::from_secs_f64(interval)))?;
            Ok(Value::Null)
        }
        _ => runtime.block_on(request(home, invocation)),
    }
}

pub(super) fn prepare_input(invocation: &mut Invocation) -> Result<Option<String>, ErrorRecord> {
    let mut prompt_path = None;
    if matches!(invocation.command, CommandId::LaneRun | CommandId::Lane) {
        let cwd = std::env::current_dir()
            .map_err(|failure| error("invalid_value", failure.to_string()))?;
        invocation.options.insert("caller_cwd".into(), json!(cwd));
    }

    if invocation.command == CommandId::Start
        && let Some(path) = invocation
            .arguments
            .get("prompt_file")
            .and_then(Value::as_str)
            .map(String::from)
    {
        let text = service::read_prompt(
            Path::new(&path),
            airship_engine::operations::OPERATION_LIMIT,
        )
        .map_err(|mut failure| {
            if failure.code == "content_too_large" {
                failure.hint = Some(service::SHORTEN.into());
            }
            failure
        })?;
        prompt_path = Some(path);
        invocation.arguments.remove("prompt_file");
        invocation.arguments.insert("prompt".into(), json!(text));
    }

    if invocation.command == CommandId::Send {
        let path = invocation
            .arguments
            .get("file")
            .and_then(Value::as_str)
            .map(String::from);
        let stdin = invocation.arguments.get("stdin") == Some(&Value::Bool(true))
            || path.as_deref() == Some("-");
        if stdin || path.is_some() {
            let mut text = String::new();
            if stdin {
                io::stdin()
                    .lock()
                    .take(16 * 1024 * 1024 + 1)
                    .read_to_string(&mut text)
            } else {
                std::fs::File::open(path.as_deref().unwrap_or_default())
                    .and_then(|file| file.take(16 * 1024 * 1024 + 1).read_to_string(&mut text))
            }
            .map_err(|_| error("invalid_value", "message input unavailable"))?;
            if text.len() > 16 * 1024 * 1024 {
                let mut failure = error("content_too_large", "message input exceeds 16 MiB");
                failure.details = json!({"limit":airship_protocol::ipc::bulk::TEXT_LIMIT});
                return Err(failure);
            }
            invocation.arguments.remove("file");
            invocation.arguments.remove("stdin");
            invocation.arguments.insert("text".into(), json!(text));
        }
        let cwd = std::env::current_dir()
            .map_err(|failure| error("invalid_value", failure.to_string()))?;
        if let Some(paths) = invocation
            .arguments
            .get_mut("attach")
            .and_then(Value::as_array_mut)
        {
            for path in paths {
                if let Some(value) = path.as_str() {
                    let value = Path::new(value);
                    *path = json!(if value.is_absolute() {
                        value.to_owned()
                    } else {
                        cwd.join(value)
                    });
                }
            }
        }
        if let Some(ranges) = invocation
            .arguments
            .get_mut("attach_range")
            .and_then(Value::as_array_mut)
        {
            for range in ranges {
                if let Some(value) = range.as_str() {
                    let parts: Vec<_> = value.rsplitn(3, ':').collect();
                    if parts.len() == 3 {
                        let path = Path::new(parts[2]);
                        *range = json!(format!(
                            "{}:{}:{}",
                            if path.is_absolute() {
                                path.to_owned()
                            } else {
                                cwd.join(path)
                            }
                            .display(),
                            parts[1],
                            parts[0]
                        ));
                    }
                }
            }
        }
    }
    Ok(prompt_path)
}

pub(super) fn provider_input(
    invocation: &Invocation,
    input: &mut impl Read,
) -> Result<Option<airship_protocol::ipc::SecretInput>, ErrorRecord> {
    if !matches!(
        invocation.command,
        CommandId::ProvidersAdd | CommandId::ProvidersKey
    ) || invocation.arguments.get("stdin") != Some(&Value::Bool(true))
        || invocation.options.get("dry_run") == Some(&Value::Bool(true))
    {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    input
        .take(airship_protocol::ipc::MAX_SECRET_INPUT as u64 + 3)
        .read_to_end(&mut bytes)
        .map_err(|_| error("provider_secret_unavailable", "cannot read provider key"))?;
    if bytes.ends_with(b"\n") {
        bytes.pop();
        if bytes.ends_with(b"\r") {
            bytes.pop();
        }
    }
    let value = String::from_utf8(bytes)
        .map_err(|_| error("invalid_value", "invalid provider key input"))?;
    airship_protocol::ipc::SecretInput::new(value)
        .map(Some)
        .map_err(|_| {
            error(
                "invalid_value",
                "provider key must be one nonempty line of at most 8192 bytes",
            )
        })
}

pub fn provider_exec(args: &[String]) -> Option<std::process::ExitCode> {
    if args.first().map(String::as_str) != Some("_provider-exec") {
        return None;
    }
    let result = (|| {
        let spec = airship_protocol::catalog::COMMANDS
            .iter()
            .find(|spec| spec.id == CommandId::InternalProviderExec)
            .ok_or_else(|| error("internal", "provider executor catalog is unavailable"))?;
        let matches = crate::cli::command_parser(spec)
            .try_get_matches_from(&args[1..])
            .map_err(|_| error("bad_args", "invalid provider execution arguments"))?;
        let invocation = crate::cli::validate_invocation(&crate::cli::invocation(spec, &matches))?;
        let step = invocation.arguments.get("key").is_some();
        let home = std::env::var_os("AIRSHIP_HOME")
            .map(std::path::PathBuf::from)
            .ok_or_else(|| {
                error(
                    "not_managed",
                    "provider executor requires the saved launch home",
                )
            })?;
        let runtime = runtime()?;
        let (argv, secret, key_env, env) = runtime.block_on(async {
            let (mut stream, generation, _) = connect(&home).await?;
            let key = RequestKey::generate(service::now()).map_err(service::storage_error)?;
            wire::send(
                &mut stream,
                Message::Request {
                    id: key.random.clone(),
                    generation,
                    request_key: Some(airship_protocol::ipc::RequestKey {
                        random: key.random.clone(),
                        issued_at: key.issued_at,
                    }),
                    timeout_ms: 30000,
                    invocation: invocation.clone(),
                    secret_input: None,
                },
            )
            .await
            .map_err(|_| unavailable())?;
            match tokio::time::timeout(Duration::from_secs(30), wire::receive(&mut stream))
                .await
                .map_err(|_| unavailable())?
                .map_err(|_| unavailable())?
            {
                Message::ProviderExecution {
                    id,
                    argv,
                    secret_input,
                    key_env,
                    env,
                } if id == key.random => Ok((argv, secret_input, key_env, env)),
                Message::Reply { envelope, .. } => Err(envelope.error.unwrap_or_else(|| {
                    error(
                        "provider_unavailable",
                        "provider execution permit is unavailable",
                    )
                })),
                _ => Err(error(
                    "provider_unavailable",
                    "provider execution permit is unavailable",
                )),
            }
        })?;
        let expected = invocation
            .arguments
            .get("argv")
            .and_then(Value::as_array)
            .ok_or_else(|| error("bad_args", "missing saved runtime argv"))?
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        if argv.is_empty() || !argv.iter().map(String::as_str).eq(expected) {
            return Err(error(
                "provider_unavailable",
                "provider runtime argv changed",
            ));
        }
        let mut command = std::process::Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .envs(env)
            .env(key_env, secret.expose());
        for name in [
            "AIRSHIP_CALLER",
            "AIRSHIP_FORWARDED",
            "AIRSHIP_ORIGIN_HOST",
            "AIRSHIP_DELEGATED",
        ] {
            command.env_remove(name);
        }
        if !step {
            use std::os::unix::process::CommandExt;
            let _ = command.exec();
            return Err(error(
                "provider_unavailable",
                "provider runtime execution failed",
            ));
        }
        command
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|_| error("provider_unavailable", "provider runtime execution failed"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| error("internal", "provider output pipe is unavailable"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| error("internal", "provider error pipe is unavailable"))?;
        let status = std::thread::scope(|scope| {
            let out = scope.spawn(|| {
                airship_engine::runtimes::providers::redact_output(
                    &secret,
                    stdout,
                    io::stdout().lock(),
                )
            });
            let err = scope.spawn(|| {
                airship_engine::runtimes::providers::redact_output(
                    &secret,
                    stderr,
                    io::stderr().lock(),
                )
            });
            let status = child
                .wait()
                .map_err(|_| error("provider_unavailable", "provider runtime execution failed"))?;
            for worker in [out, err] {
                worker
                    .join()
                    .map_err(|_| error("provider_unavailable", "provider output handling failed"))?
                    .map_err(|_| {
                        error("provider_unavailable", "provider output handling failed")
                    })?;
            }
            Ok::<_, ErrorRecord>(status)
        })?;
        use std::os::unix::process::ExitStatusExt;
        Ok(status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .unwrap_or_else(|| {
                status
                    .signal()
                    .and_then(|signal| u8::try_from(128 + signal).ok())
                    .unwrap_or(1)
            }))
    })();
    Some(match result {
        Ok(code) => std::process::ExitCode::from(code),
        Err(failure) => {
            eprintln!("provider execution failed [{}]", failure.code);
            std::process::ExitCode::from(
                airship_protocol::public::Envelope::failure("_provider-exec", "local", failure)
                    .exit_code(),
            )
        }
    })
}
