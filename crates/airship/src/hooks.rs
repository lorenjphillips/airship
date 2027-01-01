use airship_protocol::{
    CommandId, catalog,
    ipc::{Invocation, Message},
    public::ErrorRecord,
};
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    path::Path,
    process::{Command, ExitStatus, Stdio},
    time::Duration,
};

const LIVE_LIMIT: Duration = Duration::from_millis(50);

pub fn execute(args: &[String]) -> Option<std::process::ExitCode> {
    let (spec, tail) = crate::cli::resolve(args).ok()?;
    if spec.id != CommandId::Hook {
        return None;
    }
    Some(match run(&tail) {
        Ok(code) => std::process::ExitCode::from(code),
        Err(_) => std::process::ExitCode::SUCCESS,
    })
}

fn run(args: &[String]) -> Result<u8, ErrorRecord> {
    let spec = catalog::COMMANDS
        .iter()
        .find(|spec| spec.id == CommandId::Hook)
        .ok_or_else(|| crate::service::error("internal", "hook catalog unavailable"))?;
    let matches = crate::cli::command_parser(spec)
        .try_get_matches_from(args)
        .map_err(|_| crate::service::error("bad_args", "invalid hook invocation"))?;
    let event = matches
        .get_one::<String>("event")
        .map(String::as_str)
        .unwrap_or_default();
    let live = airship_engine::runtimes::claude::live::starts(event);
    let mut child = if event == "StatusLine"
        && let Some(command) = matches
            .get_one::<String>("statusline_command")
            .filter(|command| !command.is_empty())
    {
        Some(
            Command::new("/bin/sh")
                .args(["-c", command])
                .stdin(Stdio::piped())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn()
                .map_err(|_| crate::service::error("internal", "statusline command unavailable"))?,
        )
    } else {
        None
    };
    let mut bytes = Vec::new();
    let mut oversized = false;
    let mut buffer = [0; 8192];
    let mut stdin = io::stdin().lock();
    loop {
        let count = match stdin.read(&mut buffer) {
            Ok(count) => count,
            Err(_) => {
                oversized = true;
                break;
            }
        };
        if count == 0 {
            break;
        }
        if let Some(child) = child.as_mut()
            && let Some(pipe) = child.stdin.as_mut()
            && pipe.write_all(&buffer[..count]).is_err()
        {
            child.stdin.take();
        }
        if !oversized && bytes.len() + count <= 512 * 1024 {
            bytes.extend_from_slice(&buffer[..count]);
        } else {
            oversized = true;
            bytes.clear();
        }
    }
    let status = child
        .as_mut()
        .map(|child| {
            child.stdin.take();
            child.wait()
        })
        .transpose()
        .map_err(|_| crate::service::error("internal", "statusline command status unavailable"))?;
    if !oversized
        && let Ok(payload) = serde_json::from_slice::<Value>(&bytes)
        && payload.is_object()
    {
        let mut arguments = serde_json::Map::new();
        for field in ["runtime", "event"] {
            if let Some(value) = matches.get_one::<String>(field) {
                arguments.insert(field.into(), json!(value));
            }
        }
        let mut invocation = Invocation {
            command: CommandId::Hook,
            arguments,
            options: serde_json::Map::from_iter([
                ("stdin".into(), payload),
                ("dry_run".into(), json!(matches.get_flag("dry_run"))),
            ]),
        };
        for (key, variable) in [
            ("unit_hint", "AIRSHIP_UNIT"),
            ("launch_hint", "AIRSHIP_LAUNCH"),
        ] {
            if let Ok(value) = std::env::var(variable) {
                invocation.options.insert(key.into(), json!(value));
            }
        }
        if let Some(home) = std::env::var_os("AIRSHIP_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".airship"))
            })
            && let Ok(response) = collect(&home, invocation, live)
            && !live
            && event != "StatusLine"
            && !response.is_null()
        {
            let mut stdout = io::stdout().lock();
            let _ = serde_json::to_writer(&mut stdout, &response)
                .and_then(|()| stdout.write_all(b"\n").map_err(serde_json::Error::io));
        }
    }
    Ok(status.map(status_code).unwrap_or(0))
}
fn status_code(status: ExitStatus) -> u8 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or_else(|| {
            status
                .signal()
                .and_then(|signal| u8::try_from(128 + signal).ok())
                .unwrap_or(1)
        })
}
fn collect(home: &Path, invocation: Invocation, live: bool) -> Result<Value, ErrorRecord> {
    let limit = if live {
        LIVE_LIMIT
    } else {
        Duration::from_secs(2)
    };
    let runtime = crate::client::runtime()?;
    runtime.block_on(async {
        tokio::time::timeout(limit, async {
            let (mut stream, generation, _) = crate::client::connect(home).await?;
            let key = airship_engine::operations::RequestKey::generate(crate::service::now())
                .map_err(crate::service::storage_error)?;
            crate::wire::send(
                &mut stream,
                Message::Request {
                    secret_input: None,
                    id: key.random.clone(),
                    generation,
                    request_key: Some(airship_protocol::ipc::RequestKey {
                        random: key.random,
                        issued_at: key.issued_at,
                    }),
                    timeout_ms: 2000,
                    invocation,
                },
            )
            .await
            .map_err(|_| {
                crate::service::error("service_unavailable", "hook collector unavailable")
            })?;
            match crate::wire::receive(&mut stream).await {
                Ok(Message::Reply { envelope, .. }) if envelope.ok => Ok(envelope.data),
                _ => Err(crate::service::error(
                    "service_unavailable",
                    "hook collector unavailable",
                )),
            }
        })
        .await
        .map_err(|_| crate::service::error("service_unavailable", "hook collector deadline"))?
    })
}
