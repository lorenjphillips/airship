use super::*;

pub(super) const FANOUT_DEADLINE: Duration = Duration::from_secs(3);
pub(super) const REPORT_DEADLINE: Duration = Duration::from_secs(8);

pub(super) fn fanout_deadline(
    spec: &catalog::CommandSpec,
    invocation: &Invocation,
) -> Option<Duration> {
    if spec.id == CommandId::RuntimesSignIn {
        return Some(Duration::from_secs(20));
    }
    if spec.id == CommandId::AccountsSignOut {
        return Some(Duration::from_secs(30));
    }
    if spec.effect_for(&invocation.arguments) != catalog::Effect::Read {
        return None;
    }
    Some(match spec.id {
        CommandId::Search
        | CommandId::Doctor
        | CommandId::FrameworkValidate
        | CommandId::Usage
        | CommandId::ModelsLs
        | CommandId::Projects
        | CommandId::LaunchOptions
        | CommandId::RuntimesSignInStatus
        | CommandId::AccountsLs => REPORT_DEADLINE,
        _ if flag(invocation, "refresh") => REPORT_DEADLINE,
        _ => FANOUT_DEADLINE,
    })
}

pub(super) async fn within_deadline(
    home: &Path,
    local: &str,
    host: &str,
    command: CommandId,
    deadline: Option<Duration>,
    request: impl std::future::Future<Output = Result<Envelope, ErrorRecord>>,
) -> Result<Envelope, ErrorRecord> {
    let Some(deadline) = deadline else {
        return request.await;
    };
    if command == CommandId::Search || (host == local && crate::cli::account_fanout(command)) {
        return tokio::time::timeout(deadline, request)
            .await
            .unwrap_or_else(|_| Err(error("timeout", "host deadline exceeded")));
    }
    if host == local {
        return request.await;
    }
    let started = now();
    match tokio::time::timeout(deadline, request).await {
        Ok(result) => result,
        Err(_) if health::reached_since(home, host, started) => Err(error(
            "timeout",
            format!(
                "host is connected but did not answer within {} s",
                deadline.as_secs()
            ),
        )),
        Err(_) => {
            let failure = error(
                "unreachable",
                format!("host did not answer within {} s", deadline.as_secs()),
            );
            health::record(home, host, Some(&failure));
            Err(failure)
        }
    }
}
