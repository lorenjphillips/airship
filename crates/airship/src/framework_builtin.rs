mod cleanup;

use airship_engine::framework::{EntryPoint, Failure, Loader, hooks};
use airship_framework_default::native::{self, Host, Output};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, PipeReader, Read};
use std::os::unix::{fs::OpenOptionsExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub(crate) const LIMIT: u64 = 1024 * 1024;
const TIMED_OUT: &str = "framework subprocess timed out";
static WORKERS: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn loader<'a>(home: &'a Path, config: &Value, strict: bool) -> Loader<'a> {
    let mut loader = Loader::new(home);
    loader.bundled = airship_framework_default::RESOURCES
        .iter()
        .map(|resource| (resource.path, resource.bytes))
        .collect();
    loader.native_modes = airship_framework_default::NATIVE_MODES
        .iter()
        .copied()
        .collect();
    loader.setting_overrides = config["framework_settings"].clone();
    loader.strict = strict;
    loader
}

pub fn invocation(
    entry: &EntryPoint,
    executable: &Path,
    python: Option<&Path>,
    path: &OsStr,
) -> Result<hooks::Invocation, Failure> {
    if let Some(mode) = &entry.builtin {
        if !airship_framework_default::NATIVE_MODES.contains(&mode.as_str()) {
            return Err(failure(
                "framework_hook_failed",
                format!("unknown framework builtin: {mode}"),
            ));
        }
        Ok(hooks::Invocation {
            program: executable.to_owned(),
            arguments: vec!["--framework-builtin".into(), mode.into()],
        })
    } else {
        hooks::invocation(entry, python, path)
    }
}

pub fn dispatch(
    entry: &EntryPoint,
    hook: &str,
    request: &Value,
    context: &hooks::Context,
    timeout: Duration,
) -> Result<hooks::Reply, hooks::HookFailure> {
    let Some(mode) = &entry.builtin else {
        return hooks::dispatch(entry, hook, request, context, timeout);
    };
    let deadline = Instant::now() + timeout;
    let result: native::Result<hooks::Reply> = (|| {
        if serde_json::to_vec(request)
            .map_err(|e| e.to_string())?
            .len() as u64
            > LIMIT
        {
            return Err("hook request exceeds 1 MiB".into());
        }
        let mut environment = context.environment.clone();
        for key in ["AIRSHIP_UNIT", "TMUX", "TMUX_PANE"] {
            environment.remove(OsStr::new(key));
        }
        environment.insert("AIRSHIP_HOME".into(), context.home.as_os_str().into());
        environment.insert("AIRSHIP_BIN".into(), context.airship_bin.as_os_str().into());
        environment.insert("PATH".into(), context.path.clone());
        for (key, value) in [
            ("AIRSHIP_API", "1"),
            ("AIRSHIP_HOST", context.host.as_str()),
            ("AIRSHIP_FRAMEWORK", entry.framework.as_str()),
            ("AIRSHIP_HOOK", hook),
        ] {
            environment.insert(key.into(), value.into());
        }
        environment.insert(
            "AIRSHIP_FRAMEWORK_DIR".into(),
            entry.directory.as_os_str().into(),
        );
        if std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref() == Some(OsStr::new("1")) {
            environment.insert("AIRSHIP_TEST_NO_SERVICES".into(), "1".into());
        }

        let mut host = ProcessHost {
            bin: context.airship_bin.clone(),
            directory: entry.directory.clone(),
            environment,
            deadline: Some(deadline),
            bounded: true,
            warnings: vec![],
        };
        if WORKERS
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < 4).then_some(count + 1)
            })
            .is_err()
        {
            return Err("framework hook workers busy".into());
        }
        struct Permit;
        impl Drop for Permit {
            fn drop(&mut self) {
                WORKERS.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let permit = Permit;
        let mode = mode.clone();
        let request = request.clone();
        let (sender, receiver) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("framework-hook".into())
            .spawn(move || {
                let _permit = permit;
                let response = native::hook(&mode, &request, &mut host);
                let _ = sender.send((response, host));
            })
            .map_err(|e| e.to_string())?;
        let (response, host) = receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| "framework hook timed out".to_owned())?;
        let response = response?;
        if host
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err("framework hook timed out".into());
        }
        if response["ok"] != true {
            return Err(response["error"]["message"]
                .as_str()
                .unwrap_or("framework failed")
                .into());
        }
        if serde_json::to_vec(&response)
            .map_err(|e| e.to_string())?
            .len() as u64
            > LIMIT
        {
            return Err("hook output exceeds 1 MiB".into());
        }
        if serde_json::to_vec(&response["state"])
            .map_err(|e| e.to_string())?
            .len()
            > 65536
        {
            return Err("hook state exceeds 64 KiB".into());
        }
        Ok(hooks::Reply {
            response,
            stderr_tail: host.warnings.join("\n"),
        })
    })();
    result.map_err(|message| hooks::HookFailure {
        failure: failure("framework_hook_failed", message),
        stderr_tail: String::new(),
    })
}

pub fn dispatch_admitted(
    entry: &EntryPoint,
    hook: &str,
    request: &Value,
    context: &hooks::Context,
    timeout: Duration,
    admission: &mut dyn hooks::Admission,
) -> Result<hooks::Reply, hooks::HookFailure> {
    let started = Instant::now();
    if let Some(mode) = &entry.builtin
        && request["hook"] == hook
        && let Some(response) = native::static_reply(mode, request)
        && serde_json::to_vec(request).is_ok_and(|v| v.len() as u64 <= LIMIT)
        && serde_json::to_vec(&response).is_ok_and(|v| v.len() as u64 <= LIMIT)
        && !admission.cancelled()
        && started.elapsed() < timeout
    {
        return Ok(hooks::Reply {
            response,
            stderr_tail: String::new(),
        });
    }
    let invocation = invocation(
        entry,
        &context.airship_bin,
        context.python.as_deref(),
        &context.path,
    )
    .map_err(|failure| hooks::HookFailure {
        failure,
        stderr_tail: String::new(),
    })?;
    hooks::dispatch_admitted(
        invocation, entry, hook, request, context, timeout, admission,
    )
}

fn drain(streams: &mut [(PipeReader, Vec<u8>)], bounded: bool) -> native::Result<bool> {
    let mut progress = false;
    for (reader, bytes) in streams {
        let pending = rustix::io::ioctl_fionread(&*reader).map_err(|e| e.to_string())?;
        if pending == 0 {
            continue;
        }
        if bounded && bytes.len() as u64 + pending > LIMIT {
            return Err("framework subprocess output exceeds 1 MiB".into());
        }
        reader
            .take(pending)
            .read_to_end(bytes)
            .map_err(|e| e.to_string())?;
        progress = true;
    }
    Ok(progress)
}

struct ProcessHost {
    bin: PathBuf,
    directory: PathBuf,
    environment: BTreeMap<OsString, OsString>,
    deadline: Option<Instant>,
    bounded: bool,
    warnings: Vec<String>,
}
impl ProcessHost {
    fn command(
        &mut self,
        argv: &[String],
        cwd: Option<&Path>,
        limit: Option<Duration>,
    ) -> native::Result<Output> {
        let (out, stdout) = io::pipe().map_err(|e| e.to_string())?;
        let (err, stderr) = io::pipe().map_err(|e| e.to_string())?;
        let mut streams = [(out, Vec::new()), (err, Vec::new())];
        let code = self
            .supervise(
                argv,
                cwd,
                limit,
                (stdout.into(), stderr.into()),
                &mut streams,
            )?
            .ok_or(TIMED_OUT)?;
        let [(_, stdout), (_, stderr)] = streams;
        Ok(Output {
            code,
            stdout: String::from_utf8(stdout).map_err(|e| e.to_string())?,
            stderr: String::from_utf8(stderr).map_err(|e| e.to_string())?,
        })
    }
    fn supervise(
        &self,
        argv: &[String],
        cwd: Option<&Path>,
        limit: Option<Duration>,
        (stdout, stderr): (Stdio, Stdio),
        streams: &mut [(PipeReader, Vec<u8>)],
    ) -> native::Result<Option<i32>> {
        if argv.is_empty() {
            return Err("empty framework command".into());
        }
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err("framework deadline exceeded".into());
        }
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", r#""$@"; exit $?"#, "airship-helper"])
            .args(argv)
            .env_clear()
            .envs(&self.environment)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .process_group(0);
        command.current_dir(cwd.unwrap_or(&self.directory));
        let mut child = command.spawn().map_err(|e| e.to_string())?;
        let started = Instant::now();
        let deadline = match (self.deadline, limit.map(|limit| started + limit)) {
            (Some(hook), Some(command)) => Some(hook.min(command)),
            (hook, command) => hook.or(command),
        };
        let group = i32::try_from(child.id())
            .map(Pid::from_raw)
            .map_err(|e| e.to_string())?;
        let stop_group = |signal: Signal| {
            let _ = killpg(group, signal);
        };
        let mut last_activity = started;
        let completed = loop {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                break Ok(false);
            }
            match hooks::running(group) {
                Ok(true) => {}
                Ok(false) => break Ok(true),
                Err(error) => break Err(error.to_string()),
            }
            match drain(streams, self.bounded) {
                Ok(true) => {
                    last_activity = Instant::now();
                    continue;
                }
                Ok(false) => {}
                Err(error) => break Err(error),
            }
            std::thread::sleep(Duration::from_millis(
                if last_activity.elapsed() < Duration::from_secs(1) {
                    5
                } else {
                    100
                },
            ));
        };
        stop_group(Signal::SIGTERM);
        std::thread::sleep(Duration::from_millis(25));
        stop_group(Signal::SIGKILL);
        let status = child.wait().map_err(|e| e.to_string())?;
        if !completed? {
            return Ok(None);
        }
        drain(streams, self.bounded)?;
        status
            .code()
            .map(Some)
            .ok_or_else(|| "framework subprocess ended without a status".into())
    }
}
impl Host for ProcessHost {
    fn run(&mut self, argv: &[String], cwd: Option<&Path>) -> native::Result<Output> {
        let limit = if argv.first().is_some_and(|program| program == "gh") {
            Duration::from_secs(60)
        } else {
            Duration::from_secs(900)
        };
        self.command(argv, cwd, Some(limit))
    }
    fn turn(&mut self, argv: &[String], cwd: Option<&Path>) -> native::Result<Output> {
        self.command(argv, cwd, None)
    }
    fn rehydrate(
        &mut self,
        argv: &[String],
        cwd: Option<&Path>,
        limit: Duration,
    ) -> native::Result<Output> {
        self.command(argv, cwd, Some(limit + crate::client::RESTART_WAIT))
    }
    fn gate(
        &mut self,
        argv: &[String],
        cwd: Option<&Path>,
        log: &Path,
        limit: Duration,
    ) -> native::Result<Option<i32>> {
        let _ = fs::remove_file(log);
        let output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(log)
            .map_err(|e| e.to_string())?;
        let shared = output.try_clone().map_err(|e| e.to_string())?;
        self.supervise(
            argv,
            cwd,
            Some(limit),
            (output.into(), shared.into()),
            &mut [],
        )
    }
    fn airship_bin(&self) -> &Path {
        &self.bin
    }
    fn framework_dir(&self) -> &Path {
        &self.directory
    }
    fn warning(&mut self, message: &str) {
        self.warnings.push(message.to_owned());
    }
}

fn managed_lane(spec: &Value, unit_dir: &Path, cwd: &Path) -> bool {
    let Some(name) = spec["unit"]
        .as_str()
        .filter(|name| airship_engine::units::valid_name(name))
    else {
        return false;
    };
    let Some(home) = unit_dir.parent().and_then(Path::parent) else {
        return false;
    };
    let Some(repo) = cwd
        .parent()
        .and_then(Path::file_name)
        .and_then(OsStr::to_str)
    else {
        return false;
    };
    airship_engine::units::valid_name(repo)
        && unit_dir == home.join("units").join(name)
        && cwd
            == airship_engine::paths::Paths::worktrees_in(home)
                .join(repo)
                .join(name)
        && spec["cwd"].as_str().map(Path::new) == Some(cwd)
        && spec["worktree"]["path"].as_str().map(Path::new) == Some(cwd)
}

pub fn execute(args: &[String], input: &mut impl Read) -> Result<Output, Failure> {
    entry(args, input).map_err(|message| failure("framework_hook_failed", message))
}
fn entry(args: &[String], input: &mut impl Read) -> native::Result<Output> {
    let mode = args.first().ok_or("missing framework builtin")?;
    if !airship_framework_default::NATIVE_MODES.contains(&mode.as_str()) {
        return Err(format!("unknown framework builtin: {mode}"));
    }
    let bin = std::env::var_os("AIRSHIP_BIN")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .ok_or("missing executable path")?;
    let mut host = ProcessHost {
        bin,
        directory: std::env::current_dir().map_err(|e| e.to_string())?,
        environment: std::env::vars_os().collect(),
        deadline: None,
        bounded: !native::is_runner(mode),
        warnings: vec![],
    };
    if native::is_runner(mode) && args.get(1).is_none_or(|arg| arg != "describe") {
        let dir =
            PathBuf::from(std::env::var_os("AIRSHIP_UNIT_DIR").ok_or("missing AIRSHIP_UNIT_DIR")?);
        let path = std::env::var_os("AIRSHIP_SPEC").ok_or("missing AIRSHIP_SPEC")?;
        let mut spec: Value = serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        if !spec.is_object() {
            return Err("runner spec must be a JSON object".into());
        }
        if let Some(mode) = std::env::var_os("AIRSHIP_MODE").filter(|s| !s.is_empty()) {
            spec["mode"] = Value::String(mode.to_string_lossy().into());
        }
        let unit = std::env::var("AIRSHIP_UNIT_ID").map_err(|_| "missing runner identity")?;
        spec["unit_id"] = Value::String(unit.clone());
        spec["resume"] = Value::Bool(std::env::var("AIRSHIP_RESUME").as_deref() == Ok("1"));
        spec["launch_id"] =
            Value::String(std::env::var("AIRSHIP_LAUNCH").map_err(|_| "missing runner launch")?);
        let managed = managed_lane(&spec, &dir, &host.directory);
        let result = native::runner(mode, spec, &dir, &mut host)?;
        if managed && let Err(error) = cleanup::clean_lane_target(&mut host) {
            host.warning(&format!("Could not clean lane target: {error}"));
        }
        let finish = [
            host.bin.display().to_string(),
            "_finish".into(),
            unit,
            "--json".into(),
        ];
        let receipt = host.command(
            &finish,
            Some(&dir),
            Some(crate::client::RESTART_WAIT + Duration::from_secs(60)),
        )?;
        if receipt.code != 0 {
            return Err("could not record runner completion with airship _finish".into());
        }
        let summary = result["summary"].as_str().unwrap_or("");
        let stderr = if host.warnings.is_empty() {
            String::new()
        } else {
            format!("{}\n", host.warnings.join("\n"))
        };
        return Ok(Output {
            code: match result["status"].as_str() {
                Some("done") => 0,
                Some("blocked") => 2,
                _ => 1,
            },
            stdout: format!("{summary}\n"),
            stderr,
        });
    }
    let mut bytes = vec![];
    input
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > LIMIT {
        return Err("hook request exceeds 1 MiB".into());
    }
    let request: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let response = native::hook(mode, &request, &mut host)?;
    let bytes = serde_json::to_vec(&response).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > LIMIT {
        return Err("hook output exceeds 1 MiB".into());
    }
    if serde_json::to_vec(&response["state"])
        .map_err(|e| e.to_string())?
        .len()
        > 65536
    {
        return Err("hook state exceeds 64 KiB".into());
    }
    Ok(Output {
        code: if response["ok"] == true { 0 } else { 1 },
        stdout: format!("{response}\n"),
        stderr: String::new(),
    })
}

fn failure(code: &str, message: impl Into<String>) -> Failure {
    Failure {
        code: code.into(),
        message: message.into(),
        hint: String::new(),
    }
}

#[cfg(test)]
struct Capture(PathBuf);
#[cfg(test)]
impl Capture {
    fn new() -> Result<Self, String> {
        use std::os::unix::fs::DirBuilderExt;
        let name = airship_engine::units::new_launch_id().map_err(|e| e.to_string())?;
        let path = std::env::temp_dir().join(name);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| e.to_string())?;
        Ok(Self(path))
    }
}
#[cfg(test)]
impl Drop for Capture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_returns_the_exit_and_notices_a_lost_helper() -> Result<(), String> {
        let mut host = ProcessHost {
            bin: PathBuf::from("/fixture/airship"),
            directory: std::env::temp_dir(),
            environment: BTreeMap::new(),
            deadline: Some(Instant::now() + Duration::from_secs(10)),
            bounded: false,
            warnings: vec![],
        };
        let argv = |script: &str| ["/bin/sh", "-c", script].map(String::from);
        let large =
            argv("/bin/dd if=/dev/zero bs=65536 count=17 >&2 2>/dev/null; printf done; exit 3");
        let output = host.turn(&large, None)?;
        assert_eq!((output.code, output.stdout.as_str()), (3, "done"));
        assert_eq!(output.stderr.len(), 17 * 65536);
        host.bounded = true;
        assert_eq!(
            host.turn(&large, None).err().as_deref(),
            Some("framework subprocess output exceeds 1 MiB")
        );
        let lost = host.turn(&argv("kill -KILL $PPID"), None);
        assert_eq!(
            lost.err().as_deref(),
            Some("framework subprocess ended without a status")
        );
        Ok(())
    }

    #[test]
    fn gate_keeps_output_in_order_and_reports_its_timeout() -> Result<(), String> {
        let capture = Capture::new()?;
        let log = capture.0.join("gate.log");
        let mut host = ProcessHost {
            bin: PathBuf::from("/fixture/airship"),
            directory: std::env::temp_dir(),
            environment: BTreeMap::new(),
            deadline: None,
            bounded: false,
            warnings: vec![],
        };
        let argv = |script: &str| ["/bin/sh", "-c", script].map(String::from);
        let script = argv("echo compiling >&2; echo failing; echo finished >&2; exit 3");
        let code = host.gate(&script, None, &log, Duration::from_secs(30))?;
        assert_eq!(code, Some(3));
        let text = || fs::read_to_string(&log).map_err(|e| e.to_string());
        assert_eq!(text()?, "compiling\nfailing\nfinished\n");
        let script = argv("echo started; exec /bin/sleep 30");
        let code = host.gate(&script, None, &log, Duration::from_secs(5))?;
        assert_eq!(code, None);
        assert_eq!(text()?, "started\n");
        Ok(())
    }

    #[test]
    fn gate_uses_the_named_toolchain_when_an_older_cargo_is_first() -> Result<(), String> {
        let capture = Capture::new()?;
        let root = &capture.0;
        let write = |path: &str, body: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().ok_or("parent")?).map_err(|e| e.to_string())?;
            fs::write(&path, body).map_err(|e| e.to_string())?;
            fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o700))
                .map_err(|e| e.to_string())
        };
        let tool = |version: &str, test: &str| {
            format!("#!/bin/sh\ncase $1 in --version) echo tool {version};; *) {test};; esac\n")
        };
        let refused = tool(
            "1.98.1",
            "echo 'error: rustc 1.98.1 is not supported'; echo 'fixture requires rustc 1.99.1'; exit 1",
        );
        for name in ["cargo", "rustc"] {
            write(&format!("old/{name}"), &refused)?;
            write(&format!("named/{name}"), &tool("1.99.1", "rustc --version"))?;
        }
        write("old/git", "#!/bin/sh\necho fixture\n")?;
        write("airship", "#!/bin/sh\n")?;
        write(
            "work/rust-toolchain.toml",
            "[toolchain]\nchannel = \"1.99.1\"\n",
        )?;
        let named = root.join("named/cargo");
        let found = format!(
            "test \"$*\" = 'which --toolchain=1.99.1 cargo' && echo '{}'",
            named.display()
        );
        let reset = format!("PATH='{}':$PATH cargo test", root.join("old").display());
        for (index, (command, rustup, failure, tail)) in [
            ("cargo test", found.clone(), Value::Null, "tool 1.99.1"),
            (
                reset.as_str(),
                found,
                "toolchain".into(),
                "fixture requires rustc 1.99.1",
            ),
            (
                "cargo test",
                "exit 1".into(),
                "toolchain".into(),
                "fixture requires rustc 1.99.1",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            write("old/rustup", &format!("#!/bin/sh\n{rustup}\n"))?;
            let unit = root.join(format!("unit-{index}"));
            fs::create_dir(&unit).map_err(|e| e.to_string())?;
            let path = format!("{}:/usr/bin:/bin", root.join("old").display());
            let mut host = ProcessHost {
                bin: root.join("airship"),
                directory: root.join("work"),
                environment: [("PATH".into(), path.into())].into(),
                deadline: None,
                bounded: false,
                warnings: vec![],
            };
            let spec = serde_json::json!({"unit":"gate","unit_id":"u-gate","launch_id":"one","base":"main",
                "cwd":root.join("work"),"settings":{"gate.command":command}});
            let result = native::runner("default.gate", spec, &unit, &mut host)?;
            assert_eq!(result["data"]["failure"], failure, "{result}");
            let last = result["data"]["tail"]
                .as_array()
                .and_then(|tail| tail.last());
            assert_eq!(last, Some(&tail.into()), "{result}");
        }
        Ok(())
    }
}
