mod providers;
#[cfg(test)]
use providers::provider_from_invocation;
#[cfg(test)]
use providers::provider_publication_stale;
use providers::provider_request;
pub use providers::providers;
mod models;
#[cfg(test)]
use models::model_edits;
pub use models::model_write;
mod probes;
pub(super) use probes::cached_roster;
pub(super) use probes::include_provider_models;
use probes::native_environment;
pub(super) use probes::native_probe;
use probes::probe_context;
pub(super) use probes::refresh_rosters;
use probes::runtime_cache;
pub use probes::runtime_reads;
use probes::runtime_tools;
pub(super) use probes::saved_roster;
mod update;
pub(super) use update::released;
pub use update::update;
mod sign_in;
pub use sign_in::sign_in;
mod accounts;
mod sign_out;
pub use accounts::accounts;
pub(super) use accounts::apply_selection;
pub(super) use accounts::launch_accounts;
pub(super) use accounts::{account_host, account_sign_in};
pub(super) use sign_out::{launchable, sign_out_warning};
mod execution;
pub(super) use execution::provider_execution;
use execution::provider_execution_identity;
use execution::provider_remote;
pub use execution::unit_commands;

use super::*;
use airship_engine::{
    config::document,
    runtimes::{
        ReadAdapter,
        roster::{self, Roster},
    },
};
use std::collections::BTreeMap;

fn defaults(
    config: &Value,
    host: &str,
    adapters: &BTreeMap<String, ReadAdapter>,
) -> Result<Value, ErrorRecord> {
    let mut role_runtimes = json!({});
    for role in ["orchestrator", "lane", "agent"] {
        let key = format!("{role}_runtime");
        if let Some(runtime) = config["hosts"][host]["defaults"][&key]
            .as_str()
            .or(config["defaults"][&key].as_str())
        {
            role_runtimes[role] = json!(runtime);
        }
    }
    let mut runtimes = json!({});
    for (runtime, adapter) in adapters {
        let mut rows = json!({});
        for role in ["default", "orchestrator", "lane", "agent"] {
            rows[role] =
                roster::defaults_row(config, host, runtime, role, *adapter, &Roster::default())?;
        }
        runtimes[runtime] = rows;
    }
    Ok(json!({"host":host, "role_runtimes":role_runtimes, "runtimes":runtimes}))
}

pub async fn dispatch(service: &Service) -> DispatchResult {
    let home = service.home.clone();
    let host = service.host.clone();
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let adapters: BTreeMap<_, _> = context
        .read_adapters
        .iter()
        .filter(|(name, _)| {
            roster::visible(name, std::env::var("AIRSHIP_TEST").as_deref() == Ok("1"))
        })
        .map(|(name, adapter)| (name.clone(), *adapter))
        .collect();
    let document = document::Document::load(&home)?;
    let mut config = document::defaults("")?;
    document::merge(&mut config, &document.raw);
    let mut result = defaults(&config, &host, &adapters)?;
    for (runtime, adapter) in &adapters {
        let cached = cached_roster(service, runtime).await?;
        for role in ["default", "orchestrator", "lane", "agent"] {
            result["runtimes"][runtime][role] =
                roster::defaults_row(&config, &host, runtime, role, *adapter, &cached)?;
        }
    }
    Ok((result, None))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod provider_metadata_tests;

#[cfg(test)]
mod model_write_tests;

pub(super) async fn gather<F: std::future::Future>(futures: Vec<F>) -> Vec<F::Output> {
    use std::task::Poll;
    let mut pending = futures
        .into_iter()
        .map(|future| Some(Box::pin(future)))
        .collect::<Vec<_>>();
    let mut results = (0..pending.len()).map(|_| None).collect::<Vec<_>>();
    std::future::poll_fn(|context| {
        for (index, future) in pending.iter_mut().enumerate() {
            if let Some(work) = future
                && let Poll::Ready(value) = work.as_mut().poll(context)
            {
                results[index] = Some(value);
                *future = None;
            }
        }
        if pending.iter().all(Option::is_none) {
            Poll::Ready(results.iter_mut().filter_map(Option::take).collect())
        } else {
            Poll::Pending
        }
    })
    .await
}

pub(super) async fn probe_argv(
    service: &Service,
    argv: Vec<String>,
    adapter: ReadAdapter,
    kind: &str,
    cwd: Option<&Path>,
) -> Result<airship_engine::host::probe::Output, ErrorRecord> {
    let (launcher, executable) = probe_context(service)?;
    let spec = probe_spec(argv, adapter, kind, cwd.unwrap_or(&service.home));
    run_probe(launcher, &executable, adapter, kind, spec)
        .await
        .map_err(|_| {
            error(
                "not_ready",
                "managed runtime probe failed; a running managed server is required",
            )
        })
}

pub(super) fn probe_spec(
    argv: Vec<String>,
    adapter: ReadAdapter,
    kind: &str,
    cwd: &Path,
) -> airship_engine::host::probe::Spec {
    airship_engine::host::probe::Spec {
        argv,
        cwd: cwd.to_owned(),
        environment: adapter.login_environment(),
        timeout_ms: match kind {
            "status" => 8000,
            "roster" => 12000,
            "update" => 240_000,
            _ => 5000,
        },
        byte_limit: if kind == "roster" {
            2 * 1024 * 1024
        } else {
            65536
        },
        terminal: false,
        code_pipe: false,
        read_environment: Vec::new(),
        input: (kind == "roster")
            .then(|| roster::roster_input(adapter))
            .flatten(),
        keep_tail: kind == "update",
    }
}

pub(super) async fn run_probe(
    launcher: &airship_engine::units::Launcher,
    executable: &Path,
    adapter: ReadAdapter,
    kind: &str,
    spec: airship_engine::host::probe::Spec,
) -> std::io::Result<airship_engine::host::probe::Output> {
    use airship_engine::{host::probe::run, runtimes::signin};
    let run = |spec| run(launcher.server.clone(), &launcher.paths, executable, spec);
    if kind == "status"
        && let Some(flag) = adapter.status_flag()
    {
        let help = probe_spec(
            roster::native_argv(adapter, "login-help"),
            adapter,
            "login-help",
            &spec.cwd,
        );
        let output = run(help).await?;
        if matches!(output.exit, None | Some(127)) {
            return Err(std::io::Error::other("login help unavailable"));
        }
        if !signin::supports(&output, flag) {
            return Err(std::io::ErrorKind::Unsupported.into());
        }
    }
    run(spec).await
}
