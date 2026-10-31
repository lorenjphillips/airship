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
    run_suite_mode("reads")
}

pub fn run_mutations_suite() -> io::Result<()> {
    run_suite_mode("mutations")
}

pub fn run_install_suite() -> io::Result<()> {
    run_suite_mode("install")
}

fn run_suite_mode(mode: &str) -> io::Result<()> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let binary = executable
        .parent()
        .ok_or_else(|| io::Error::other("binary directory missing"))?
        .join("airship")
        .canonicalize()?;
    let executables = vec![binary.clone()];
    let argument = format!("--{mode}").into();
    let fixture = Fixture::new(&executables)?;
    let arguments = ["config-scenario".into(), binary.into_os_string(), argument];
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
    require(args.len() == 2, "expected native binary and scenario mode")?;
    let home = PathBuf::from(
        std::env::var_os("AIRSHIP_HOME").ok_or_else(|| io::Error::other("fixture home missing"))?,
    );
    require(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "service guard missing",
    )?;
    if args[1] == "--install" {
        return install_scenario(&args[0], &home);
    }
    let mutations = args[1] == "--mutations";
    let mut config = json!({"self":"box-a","hosts":{"box-a":{},"box-b":{"ssh":"fixture-worker","slots":4,"context":{"claude":{"limit_pct":50}}}},"history":{"keep":12}});
    if mutations {
        config["hosts"]
            .as_object_mut()
            .ok_or_else(|| io::Error::other("fixture hosts missing"))?
            .remove("box-b");
    }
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
    if mutations {
        mutation_cases(&args[0], &home, &bytes)?;
    } else {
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
            let native: Value = serde_json::from_slice(&native)?;
            require(
                native["ok"] == true && native["schema"] == "airship/v1",
                "config read envelope failed",
            )?;
            match argv.as_slice() {
                ["config", "get", "history.keep"] => {
                    require(native["data"]["value"] == 12, "raw history value differs")?
                }
                ["config", "validate"] => {
                    require(native["data"]["valid"] == true, "valid fixture rejected")?
                }
                _ => require(!native["data"].is_null(), "read payload missing")?,
            }
            require(
                fs::read(home.join("config.json"))? == bytes,
                "config read modified source",
            )?;
            require(
                !home.join("host.json").exists(),
                "read published host configuration",
            )?;
        }
    }
    capture(&args[0], &[], &["service", "stop", "--operator"])?;
    let deadline = Instant::now() + Duration::from_secs(5);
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
    capture_status(program, prefix, arguments, 0)
}

fn capture_status(
    program: &str,
    prefix: &[&str],
    arguments: &[&str],
    status: i32,
) -> io::Result<Vec<u8>> {
    let output = Command::new(program)
        .args(prefix)
        .args(arguments)
        .arg("--json")
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;
    require(
        output.status.code() == Some(status),
        &format!(
            "config command {arguments:?} failed: status {:?}, stdout {}, stderr {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )?;
    Ok(output.stdout)
}

fn mutation_cases(binary: &str, home: &Path, before: &[u8]) -> io::Result<()> {
    let socket = PathBuf::from(
        std::env::var_os("AIRSHIP_TMUX_SOCKET")
            .ok_or_else(|| io::Error::other("fixture tmux socket missing"))?,
    );
    require(!socket.exists(), "mutation fixture has a terminal server")?;
    let dry: Value = serde_json::from_slice(&capture(
        binary,
        &[],
        &["config", "set", "history.keep", "13", "--dry-run"],
    )?)?;
    require(
        dry["data"]["dry_run"] == true,
        "config dry run was not identified",
    )?;
    require(
        fs::read(home.join("config.json"))? == before,
        "config dry run changed config",
    )?;
    require(
        !home.join("host.json").exists(),
        "config dry run published host settings",
    )?;
    capture(binary, &[], &["config", "set", "history.keep", "13"])?;
    let published: Value = serde_json::from_slice(&fs::read(home.join("host.json"))?)?;
    require(
        published["settings"]["history"]["keep"] == 13,
        "set did not apply local settings",
    )?;
    let listener = std::os::unix::net::UnixListener::bind(&socket)?;
    let broken: Value = serde_json::from_slice(&capture_status(
        binary,
        &[],
        &["config", "set", "history.keep", "13"],
        7,
    )?)?;
    drop(listener);
    fs::remove_file(socket)?;
    require(
        broken["error"]["code"] == "unreachable",
        "existing terminal refresh failure was hidden",
    )?;
    capture(binary, &[], &["config", "unset", "history.keep"])?;
    let raw: Value = serde_json::from_slice(&fs::read(home.join("config.json"))?)?;
    require(
        raw["history"].get("keep").is_none(),
        "unset retained source key",
    )?;
    capture(binary, &[], &["host", "set", "box-a", "--slots", "5"])?;
    let published: Value = serde_json::from_slice(&fs::read(home.join("host.json"))?)?;
    require(
        published["host"]["slots"] == 5,
        "host set did not publish capacity",
    )?;
    let before = fs::read(home.join("config.json"))?;
    capture_status(
        binary,
        &[],
        &[
            "config",
            "set",
            "hosts.box-a.permissions.mode",
            "unattended",
        ],
        6,
    )?;
    require(
        fs::read(home.join("config.json"))? == before,
        "protected key changed config",
    )?;
    let added: Value = serde_json::from_slice(&capture(
        binary,
        &[],
        &[
            "host",
            "add",
            "box-b",
            "--ssh",
            "fixture-worker",
            "--no-deploy",
        ],
    )?)?;
    require(
        added["data"]["deployed"] == false && added["data"]["stale"] == json!(["box-b"]),
        "inventory-only host add did not retain pending publication",
    )?;
    let partial: Value = serde_json::from_slice(&capture_status(
        binary,
        &[],
        &["config", "push", "--host", "box-b"],
        8,
    )?)?;
    require(
        partial["error"]["details"]["stale"] == json!(["box-b"]),
        "config push did not retain stale remote target",
    )?;
    capture(binary, &[], &["host", "rm", "box-b", "--force"])?;
    let raw: Value = serde_json::from_slice(&fs::read(home.join("config.json"))?)?;
    require(
        raw["hosts"].get("box-b").is_none(),
        "forced inventory removal retained worker",
    )?;
    capture(binary, &[], &["config", "push", "--host", "box-a"])?;
    Ok(())
}

fn install_scenario(binary: &str, home: &Path) -> io::Result<()> {
    let dry: Value = serde_json::from_slice(&capture(
        binary,
        &[],
        &["init", "--no-scheduler", "--dry-run"],
    )?)?;
    require(dry["data"]["dry_run"] == true, "init dry run missing")?;
    require(
        !home.join("state/control.sqlite3").exists(),
        "dry run opened writer",
    )?;
    require(!home.join("config.json").exists(), "dry run created config")?;
    let initialized: Value =
        serde_json::from_slice(&capture(binary, &[], &["init", "--no-scheduler"])?)?;
    require(
        initialized["data"]["scheduler"] == false,
        "scheduler choice missing",
    )?;
    require(
        home.join("lib/frameworks/default/framework.json").is_file(),
        "framework missing",
    )?;
    let before = fs::read(home.join("config.json"))?;
    capture(binary, &[], &["init"])?;
    require(
        fs::read(home.join("config.json"))? == before,
        "repeat init changed config",
    )?;
    let child = Command::new(binary)
        .args(["service", "run"])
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
            "initialized service failed",
        )?;
        require(
            Instant::now() < deadline,
            "initialized service readiness deadline",
        )?;
        std::thread::sleep(Duration::from_millis(10));
    }
    let status: Value = serde_json::from_slice(&capture(binary, &[], &["service", "status"])?)?;
    require(
        status["data"]["running"] == true,
        "initialized service unavailable",
    )?;
    capture(binary, &[], &["init"])?;
    let dry: Value = serde_json::from_slice(&capture(
        binary,
        &[],
        &["uninstall", "--keep-data", "--dry-run"],
    )?)?;
    require(dry["data"]["dry_run"] == true, "uninstall dry run missing")?;
    capture(binary, &[], &["uninstall", "--keep-data"])?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while service.child.try_wait()?.is_none() {
        require(
            Instant::now() < deadline,
            "initialized service shutdown deadline",
        )?;
        std::thread::sleep(Duration::from_millis(10));
    }
    require(
        home.join("config.json").is_file() && home.join("state/control.sqlite3").is_file(),
        "keep-data lost durable state",
    )?;
    require(
        !home.join("lib").exists() && !home.join("run").exists(),
        "keep-data retained executable state",
    )?;
    let refused: Value =
        serde_json::from_slice(&capture_status(binary, &[], &["service", "run"], 5)?)?;
    require(
        refused["error"]["code"] == "busy",
        "retained home lost its maintenance fence",
    )?;
    capture(binary, &[], &["uninstall"])?;
    require(!home.exists(), "final uninstall retained home")?;
    Ok(())
}
