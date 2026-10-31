#[cfg(target_os = "macos")]
use xtask::safety::Fixture;
#[cfg(target_os = "linux")]
#[path = "tmux_linux.rs"]
mod linux_fixture;
#[cfg(target_os = "linux")]
use linux_fixture::Fixture;
use ownership::OwnedChild;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use xtask::process_ownership as ownership;

const SESSION: &str = "87654321-4321-4321-8321-123456789abc";
const UNIT: &str = "cutover-fixture";
const MESSAGE: &str = "Synthetic cutover delivery";

fn require(value: bool, message: impl std::fmt::Display) -> io::Result<()> {
    if value {
        Ok(())
    } else {
        Err(io::Error::other(message.to_string()))
    }
}
fn wait(mut check: impl FnMut() -> io::Result<bool>) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        if check()? {
            return Ok(());
        }
        require(Instant::now() < deadline, "cutover observation deadline")?;
        thread::sleep(Duration::from_millis(100));
    }
}

pub fn run() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let bin = exe
        .parent()
        .ok_or_else(|| io::Error::other("executable parent missing"))?;
    let airship = bin.join("airship");
    #[cfg(target_os = "macos")]
    let tmux = PathBuf::from("/opt/homebrew/bin/tmux");
    #[cfg(target_os = "linux")]
    let tmux = PathBuf::from("/opt/offline/usr/bin/tmux");
    require(
        airship.is_file() && tmux.is_file(),
        "PENDING: build native airship; tmux required",
    )?;
    let mut tools = vec![
        airship.clone(),
        tmux.clone(),
        "/bin/sh".into(),
        "/bin/bash".into(),
        "/usr/bin/env".into(),
        "/bin/sleep".into(),
        "/bin/cat".into(),
    ];
    #[cfg(target_os = "macos")]
    tools.extend([
        "/usr/sbin/lsof".into(),
        "/usr/sbin/sysctl".into(),
        "/usr/bin/memory_pressure".into(),
    ]);
    let mut fixture = Fixture::new(&tools)?;
    #[cfg(target_os = "macos")]
    {
        let wrapper = fixture.root().join("bin/tmux");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexec '{}' -N \"$@\"\n",
                tmux.display().to_string().replace('\'', "'\"'\"'")
            ),
        )?;
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))?;
        fixture.allow_fixture_executable(&wrapper)?;
        let probe = fixture.run_measured(
            exe.as_os_str(),
            &["cutover-scenario".into(), "--environment".into()],
            Duration::from_secs(5),
        )?;
        require(
            probe.status.success(),
            "cutover contained environment probe failed",
        )?;
        let environment: BTreeMap<String, String> = serde_json::from_slice(&probe.stdout)?;
        let profiles = fs::read_dir(fixture.root())?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<io::Result<Vec<_>>>()?;
        let profiles: Vec<_> = profiles
            .into_iter()
            .filter(|path| path.extension().is_some_and(|extension| extension == "sb"))
            .collect();
        require(profiles.len() == 1, "ambiguous cutover containment profile")?;
        let profile = fixture.root().join("cutover.sb");
        fs::write(
            &profile,
            format!(
                "{}\n(allow file-write* (literal \"/dev/null\"))\n(allow signal (target same-sandbox))\n",
                fs::read_to_string(&profiles[0])?
            ),
        )?;
        let output = fixture.root().join("cutover.stdout");
        let errors = fixture.root().join("cutover.stderr");
        let mut command = Command::new("/usr/bin/sandbox-exec");
        command
            .arg("-f")
            .arg(profile)
            .arg(&exe)
            .arg("cutover-scenario")
            .arg(&airship)
            .arg(&tmux)
            .env_clear()
            .envs(environment)
            .env("SHELL", "/bin/sh")
            .current_dir(fixture.root())
            .stdin(Stdio::null())
            .stdout(fs::File::create(&output)?)
            .stderr(fs::File::create(&errors)?);
        let result = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(240));
        print!("{}", fs::read_to_string(output)?);
        eprint!("{}", fs::read_to_string(errors)?);
        require(
            result?.success(),
            format!(
                "cutover failed; retained evidence {}",
                fixture.root().display()
            ),
        )?;
    }
    #[cfg(target_os = "linux")]
    fixture.run(
        &exe,
        &[
            "cutover-scenario".into(),
            airship.into_os_string(),
            tmux.into_os_string(),
        ],
        Duration::from_secs(240),
        "cutover-passed",
    )?;
    fixture.cleanup()?;
    println!("native cutover smoke passed");
    Ok(())
}

struct Smoke {
    root: PathBuf,
    airship: PathBuf,
    tmux: PathBuf,
    socket: PathBuf,
    serial: usize,
    last: String,
}
impl Smoke {
    fn pane(&self) -> io::Result<String> {
        let out = self.root.join("pane.stdout");
        let mut command = Command::new(&self.tmux);
        command
            .arg("-S")
            .arg(&self.socket)
            .args(["capture-pane", "-p", "-t", UNIT, "-S", "-40"])
            .stdin(Stdio::null())
            .stdout(fs::File::create(&out)?)
            .stderr(Stdio::null());
        OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(5))?;
        fs::read_to_string(out)
    }
    fn cli(&mut self, args: &[&str], success: bool) -> io::Result<Value> {
        self.serial += 1;
        let out = self.root.join(format!("step-{}.stdout", self.serial));
        let err = out.with_extension("stderr");
        let mut command = Command::new(&self.airship);
        command
            .args(args)
            .arg("--json")
            .stdin(Stdio::null())
            .stdout(fs::File::create(&out)?)
            .stderr(fs::File::create(&err)?);
        self.last = format!("step {} argv {:?} --json", self.serial, args);
        let status = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(55));
        let text = fs::read_to_string(out)?;
        self.last.push_str(&format!(
            "\nenvelope {text}\nstderr {}",
            fs::read_to_string(err)?
        ));
        let status = status?;
        let envelope: airship_protocol::public::Envelope = serde_json::from_str(&text)?;
        require(
            envelope.schema == "airship/v1" && envelope.ok == envelope.error.is_none(),
            "invalid public envelope",
        )?;
        require(
            status.success() == envelope.ok,
            "CLI exit/envelope mismatch",
        )?;
        require(
            !success || envelope.ok,
            format!("cutover command refused: {text}"),
        )?;
        if envelope.ok {
            Ok(envelope.data)
        } else {
            Ok(Value::Null)
        }
    }
    fn exercise(&mut self) -> io::Result<()> {
        let home = self.root.join("home/.airship");
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
        fs::write(home.join("config.json"), json!({"self":"fixture-host","hosts":{"fixture-host":{"slots":2,"heavy_slots":2}},"tmux":{"watch":[]}}).to_string())?;
        self.cli(&["init", "--no-scheduler"], true)?;
        let config = self.root.join("tmux.conf");
        fs::write(
            &config,
            "set -g default-shell /bin/sh\nset -g exit-empty off\n",
        )?;
        let mut command = Command::new(&self.tmux);
        command
            .arg("-S")
            .arg(&self.socket)
            .args(["-D", "-f"])
            .arg(config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(self.root.join("tmux.stderr"))?);
        let server = OwnedChild::spawn(&mut command)?;
        fs::write(self.root.join("tmux.pid"), server.child.id().to_string())?;
        wait(|| Ok(self.socket.exists()))?;
        let mut command = Command::new(&self.airship);
        command
            .args(["service", "run", "--json"])
            .env("SHELL", "/bin/sh")
            .stdin(Stdio::null())
            .stdout(fs::File::create(self.root.join("service.stdout"))?)
            .stderr(fs::File::create(self.root.join("service.stderr"))?);
        let mut service = OwnedChild::spawn(&mut command)?;
        fs::write(
            self.root.join("service.pid"),
            service.child.id().to_string(),
        )?;
        let outcome = (|| {
            wait(|| Ok(home.join("run/service.sock").exists()))?;
            let cwd = self.root.join("workspace");
            fs::create_dir(&cwd)?;
            fs::write(cwd.join("fixture.txt"), "Synthetic cutover workspace\n")?;
            let cwd = cwd
                .to_str()
                .ok_or_else(|| io::Error::other("workspace encoding"))?;
            self.cli(
                &[
                    "start",
                    UNIT,
                    "--runtime",
                    "stub",
                    "--resume",
                    SESSION,
                    "--idle",
                    "--cwd",
                    cwd,
                ],
                true,
            )?;
            wait(|| {
                let shown = self.cli(&["show", UNIT], true)?;
                Ok(shown["unit"]["activity"] == "idle"
                    && shown["unit"]["observation_complete"] == true)
            })?;
            let models = self.cli(&["models", "ls", "--refresh"], true)?;
            let tools = &models["hosts"][0]["runtimes"]["stub"];
            require(
                tools["installed"] == true
                    && tools["logged_in"] == true
                    && tools["version"] == "1.0.0",
                format!("bundled runtime probe failed: {tools}"),
            )?;
            self.cli(&["send", UNIT, "--text", MESSAGE], true)?;
            let before = self.cli(&["show", UNIT], true)?;
            let unit_dir = home.join("units").join(UNIT);
            let receipt = unit_dir.join("stub-received.jsonl");
            wait(|| {
                if !receipt.exists() {
                    return Ok(false);
                }
                Ok(fs::read_to_string(&receipt)?
                    .lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .any(|row| row["text"] == MESSAGE))
            })?;
            self.cli(&["ls"], true)?;
            wait(|| {
                Ok(self
                    .cli(&["move", "check", UNIT, "--to", "fixture-host"], false)
                    .is_ok_and(|data| data.get("error").is_none() && !data.is_null()))
            })?;
            let moved = self.cli(&["move", UNIT, "--to", "fixture-host", "--detach"], true)?;
            let id = moved["move_id"]
                .as_str()
                .ok_or_else(|| io::Error::other("move id missing"))?;
            let done = self.cli(&["move", "wait", id, "--timeout", "45"], true)?;
            require(
                done["outcome"] == "moved",
                format!("move did not complete: {done}"),
            )?;
            let after = self.cli(&["show", UNIT], true)?;
            require(
                before["unit"]["session_id"] == SESSION && after["unit"]["session_id"] == SESSION,
                "move changed native session",
            )?;
            require(
                before["unit"]["launch_id"] != after["unit"]["launch_id"],
                "move did not create resumed launch",
            )?;
            wait(|| {
                let state: Value =
                    serde_json::from_slice(&fs::read(unit_dir.join("stub-state.json"))?)?;
                Ok(state["session_id"] == SESSION && state["status"] == "idle")
            })?;
            let argv: Vec<String> =
                serde_json::from_slice(&fs::read(unit_dir.join("stub-argv.json"))?)?;
            require(
                argv.windows(2)
                    .any(|pair| pair[0] == "--resume" && pair[1] == SESSION),
                "runtime did not resume same native session",
            )?;
            self.cli(&["stop", UNIT], true)?;
            self.cli(&["service", "stop", "--operator"], true)?;
            require(
                service.wait(Duration::from_secs(10))?.success(),
                "foreground service stop failed",
            )?;
            let text = fs::read_to_string(self.root.join("service.stdout"))?;
            self.last = format!("step service exit argv [service, run, --json]\nenvelope {text}");
            let envelope: airship_protocol::public::Envelope = serde_json::from_str(&text)?;
            require(
                envelope.schema == "airship/v1" && envelope.ok && envelope.error.is_none(),
                "foreground service envelope failed",
            )?;
            Ok(())
        })();
        if let Err(error) = &outcome {
            eprintln!(
                "cutover failure: {error}\n{}\npane last 40 lines:\n{}",
                self.last,
                self.pane()
                    .unwrap_or_else(|error| format!("pane unavailable: {error}"))
            );
            let _ = self.cli(&["stop", UNIT], true);
            let _ = self.cli(&["service", "stop", "--operator"], true);
        }
        drop(service);
        drop(server);
        outcome
    }
}

pub fn scenario(args: &[String]) -> io::Result<()> {
    if args == ["--environment"] {
        println!(
            "{}",
            serde_json::to_string(&std::env::vars().collect::<BTreeMap<_, _>>())?
        );
        return Ok(());
    }
    require(
        args.len() == 2,
        "cutover scenario requires native binary and tmux",
    )?;
    #[cfg(target_os = "linux")]
    linux_fixture::verify()?;
    require(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "cutover requires service guard",
    )?;
    let home = PathBuf::from(
        std::env::var_os("HOME").ok_or_else(|| io::Error::other("fixture HOME missing"))?,
    )
    .canonicalize()?;
    let root = home
        .parent()
        .ok_or_else(|| io::Error::other("fixture parent missing"))?
        .to_path_buf();
    require(
        root.file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-")),
        "cutover fixture root invalid",
    )?;
    let socket = PathBuf::from(
        std::env::var_os("AIRSHIP_TMUX_SOCKET")
            .ok_or_else(|| io::Error::other("fixture socket missing"))?,
    );
    require(
        socket == root.join("run/tmux.sock") && !socket.exists(),
        "cutover requires unused private socket",
    )?;
    let mut smoke = Smoke {
        root,
        airship: args[0].clone().into(),
        tmux: args[1].clone().into(),
        socket,
        serial: 0,
        last: String::new(),
    };
    if let Err(error) = smoke.exercise() {
        eprintln!(
            "cutover failed: {error}\n{}\npane last 40 lines:\n{}",
            smoke.last,
            smoke
                .pane()
                .unwrap_or_else(|error| format!("pane unavailable: {error}"))
        );
        return Err(error);
    }
    fs::write(smoke.root.join("cutover-passed"), "passed")
}
