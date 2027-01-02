use super::*;

pub(in crate::service) async fn installation_rows<
    F: Future<Output = Result<airship_engine::host::probe::Output, ErrorRecord>>,
>(
    host: &str,
    name: &str,
    adapter: ReadAdapter,
    probe: impl Fn(&'static str) -> F,
) -> (Vec<Check>, bool) {
    let version = probe("version").await;
    let installed = version.as_ref().is_ok_and(|output| output.exit == Some(0));
    let installation = Check::new(
        &format!("runtime.{name}"),
        if installed { Level::Pass } else { Level::Warn },
        if installed {
            format!("{name} is installed")
        } else {
            format!("{name} is unavailable in the selected context")
        },
    )
    .detail(
        version
            .as_ref()
            .ok()
            .and_then(|output| roster::native_version(&output.stdout, &output.stderr))
            .unwrap_or_else(|| {
                version
                    .as_ref()
                    .err()
                    .map(|failure| failure.message.clone())
                    .unwrap_or_default()
            }),
    )
    .remedy(format!("install {name} and check the runtime PATH"));
    let fallback = if let Ok(output) = version
        && installed
    {
        adapter
            .automatic_runner_check(host, &output.stdout, &installation.detail, || async {
                probe("runner-help")
                    .await
                    .ok()
                    .filter(|output| output.exit == Some(0))
                    .map(|output| output.stdout)
            })
            .await
    } else {
        None
    };
    let mut rows = vec![installation];
    rows.extend(fallback);
    (rows, installed)
}
