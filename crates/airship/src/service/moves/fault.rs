use super::*;

pub(super) fn test_fault(
    service: &Service,
    id: &str,
    phase: moves::Phase,
    seam: &str,
) -> Result<(), ErrorRecord> {
    use std::{fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt};
    if std::env::var("AIRSHIP_TEST").as_deref() != Ok("1")
        || std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1")
    {
        return Ok(());
    }
    let phase = serde_json::to_value(phase).map_err(|e| error("internal", e.to_string()))?;
    let phase = phase
        .as_str()
        .ok_or_else(|| error("internal", "fault phase encoding"))?;
    let Ok(spec) = std::env::var("AIRSHIP_MOVE_FAULT") else {
        return Ok(());
    };
    let Some((selected, kind)) = spec.split_once(':') else {
        return Ok(());
    };
    if selected != phase || !kind.ends_with(seam) {
        return Ok(());
    }
    let user_home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| error("internal", "fault fixture home missing"))?;
    let parent = user_home
        .parent()
        .ok_or_else(|| error("internal", "fault fixture root missing"))?;
    if !parent
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-"))
        || !service.home.starts_with(&user_home)
    {
        return Err(error(
            "operator_only",
            "move fault injection requires the contained disposable fixture",
        ));
    }
    let path = artifact(service, id, &format!("fault-{phase}-{kind}"))?;
    moves::session::directory(
        &service.home,
        path.parent()
            .ok_or_else(|| error("internal", "fault marker parent"))?
            .strip_prefix(&service.home)
            .map_err(|e| error("internal", e.to_string()))?,
    )
    .map_err(adapter_error)?;
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&path)
    {
        Ok(file) => file,
        Err(failure) if failure.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(failure) => return Err(error("internal", failure.to_string())),
    };
    file.write_all(spec.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| error("internal", e.to_string()))?;
    if kind.starts_with("service_")
        || kind.starts_with("source_reboot_")
        || kind.starts_with("destination_reboot_")
    {
        nix::sys::signal::kill(nix::unistd::Pid::this(), nix::sys::signal::Signal::SIGKILL)
            .map_err(|e| error("internal", e.to_string()))?;
    }
    Err(error(
        if kind.starts_with("refuse_") {
            "preflight_failed"
        } else if kind.starts_with("fail_") {
            "partial"
        } else {
            "operation_outcome_unknown"
        },
        "injected disposable move fault",
    ))
}
