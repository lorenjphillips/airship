use serde::{Deserialize, Serialize};
use std::{io::Read, path::Path, process::Stdio, time::Duration};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Metrics {
    pub cpus: Option<usize>,
    pub load1: Option<f64>,
    pub mem_gb: Option<f64>,
    pub mem_free_pct: Option<f64>,
    pub disk_free_gb: Option<f64>,
    pub chip: Option<String>,
}

fn number(value: &str) -> Option<f64> {
    value
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite() && *n >= 0.0)
}

fn bounded_file(path: &Path) -> Option<String> {
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(1_048_577)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= 1_048_576).then_some(text)
}

fn linux_memory(text: &str) -> (Option<f64>, Option<f64>) {
    let field = |name: &str| {
        text.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key == name)
                .then(|| value.split_whitespace().next().and_then(number))
                .flatten()
        })
    };
    let total = field("MemTotal").filter(|total| *total > 0.0);
    let available = field("MemAvailable");
    (
        total.map(|n| n * 1024.0 / 1_073_741_824.0),
        total
            .zip(available)
            .filter(|(total, free)| free <= total)
            .map(|(total, free)| free * 100.0 / total),
    )
}

fn pressure(text: &str) -> Option<f64> {
    text.lines().find_map(|line| {
        let (_, value) = line.split_once("free percentage:")?;
        number(value.trim().strip_suffix('%')?).filter(|value| *value <= 100.0)
    })
}

async fn probe(executable: &str, args: &[&str]) -> Option<String> {
    use tokio::io::AsyncReadExt;
    let mut child = tokio::process::Command::new(executable)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let attempt = async {
        let mut bytes = Vec::new();
        (&mut stdout)
            .take(65537)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        if bytes.len() > 65536 || !child.wait().await.ok()?.success() {
            return None;
        }
        String::from_utf8(bytes)
            .ok()
            .map(|text| text.trim().to_owned())
    };
    tokio::time::timeout(Duration::from_secs(2), attempt)
        .await
        .ok()
        .flatten()
}

pub async fn collect(home: &Path) -> Metrics {
    let home = home.to_owned();
    let mut metrics = tokio::task::spawn_blocking(move || {
        let disk_free_gb = nix::sys::statvfs::statvfs(&home).ok().map(|stat| {
            stat.blocks_available() as f64 * stat.fragment_size() as f64 / 1_000_000_000.0
        });
        let mut metrics = Metrics {
            cpus: std::thread::available_parallelism().ok().map(usize::from),
            disk_free_gb,
            ..Metrics::default()
        };
        if cfg!(target_os = "linux") {
            if let Some(text) = bounded_file(Path::new("/proc/meminfo")) {
                (metrics.mem_gb, metrics.mem_free_pct) = linux_memory(&text);
            }
            metrics.load1 = bounded_file(Path::new("/proc/loadavg"))
                .and_then(|text| text.split_whitespace().next().and_then(number));
            metrics.chip = bounded_file(Path::new("/proc/cpuinfo")).and_then(|text| {
                text.lines().find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    (["model name", "Hardware", "Model"].contains(&key.trim())
                        && !value.trim().is_empty())
                    .then(|| value.trim().to_owned())
                })
            });
        }
        metrics
    })
    .await
    .unwrap_or_default();
    if cfg!(target_os = "macos") {
        let facts = probe(
            "/usr/sbin/sysctl",
            &["-n", "hw.memsize", "vm.loadavg", "machdep.cpu.brand_string"],
        )
        .await;
        let mut fields = facts.as_deref().unwrap_or_default().lines();
        let memory = fields.next();
        let load = fields.next();
        let chip = fields.next();
        let free = probe("/usr/bin/memory_pressure", &[]).await;
        metrics.mem_gb = memory
            .as_deref()
            .and_then(number)
            .map(|n| n / 1_073_741_824.0);
        metrics.mem_free_pct = free.as_deref().and_then(pressure);
        metrics.load1 = load.as_deref().and_then(|text| {
            text.trim_matches(|c: char| c == '{' || c == '}' || c.is_whitespace())
                .split_whitespace()
                .next()
                .and_then(number)
        });
        metrics.chip = chip.filter(|value| !value.is_empty()).map(String::from);
    }
    metrics
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_parsers_refuse_unknown_and_invalid_samples() {
        assert_eq!(
            linux_memory("MemTotal: 8388608 kB\nMemAvailable: 2097152 kB\n"),
            (Some(8.0), Some(25.0))
        );
        assert_eq!(
            linux_memory("MemTotal: 0 kB\nMemAvailable: 2 kB"),
            (None, None)
        );
        assert_eq!(
            linux_memory("MemTotal: 100 kB\nMemAvailable: 101 kB").1,
            None
        );
        assert_eq!(linux_memory("MemTotal: 100 kB").1, None);
        assert_eq!(
            pressure("System-wide memory free percentage: 37%"),
            Some(37.0)
        );
        assert_eq!(pressure("System-wide memory free percentage: 101%"), None);
        assert_eq!(number("NaN"), None);
        assert_eq!(number("-1"), None);
    }
}
