use airship_engine::framework::{EntryPoint, Failure, hooks};
use airship_framework_default::native::{self, Host, Output};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::{
    fs::{DirBuilderExt, OpenOptionsExt},
    process::CommandExt,
};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const LIMIT: u64 = 1024 * 1024;
static WORKERS: AtomicUsize = AtomicUsize::new(0);
static NEXT: AtomicU64 = AtomicU64::new(0);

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

struct Capture(PathBuf);
impl Capture {
    fn new() -> Result<Self, String> {
        let parent = std::env::temp_dir();
        for _ in 0..100 {
            let root = parent.join(format!(
                "airship-framework-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::DirBuilder::new().mode(0o700).create(&root) {
                Ok(()) => return Ok(Self(root)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("cannot allocate framework capture directory".into())
    }
    fn file(&self, name: &str) -> Result<File, String> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.0.join(name))
            .map_err(|e| e.to_string())
    }
    fn read(&self, name: &str, bounded: bool) -> Result<String, String> {
        let mut bytes = vec![];
        let file = File::open(self.0.join(name)).map_err(|e| e.to_string())?;
        file.take(if bounded { LIMIT + 1 } else { u64::MAX })
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bounded && bytes.len() as u64 > LIMIT {
            return Err("framework subprocess output exceeds 1 MiB".into());
        }
        String::from_utf8(bytes).map_err(|e| e.to_string())
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
struct ProcessHost {
    bin: PathBuf,
    directory: PathBuf,
    environment: BTreeMap<OsString, OsString>,
    deadline: Option<Instant>,
    bounded: bool,
    warnings: Vec<String>,
}
impl Host for ProcessHost {
    fn run(&mut self, argv: &[String], cwd: Option<&Path>) -> native::Result<Output> {
        let program = argv.first().ok_or("empty framework command")?;
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err("framework deadline exceeded".into());
        }
        let capture = Capture::new()?;
        let status_file = capture.0.join("status");
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "status=$1; shift; \"$@\" </dev/null; code=$?; printf '%s' \"$code\" > \"$status\"; read -r release", "airship-helper"])
            .arg(&status_file)
            .args(argv)
            .env_clear()
            .envs(&self.environment)
            .stdin(Stdio::piped())
            .stdout(capture.file("stdout")?)
            .stderr(capture.file("stderr")?)
            .process_group(0);
        command.current_dir(cwd.unwrap_or(&self.directory));
        let mut child = command.spawn().map_err(|e| e.to_string())?;
        let command_deadline =
            Instant::now() + Duration::from_secs(if program == "gh" { 60 } else { 900 });
        let deadline = self
            .deadline
            .map_or(command_deadline, |deadline| deadline.min(command_deadline));
        let group = i32::try_from(child.id())
            .map(Pid::from_raw)
            .map_err(|e| e.to_string())?;
        let stop_group = |signal: Signal| {
            let _ = killpg(group, signal);
        };
        let outcome = loop {
            let oversized = ["stdout", "stderr"]
                .iter()
                .any(|name| fs::metadata(capture.0.join(name)).is_ok_and(|m| m.len() > LIMIT));
            if self.bounded && oversized || Instant::now() >= deadline {
                break Err(if self.bounded && oversized {
                    "framework subprocess output exceeds 1 MiB"
                } else {
                    "framework subprocess timed out"
                }
                .to_owned());
            }
            if let Ok(code) = fs::read_to_string(&status_file)
                && let Ok(code) = code.parse::<i32>()
            {
                break Ok(code);
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        stop_group(Signal::SIGTERM);
        std::thread::sleep(Duration::from_millis(25));
        stop_group(Signal::SIGKILL);
        let _ = child.wait();
        let code = outcome?;
        Ok(Output {
            code,
            stdout: capture.read("stdout", self.bounded)?,
            stderr: capture.read("stderr", self.bounded)?,
        })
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
        let result = native::runner(mode, spec, &dir, &mut host)?;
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
