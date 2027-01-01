use super::*;
use airship_engine::runtimes::accounts;

pub(super) struct Origin {
    pub unit: String,
    pub launch: String,
    pub session: Option<String>,
}

pub(super) async fn account_switch(
    service: &Service,
    spec: &mut Spec,
    origin: &Origin,
    selector: &str,
    dry_run: bool,
) -> Result<(), ErrorRecord> {
    if units::plain::is_plain(spec)
        || spec.runner.is_some()
        || airship_engine::runtimes::roster::no_runtime(&spec.runtime)
    {
        return Err(error(
            "invalid_value",
            "only runtime sessions can continue under another account",
        ));
    }
    let adapter = service
        .units
        .as_ref()
        .and_then(|context| context.runtimes.get(&spec.runtime))
        .map(|runtime| runtime.read_adapter())
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?;
    let previous = accounts::of(&spec.runtime, &spec.launch.env);
    let from = adapter.config_home(&spec.launch.env);
    let account = super::super::runtime_cmds::apply_selection(
        &service.home,
        &spec.runtime,
        Some(adapter),
        Some(selector),
        &mut spec.launch.env,
    )?;
    super::super::runtime_cmds::launchable(service, spec)?;
    let to = adapter.config_home(&spec.launch.env);
    if account.id == previous || from == to {
        return Ok(());
    }
    if super::super::runtime_cmds::account_sign_in(service, adapter, &account, false).await
        == Some(false)
    {
        return Err(error(
            "invalid_value",
            format!(
                "{} is not signed in; run `airship accounts sign-in {}` first. The unit keeps running under {previous}",
                account.id, account.id
            ),
        ));
    }
    if dry_run {
        return Ok(());
    }
    let Some(session) = origin.session.clone() else {
        return Ok(());
    };
    let cwd = PathBuf::from(&spec.cwd);
    let carried =
        tokio::task::spawn_blocking(move || adapter.carry_session(&from, &to, &cwd, &session))
            .await
            .map_err(|_| error("internal", "session copy worker failed"))?
            .map_err(|failure| error(&failure.code, failure.message))?;
    if !carried
        && !units::conversation::state(&service.writer, &origin.unit, &origin.launch)
            .await
            .map_err(unit_error)?
            .unused_launch()
    {
        return Err(error(
            "invalid_value",
            format!(
                "the conversation was not found under {previous}, so it cannot continue under {}; the unit keeps running under {previous}",
                account.id
            ),
        ));
    }
    Ok(())
}

pub(super) async fn carry_stopped(
    service: &Service,
    unit: &units::Unit,
    next: &Spec,
) -> Result<(), ErrorRecord> {
    let Some(session) = unit.session_id.clone() else {
        return Ok(());
    };
    if units::plain::is_plain(next) || next.runner.is_some() || next.runtime != unit.spec.runtime {
        return Ok(());
    }
    let Some(adapter) = service
        .units
        .as_ref()
        .and_then(|context| context.runtimes.get(&next.runtime))
        .map(|runtime| runtime.read_adapter())
    else {
        return Ok(());
    };
    let from = adapter.config_home(&unit.spec.launch.env);
    let to = adapter.config_home(&next.launch.env);
    if from == to {
        return Ok(());
    }
    let cwd = PathBuf::from(&next.cwd);
    tokio::task::spawn_blocking(move || adapter.carry_session(&from, &to, &cwd, &session))
        .await
        .map_err(|_| error("internal", "session copy worker failed"))?
        .map_err(|failure| {
            error(
                &failure.code,
                format!(
                    "the conversation could not be copied to {}: {}; the unit is stopped under {} and `airship restart` resumes it there",
                    accounts::of(&next.runtime, &next.launch.env),
                    failure.message,
                    accounts::of(&unit.spec.runtime, &unit.spec.launch.env)
                ),
            )
        })?;
    Ok(())
}
