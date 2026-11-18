use super::*;
use airship_engine::titles::{Request, request};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) async fn decorate(
    service: &Service,
    unit: &str,
    value: &mut Value,
) -> Result<(), ErrorRecord> {
    let title = request(&service.writer, Request::Read(unit.into()))
        .await
        .map_err(storage_error)?;
    value["title"] = title["title"].clone();
    value["title_source"] = title["title_source"].clone();
    Ok(())
}

pub(super) async fn run(service: Arc<Service>) {
    let mut stop = service.stop.subscribe();
    loop {
        let _ = pass(&service).await;
        tokio::select! {
            _ = stop.changed() => return,
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
        }
    }
}

async fn pass(service: &Service) -> Result<(), ErrorRecord> {
    let config = units::raw_config(&service.home)?;
    let mode = config["titles"]["mode"].as_str().unwrap_or("local");
    request(&service.writer, Request::Mode(mode.into()))
        .await
        .map_err(storage_error)?;
    request(&service.writer, Request::Backfill)
        .await
        .map_err(storage_error)?;
    if mode != "generated" || std::env::var_os("AIRSHIP_TEST_NO_SERVICES").is_some() {
        return Ok(());
    }
    let Some(context) = &service.units else {
        return Ok(());
    };
    let supported = context
        .runtimes
        .iter()
        .filter(|(_, adapter)| adapter.title_command().is_some())
        .map(|(name, _)| name.clone())
        .collect();
    let work = request(&service.writer, Request::Claim(supported))
        .await
        .map_err(storage_error)?;
    if work.is_null() {
        return Ok(());
    }
    let unit = work["unit"].as_str().unwrap_or_default().to_owned();
    let key = work["key"].as_str().unwrap_or_default().to_owned();
    let epoch = work["epoch"].as_u64().unwrap_or(0);
    let spec: airship_engine::units::Spec = serde_json::from_value(work["spec"].clone())
        .map_err(|e| error("internal", e.to_string()))?;
    if spec.launch.provider.is_some() {
        return Ok(());
    }
    let Some(adapter) = context.read_adapters.get(&spec.runtime) else {
        return Ok(());
    };
    let Some(argv) = context
        .runtimes
        .get(&spec.runtime)
        .and_then(|runtime| runtime.title_command())
    else {
        return Ok(());
    };
    let scratch = context
        .launcher
        .paths
        .title_scratch()
        .join(airship_engine::operations::random_hex(16).map_err(storage_error)?);
    std::fs::create_dir_all(&scratch).map_err(|e| error("internal", e.to_string()))?;
    let prompt = airship_engine::runtimes::titles::title_prompt(
        work["user"].as_str().unwrap_or_default(),
        work["reply"].as_str().unwrap_or_default(),
    );
    let env = adapter.title_environment(&spec.launch.env);
    let result = {
        let generator = execute(&argv, &env, &scratch, &prompt);
        tokio::pin!(generator);
        let mut stop = service.stop.subscribe();
        loop {
            tokio::select! {
                result = &mut generator => break result,
                _ = stop.changed() => break None,
                _ = tokio::time::sleep(Duration::from_secs(1)) => {
                    let valid = request(&service.writer, Request::Valid { unit: unit.clone(), key: key.clone(), epoch }).await;
                    if !matches!(valid, Ok(Value::Bool(true))) { break None; }
                }
            }
        }
    };
    let _ = std::fs::remove_dir_all(scratch);
    if let Some(title) = result {
        request(
            &service.writer,
            Request::Finish {
                unit,
                key,
                epoch,
                title,
            },
        )
        .await
        .map_err(storage_error)?;
    }
    Ok(())
}

async fn execute(
    argv: &[String],
    env: &std::collections::BTreeMap<String, String>,
    cwd: &Path,
    prompt: &str,
) -> Option<String> {
    let task = async {
        let mut command = tokio::process::Command::new(argv.first()?);
        command
            .args(&argv[1..])
            .current_dir(cwd)
            .env_clear()
            .envs(env)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", std::env::var_os("HOME").unwrap_or_default())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn().ok()?;
        let mut stdin = child.stdin.take()?;
        stdin.write_all(prompt.as_bytes()).await.ok()?;
        drop(stdin);
        let stdout = child.stdout.take()?;
        let mut bytes = Vec::new();
        stdout.take(4097).read_to_end(&mut bytes).await.ok()?;
        if bytes.len() > 4096 {
            return None;
        }
        if !child.wait().await.ok()?.success() {
            return None;
        }
        let output: Value = serde_json::from_slice(&bytes).ok()?;
        if output["is_error"] != false {
            return None;
        }
        let title = output["result"].as_str()?;
        if !(3..=6).contains(&title.split_whitespace().count()) {
            return None;
        }
        airship_engine::titles::candidate(title)
    };
    tokio::time::timeout(Duration::from_secs(15), task)
        .await
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn fake_generator_accepts_title_and_rejects_invalid_output() {
        for (output, expected) in [
            (
                "Improve search result titles",
                Some("Improve search result titles"),
            ),
            ("sk-synthetic-secret-token", None),
            ("", None),
        ] {
            let argv = vec![
                "/bin/sh".into(),
                "-c".into(),
                "cat >/dev/null; printf '%s' \"$1\"".into(),
                "fixture".into(),
                json!({"is_error":false,"result":output}).to_string(),
            ];
            assert_eq!(
                execute(
                    &argv,
                    &Default::default(),
                    Path::new("/tmp"),
                    "synthetic exchange"
                )
                .await
                .as_deref(),
                expected
            );
        }
    }
}
