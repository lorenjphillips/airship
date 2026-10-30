use airship_engine::framework::{EntryPoint, Failure, hooks};
use airship_framework_default::native::{self, Host, Output};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::{
    fs::{DirBuilderExt, OpenOptionsExt},
    process::{CommandExt, ExitStatusExt},
};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const LIMIT: u64 = 1024 * 1024;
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
            deadline: Some(Instant::now() + timeout),
            bounded: true,
            warnings: vec![],
        };
        let response = native::hook(mode, request, &mut host)?;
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
        let mut command = Command::new(program);
        command
            .args(&argv[1..])
            .env_clear()
            .envs(&self.environment)
            .stdin(Stdio::null())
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
        let child_id = child.id();
        let stop_group = |signal: &str| {
            let _ = Command::new("/bin/kill")
                .args([signal, "--", &format!("-{child_id}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        };
        loop {
            let oversized = ["stdout", "stderr"]
                .iter()
                .any(|name| fs::metadata(capture.0.join(name)).is_ok_and(|m| m.len() > LIMIT));
            if self.bounded && oversized || Instant::now() >= deadline {
                stop_group("-TERM");
                stop_group("-KILL");
                let _ = child.kill();
                let _ = child.wait();
                return Err(if self.bounded && oversized {
                    "framework subprocess output exceeds 1 MiB"
                } else {
                    "framework subprocess timed out"
                }
                .into());
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    return Ok(Output {
                        code: status
                            .code()
                            .or_else(|| status.signal().map(|signal| -signal))
                            .unwrap_or(1),
                        stdout: capture.read("stdout", self.bounded)?,
                        stderr: capture.read("stderr", self.bounded)?,
                    });
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(error) => {
                    stop_group("-KILL");
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error.to_string());
                }
            }
        }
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

pub fn main(args: &[String]) -> ExitCode {
    let result = entry(args);
    match result {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            let response = serde_json::json!({"api":1,"ok":false,"error":{"code":"framework_hook_failed","message":message}});
            let _ = writeln!(std::io::stdout().lock(), "{response}");
            ExitCode::FAILURE
        }
    }
}
fn entry(args: &[String]) -> native::Result<u8> {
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
        writeln!(
            std::io::stdout().lock(),
            "{}",
            result["summary"].as_str().unwrap_or("")
        )
        .map_err(|e| e.to_string())?;
        for warning in host.warnings {
            let _ = writeln!(std::io::stderr().lock(), "{warning}");
        }
        return Ok(match result["status"].as_str() {
            Some("done") => 0,
            Some("blocked") => 2,
            _ => 1,
        });
    }
    let mut input = vec![];
    std::io::stdin()
        .lock()
        .take(LIMIT + 1)
        .read_to_end(&mut input)
        .map_err(|e| e.to_string())?;
    if input.len() as u64 > LIMIT {
        return Err("hook request exceeds 1 MiB".into());
    }
    let request: Value = serde_json::from_slice(&input).map_err(|e| e.to_string())?;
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
    writeln!(std::io::stdout().lock(), "{response}").map_err(|e| e.to_string())?;
    Ok(if response["ok"] == true { 0 } else { 1 })
}

fn failure(code: &str, message: impl Into<String>) -> Failure {
    Failure {
        code: code.into(),
        message: message.into(),
        hint: String::new(),
    }
}
