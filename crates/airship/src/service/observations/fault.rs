use super::*;

fn fixture(home: &Path, unit: &str) -> Result<Option<(PathBuf, Value)>, ErrorRecord> {
    if std::env::var("AIRSHIP_TEST_OBSERVATION_FAULT").as_deref() != Ok("1")
        || std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1")
    {
        return Ok(None);
    }
    let user_home = std::env::var_os("HOME")
        .and_then(|path| std::fs::canonicalize(path).ok())
        .ok_or_else(|| error("internal", "observation fixture home unavailable"))?;
    let root = user_home
        .parent()
        .filter(|root| {
            root.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-"))
        })
        .filter(|_| std::fs::canonicalize(home).is_ok_and(|home| home.starts_with(&user_home)))
        .ok_or_else(|| {
            error(
                "operator_only",
                "observation fault requires a contained disposable fixture",
            )
        })?;
    let path = root.join("observation-fault.json");
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(failure) => return Err(error("internal", failure.to_string())),
    };
    let spec: Value =
        serde_json::from_slice(&bytes).map_err(|failure| error("internal", failure.to_string()))?;
    Ok((spec["unit"] == unit).then(|| (root.to_owned(), spec)))
}

pub(in crate::service) fn wait(home: &Path, unit: &str, phase: &str) -> Result<(), ErrorRecord> {
    let Some((root, spec)) = fixture(home, unit)? else {
        return Ok(());
    };
    if spec["phase"] != phase {
        return Ok(());
    }
    std::fs::write(root.join("observation-armed"), b"armed")
        .map_err(|failure| error("internal", failure.to_string()))?;
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while !root.join("observation-sampled").exists() {
        if std::time::Instant::now() >= until {
            return Err(error(
                "runtime_observation_unavailable",
                "observation fault was not sampled",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

pub(super) fn cleared(home: &Path, unit: &str) -> Result<(), ErrorRecord> {
    let Some((root, _)) = fixture(home, unit)?.filter(|(_, spec)| spec["phase"] == "clear") else {
        return Ok(());
    };
    std::fs::write(root.join("observation-armed"), b"armed")
        .map_err(|failure| error("internal", failure.to_string()))?;
    Err(error(
        "runtime_observation_unavailable",
        "cleared session observation dropped",
    ))
}

pub(super) fn hold(home: &Path, unit: &str) -> Result<bool, ErrorRecord> {
    Ok(fixture(home, unit)?.is_some_and(|(root, spec)| {
        spec["mode"] == "once"
            && root.join("observation-sampled").exists()
            && !root.join("observation-release").exists()
    }))
}

pub(super) fn sample(home: &Path, unit: &str) -> Result<bool, ErrorRecord> {
    Ok(fixture(home, unit)?.is_some_and(|(root, spec)| {
        root.join("observation-armed").exists()
            && (spec["mode"] != "once" || !root.join("observation-sampled").exists())
    }))
}

pub(super) fn publish(home: &Path, unit: &str) -> Result<bool, ErrorRecord> {
    Ok(fixture(home, unit)?.is_some_and(|(_, spec)| spec["publish"] == true))
}

pub(super) fn sampled(home: &Path, unit: &str, failure: &ErrorRecord) -> Result<(), ErrorRecord> {
    if let Some((root, _)) = fixture(home, unit)?
        && root.join("observation-armed").exists()
        && !root.join("observation-sampled").exists()
    {
        std::fs::write(
            root.join("observation-sampled"),
            serde_json::to_vec(failure)
                .map_err(|failure| error("internal", failure.to_string()))?,
        )
        .map_err(|failure| error("internal", failure.to_string()))?;
    }
    Ok(())
}

pub(in crate::service) fn checked(home: &Path, unit: &str) -> Result<(), ErrorRecord> {
    if let Some((root, _)) = fixture(home, unit)? {
        std::fs::write(root.join("observation-checked"), b"checked")
            .map_err(|failure| error("internal", failure.to_string()))?;
    }
    Ok(())
}
