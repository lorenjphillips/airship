use airship_engine::host::process::{NativeProcessInspector, ProcessIdentity, ProcessInspector};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use xtask::safety::Fixture;

fn require(value: bool, message: &str) -> io::Result<()> {
    if value {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}

pub fn run_suite() -> io::Result<()> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let binary = executable
        .parent()
        .ok_or_else(|| io::Error::other("binary directory missing"))?
        .join("airship")
        .canonicalize()?;
    let python = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|path| path.join("python3.12"))
        .find(|path| path.is_file())
        .ok_or_else(|| io::Error::other("PENDING: reference interpreter unavailable"))?
        .canonicalize()?;
    let fixture = Fixture::new(&[binary.clone(), python.clone()])?;
    let arguments = [
        "config-scenario".into(),
        binary.into_os_string(),
        python.into_os_string(),
    ];
    #[cfg(target_os = "macos")]
    let status = {
        let result =
            fixture.run_measured(executable.as_os_str(), &arguments, Duration::from_secs(30))?;
        if !result.status.success() {
            eprint!("{}", String::from_utf8_lossy(&result.stderr));
        }
        result.status
    };
    #[cfg(not(target_os = "macos"))]
    let status = fixture.run(executable.as_os_str(), &arguments, Duration::from_secs(30))?;
    require(
        status.success(),
        &format!(
            "contained config read parity failed; evidence {}",
            fixture.root().display()
        ),
    )?;
    fixture.cleanup()
}

pub fn scenario(args: &[String]) -> io::Result<()> {
    require(
        args.len() == 2,
        "expected native binary and reference interpreter",
    )?;
    let home = PathBuf::from(
        std::env::var_os("AIRSHIP_HOME").ok_or_else(|| io::Error::other("fixture home missing"))?,
    );
    require(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "service guard missing",
    )?;
    let config = json!({"self":"box-a","hosts":{"box-a":{},"box-b":{"ssh":"fixture-worker","slots":4,"context":{"claude":{"limit_pct":50}}}},"history":{"keep":12}});
    let bytes = serde_json::to_vec(&config)?;
    fs::write(home.join("config.json"), &bytes)?;
    let child = Command::new(&args[0])
        .args(["service", "run"])
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .stdout(fs::File::create(home.join("service.stdout"))?)
        .stderr(fs::File::create(home.join("service.stderr"))?)
        .spawn()?;
    let identity = NativeProcessInspector.inspect(child.id())?.identity;
    let mut service = ServiceChild { child, identity };
    let deadline = Instant::now() + Duration::from_secs(5);
    while !home.join("run/service.sock").exists() {
        require(
            service.child.try_wait()?.is_none(),
            "foreground fixture service failed",
        )?;
        require(
            Instant::now() < deadline,
            "foreground fixture service readiness deadline",
        )?;
        std::thread::sleep(Duration::from_millis(10));
    }
    for argv in [
        vec!["config", "get", "history.keep"],
        vec!["config", "get"],
        vec!["config", "get", "history.keep", "--resolved"],
        vec!["config", "get", "context.claude.limit_pct", "--resolved"],
        vec![
            "config",
            "get",
            "context.claude.limit_pct",
            "--resolved",
            "--host",
            "box-b",
        ],
        vec!["config", "validate"],
        vec!["host", "ls"],
    ] {
        let native = capture(&args[0], &[], &argv)?;
        let reference = capture(&args[1], &["-m", "airship"], &argv)?;
        let native: Value = serde_json::from_slice(&native)?;
        let reference: Value = serde_json::from_slice(&reference)?;
        require(
            native == reference,
            &format!("reference mismatch for {argv:?}: native={native}, reference={reference}"),
        )?;
        require(
            fs::read(home.join("config.json"))? == bytes,
            "config read modified source",
        )?;
        require(
            !home.join("host.json").exists(),
            "read published host configuration",
        )?;
    }
    capture(&args[0], &[], &["service", "stop", "--operator"])?;
    while service.child.try_wait()?.is_none() {
        require(
            Instant::now() < deadline,
            "foreground fixture service shutdown deadline",
        )?;
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::write(home.join("config.json"), "{invalid")?;
    let validation: Value =
        serde_json::from_slice(&capture(&args[0], &[], &["config", "validate"])?)?;
    require(
        validation["ok"] == true && validation["data"]["valid"] == false,
        "invalid config validation did not stay available",
    )?;
    let raw = capture(&args[0], &[], &["config", "get", "--raw"])?;
    require(raw == b"{invalid", "raw config did not preserve bytes")?;
    Ok(())
}

struct ServiceChild {
    child: Child,
    identity: ProcessIdentity,
}
impl Drop for ServiceChild {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None))
            && NativeProcessInspector
                .inspect(self.child.id())
                .is_ok_and(|process| process.identity == self.identity)
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn capture(program: &str, prefix: &[&str], arguments: &[&str]) -> io::Result<Vec<u8>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| io::Error::other("repository missing"))?;
    let output = Command::new(program)
        .args(prefix)
        .args(arguments)
        .arg("--json")
        .env("PYTHONPATH", root)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;
    require(
        output.status.success(),
        &format!(
            "config command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    )?;
    Ok(output.stdout)
}
