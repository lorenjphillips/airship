use serde_json::Value;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const WARM: Duration = Duration::from_secs(4);
const SOAK: Duration = Duration::from_secs(8);
const JOBS_LIMIT: u64 = 4;
const CONNECTIONS_LIMIT: u64 = 33;
const GROWTH_LIMIT: u64 = 4 * 1024 * 1024;

struct Fixture {
    root: PathBuf,
    children: Vec<Child>,
}

impl Fixture {
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_airship"));
        command
            .env("AIRSHIP_HOME", self.root.join("home"))
            .env("AIRSHIP_TMUX_SOCKET", self.root.join("tmux.sock"))
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .env("AIRSHIP_TICK_MS", "1")
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    fn spawn(&mut self, arguments: &[&str], output: Stdio) -> std::io::Result<usize> {
        let child = self.command().args(arguments).stdout(output).spawn()?;
        self.children.push(child);
        Ok(self.children.len() - 1)
    }

    fn gauges(&self) -> Option<Value> {
        let output = self
            .command()
            .args(["whoami", "--json"])
            .stdout(Stdio::piped())
            .output()
            .ok()?;
        let envelope: Value = serde_json::from_slice(&output.stdout).ok()?;
        envelope["data"].get("service").cloned()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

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
    let root = std::env::temp_dir().join(format!("as-soak-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root)?;
    let mut fixture = Fixture {
        root,
        children: Vec::new(),
    };
    let service = fixture.spawn(&["service", "run"], Stdio::null())?;
    let pid = fixture.children[service].id();
    let started = Instant::now();
    while fixture.gauges().is_none() {
        if started.elapsed() > Duration::from_secs(10) {
            return Err("service did not become ready".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }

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
        fixture.children[service].try_wait()?.is_none(),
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
