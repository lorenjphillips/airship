use super::*;
use moves::workspace::{
    ahead::{self, megabytes},
    history::{self, Known},
};

pub(super) const SCHEMA: &str = "airship/move-history/v1";
const LIMIT: Duration = Duration::from_secs(4);

pub(super) async fn within<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, airship_engine::runtimes::AdapterError> + Send + 'static,
) -> Option<T> {
    let work = tokio::task::spawn_blocking(work);
    tokio::time::timeout(LIMIT, work).await.ok()?.ok()?.ok()
}

pub(super) async fn held(service: &Service, unit: &str, known: &Value) -> Value {
    let (Ok(Some(known)), Ok(folders), Ok(home)) = (
        serde_json::from_value::<Option<Known>>(known.clone()),
        transfer::folders(service, unit).await,
        destination_home(),
    ) else {
        return Value::Null;
    };
    let state = service.home.clone();
    within(move || {
        let base = history::held(&known, &home, &folders)?;
        Ok(json!({"base":base,"free":ahead::free(&state)?}))
    })
    .await
    .unwrap_or_default()
}

pub(super) async fn measure(service: &Service, request: &Value) -> Result<Value, ErrorRecord> {
    let saved = unit(service, request["unit"].as_str().unwrap_or_default()).await?;
    let base: Vec<String> = serde_json::from_value(request["base"].clone())
        .map_err(|_| error("invalid_value", "The list of commits is invalid"))?;
    let (folder, state) = (PathBuf::from(&saved.spec.cwd), service.home.clone());
    let measured = within(move || {
        let bytes = history::missing(&folder, &base)?;
        Ok(json!({"bytes":bytes,"free":ahead::free(&state)?}))
    });
    Ok(measured.await.unwrap_or_default())
}

pub(super) async fn check(
    service: &Service,
    caller: &mut VerifiedCaller,
    source: &PreflightInspection,
    destination: &str,
    facts: &Value,
) -> (Value, Option<u64>) {
    let measured = if source.history.is_none() || facts["base"].is_null() {
        Value::Null
    } else {
        let request = json!({"schema":SCHEMA,"unit":source.saved.id,"base":facts["base"]});
        if source.saved.host == service.host {
            measure(service, &request).await.unwrap_or_default()
        } else {
            Box::pin(conversation::ask_source(
                service,
                caller,
                source,
                destination,
                &request,
            ))
            .await
            .unwrap_or_default()
        }
    };
    let bytes = measured["bytes"].as_u64();
    let places = [
        (source.saved.host.as_str(), measured["free"].as_u64()),
        (destination, facts["free"].as_u64()),
    ];
    let git = source.auxiliary.workspace_mode == "git";
    (verdict(git, bytes, places), bytes)
}

fn verdict(git: bool, bytes: Option<u64>, places: [(&str, Option<u64>); 2]) -> Value {
    let destination = places[1].0;
    let refused = bytes
        .filter(|bytes| *bytes > ahead::AFTER_THE_STOP)
        .and_then(|bytes| {
            places.iter().find_map(|(host, free)| {
                let problem = ahead::fits(bytes, (*free)?).err()?;
                Some((host, problem.message))
            })
        });
    let (level, title, remedy) = match (refused, bytes) {
        (Some((host, problem)), _) => (
            "fail",
            format!("{host}: {problem}"),
            format!(
                "Free space on {host}, or clone the project on {destination} so that less is sent"
            ),
        ),
        _ if !git => (
            "info",
            "This project has no Git history".into(),
            String::new(),
        ),
        (_, Some(0)) => (
            "info",
            format!("{destination} already has the project's history"),
            String::new(),
        ),
        (_, Some(bytes)) => (
            "info",
            format!(
                "About {} MB of the project's history will be sent to {destination}",
                megabytes(bytes)
            ),
            String::new(),
        ),
        (_, None) => (
            "info",
            "The size of the project's history is unknown".into(),
            "The move measures it again before it stops the session".into(),
        ),
    };
    moves::options::check("dest.repo", level, title, remedy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_history_that_does_not_fit_on_either_mac_fails_the_check() {
        let mib = 1024 * 1024;
        let roomy = Some(40 * 1024 * mib);
        for (bytes, here, there, level) in [
            (Some(600 * mib), roomy, roomy, "info"),
            (Some(600 * mib), Some(mib), roomy, "fail"),
            (Some(600 * mib), roomy, Some(mib), "fail"),
            (Some(600 * mib), None, None, "info"),
            (
                Some(17 * 1024 * mib),
                Some(u64::MAX),
                Some(u64::MAX),
                "fail",
            ),
            (Some(20 * mib), Some(500 * mib), Some(500 * mib), "info"),
            (Some(0), roomy, roomy, "info"),
            (None, roomy, roomy, "info"),
        ] {
            let check = verdict(true, bytes, [("here", here), ("there", there)]);
            assert_eq!(check["level"], level, "{bytes:?} {here:?} {there:?}");
        }
    }
}
