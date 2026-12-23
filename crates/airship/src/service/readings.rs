use airship_engine::host::metrics::Metrics;
use std::path::Path;

#[cfg(not(test))]
pub(super) async fn sample(home: &Path) -> Metrics {
    airship_engine::host::metrics::collect(home).await
}

#[cfg(test)]
pub(super) async fn sample(_: &Path) -> Metrics {
    Metrics {
        mem_free_pct: Some(50.0),
        disk_free_gb: Some(100.0),
        ..Metrics::default()
    }
}
