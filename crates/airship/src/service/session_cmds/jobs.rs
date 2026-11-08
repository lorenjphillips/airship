use super::*;

pub(in crate::service) async fn run_job(
    service: &Service,
    operation: &str,
) -> Result<Value, ErrorRecord> {
    let Reply::Work(plan) = session_ops::request(&service.writer, Request::Claim(operation.into()))
        .await
        .map_err(failure)?
    else {
        return Err(error("internal", "dependency plan missing"));
    };
    if let Some(invocation) = plan.get("adopt") {
        let invocation: Invocation = serde_json::from_value(invocation.clone())
            .map_err(|e| error("internal", e.to_string()))?;
        let mut caller = service_caller(service)?;
        let key = airship_protocol::ipc::RequestKey {
            random: session_key(
                plan["key"]
                    .as_str()
                    .ok_or_else(|| error("internal", "adoption request key unavailable"))?,
                "adopt",
            ),
            issued_at: now(),
        };
        let result = adopt(service, &mut caller, &invocation, Some(key)).await;
        match result {
            Ok((result, _)) => {
                session_ops::request(
                    &service.writer,
                    Request::WorkResult {
                        operation: operation.into(),
                        result: result.clone(),
                    },
                )
                .await
                .map_err(failure)?;
                return Ok(result);
            }
            Err(error) => {
                session_ops::request(
                    &service.writer,
                    Request::WorkFailure {
                        operation: operation.into(),
                        error: serde_json::to_value(&error)
                            .map_err(|e| super::super::error("internal", e.to_string()))?,
                    },
                )
                .await
                .map_err(failure)?;
                return Err(error);
            }
        }
    }
    let root = plan["root"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| error("internal", "workspace missing"))?;
    let jobs = plan["jobs"]
        .as_array()
        .cloned()
        .ok_or_else(|| error("internal", "dependency jobs missing"))?;
    let result = tokio::task::spawn_blocking(move || {
        let mut results = Vec::new();
        for job in jobs {
            let dir = job["dir"].as_str().unwrap_or(".");
            let outcome = (|| -> io::Result<std::process::Output> {
                let cwd = root.join(dir).canonicalize()?;
                if !cwd.starts_with(&root) {
                    return Err(io::Error::other(
                        "dependency directory is outside the workspace",
                    ));
                }
                let args = job["argv"]
                    .as_array()
                    .ok_or_else(|| io::Error::other("dependency argv missing"))?;
                let argv = args
                    .iter()
                    .map(|arg| {
                        arg.as_str()
                            .map(String::from)
                            .ok_or_else(|| io::Error::other("dependency argv invalid"))
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                let command = argv
                    .first()
                    .ok_or_else(|| io::Error::other("dependency argv empty"))?;
                let program = if command.contains('/') {
                    cwd.join(command)
                } else {
                    units::executable(command)
                };
                session_ops::run_command(&program, &argv[1..], &cwd, Duration::from_secs(900))
            })();
            let (ok, last_line) = match outcome {
                Ok(output) => {
                    let text = if output.stderr.is_empty() {
                        &output.stdout
                    } else {
                        &output.stderr
                    };
                    (
                        output.status.success(),
                        String::from_utf8_lossy(text)
                            .lines()
                            .last()
                            .unwrap_or("")
                            .chars()
                            .take(160)
                            .collect::<String>(),
                    )
                }
                Err(failure) => (false, failure.to_string()),
            };
            results.push(json!({"id":job["id"],"cmd":job["argv"],"ok":ok,"last_line":last_line}));
        }
        json!({"ok":results.iter().all(|job|job["ok"]==true),"jobs":results})
    })
    .await
    .map_err(|e| error("operation_outcome_unknown", e.to_string()))?;
    session_ops::request(
        &service.writer,
        Request::WorkResult {
            operation: operation.into(),
            result: result.clone(),
        },
    )
    .await
    .map_err(failure)?;
    Ok(result)
}
