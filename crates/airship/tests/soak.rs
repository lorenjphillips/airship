mod support;

use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use support::Fixture;

const WARM: Duration = Duration::from_secs(4);
const SOAK: Duration = Duration::from_secs(8);
const JOBS_LIMIT: u64 = 4;
const CONNECTIONS_LIMIT: u64 = 33;
const GROWTH_LIMIT: u64 = 4 * 1024 * 1024;

fn footprint(pid: u32) -> Result<u64, Box<dyn std::error::Error>> {
    if Path::new("/proc").join(pid.to_string()).exists() {
        let rollup = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))?;
        let kilobytes: u64 = rollup
            .lines()
            .filter(|line| line.starts_with("Pss:") || line.starts_with("SwapPss:"))
            .filter_map(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok())
            .sum();
        return Ok(kilobytes * 1024);
    }
    let output = Command::new("/usr/bin/footprint")
        .args(["--format", "bytes", "--noCategories", &pid.to_string()])
        .stdin(Stdio::null())
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    text.lines()
        .find_map(|line| {
            line.split("Footprint:")
                .nth(1)?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
        .ok_or_else(|| "footprint unavailable".into())
}

#[test]
fn service_memory_and_job_count_stay_bounded_under_watch_load()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = Fixture::start("soak", "1")?;
    let pid = fixture.children[0].id();
    let started = Instant::now();

    let watch = ["status", "--host", "all", "--watch", "--json"];
    let steady = fixture.spawn(&watch, Stdio::piped())?;
    let mut stream = fixture.children[steady]
        .stdout
        .take()
        .ok_or("watch output unavailable")?;
    let reader = std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        while stream.read(&mut buffer).is_ok_and(|read| read > 0) {}
    });
    fixture.spawn(&watch, Stdio::piped())?;

    let mut before = None;
    let mut samples = 0;
    let mut peak_jobs = 0;
    let mut peak_connections = 0;
    while started.elapsed() < WARM + SOAK {
        let mut churn = fixture
            .command()
            .args(watch)
            .stdout(Stdio::null())
            .spawn()?;
        std::thread::sleep(Duration::from_millis(150));
        churn.kill()?;
        churn.wait()?;
        let gauges = fixture.gauges().ok_or("service stopped answering")?;
        peak_jobs = peak_jobs.max(gauges["jobs"].as_u64().ok_or("jobs gauge missing")?);
        peak_connections = peak_connections.max(
            gauges["connections"]
                .as_u64()
                .ok_or("connections gauge missing")?,
        );
        if before.is_none() && started.elapsed() >= WARM {
            before = Some(footprint(pid)?);
        }
        samples += 1;
    }
    let before = before.ok_or("soak ended before the warm-up")?;
    let after = footprint(pid)?;
    assert!(samples >= 10, "only {samples} samples");
    assert!(
        fixture.children[0].try_wait()?.is_none(),
        "service exited during the soak"
    );
    assert!(
        peak_jobs <= JOBS_LIMIT,
        "service held {peak_jobs} background jobs"
    );
    assert!(
        peak_connections <= CONNECTIONS_LIMIT,
        "service held {peak_connections} connections"
    );
    let growth = after.saturating_sub(before);
    assert!(
        growth < GROWTH_LIMIT,
        "footprint grew {growth} bytes ({before} -> {after}) in {SOAK:?}"
    );
    drop(fixture);
    let _ = reader.join();
    Ok(())
}
