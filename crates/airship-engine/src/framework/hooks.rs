use super::{EntryPoint, Failure, Result};
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::sys::signal::{Signal, killpg};
#[cfg(target_os = "linux")]
use nix::sys::wait::{Id, WaitPidFlag, WaitStatus, waitid};
use nix::unistd::Pid;
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::os::unix::{fs::PermissionsExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const OUTPUT_LIMIT: usize = 1024 * 1024;
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
struct Slot;
impl Slot {
    fn acquire(deadline: Instant) -> Result<Self> {
        if Instant::now() >= deadline {
            return Err(failed("framework hook timed out"));
        }
        ACTIVE
            .try_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                (active < 4).then_some(active + 1)
            })
            .map_err(|_| failed("hook execution capacity exhausted"))?;
        Ok(Self)
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::Release);
    }
}
fn failed(message: impl Into<String>) -> Failure {
    Failure::new("framework_hook_failed", message)
}
fn executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}
fn interpreter_missing() -> Failure {
    Failure { code: "hook_interpreter_missing".into(), message: "framework Python interpreter is missing or invalid".into(), hint: "Configure frameworks.python with an absolute executable interpreter path, install python3 on PATH, or use an executable entrypoint".into() }
}
#[derive(Debug)]
pub struct Invocation {
    pub program: PathBuf,
    pub arguments: Vec<OsString>,
}
pub fn invocation(entry: &EntryPoint, python: Option<&Path>, path: &OsStr) -> Result<Invocation> {
    if entry.builtin.is_some() {
        return Err(failed(
            "native framework entrypoints require the CLI adapter",
        ));
    }
    if executable(&entry.path) {
        return Ok(Invocation {
            program: entry.path.clone(),
            arguments: Vec::new(),
        });
    }
    if !entry.path.is_file() || entry.path.extension() != Some(OsStr::new("py")) {
        return Err(failed("framework entrypoint is not executable"));
    }
    let interpreter = if let Some(python) = python {
        if !python.is_absolute() || !executable(python) {
            return Err(interpreter_missing());
        }
        python.to_owned()
    } else {
        std::env::split_paths(path)
            .map(|directory| {
                if directory.is_absolute() {
                    directory.join("python3")
                } else {
                    entry.directory.join(directory).join("python3")
                }
            })
            .find(|path| executable(path))
            .ok_or_else(interpreter_missing)?
    };
    Ok(Invocation {
        program: interpreter,
        arguments: vec![entry.path.as_os_str().into()],
    })
}
pub struct Context {
    pub home: PathBuf,
    pub airship_bin: PathBuf,
    pub host: String,
    pub path: OsString,
    pub python: Option<PathBuf>,
    pub environment: BTreeMap<OsString, OsString>,
}
#[derive(Clone, Debug)]
pub struct Reply {
    pub response: Value,
    pub stderr_tail: String,
}
#[derive(Clone, Debug)]
pub struct HookFailure {
    pub failure: Failure,
    pub stderr_tail: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Isolation {
    RefuseRole,
    Busy,
    SkipTick,
    KeepStaleCache,
    LeavablePreflight,
    WarnRehydrate,
}
pub fn isolation(hook: &str) -> Result<Isolation> {
    match hook {
        "role.resolve" => Ok(Isolation::RefuseRole),
        "refresh.busy" => Ok(Isolation::Busy),
        "tick.check" => Ok(Isolation::SkipTick),
        "status.collect" => Ok(Isolation::KeepStaleCache),
        "move.preflight" => Ok(Isolation::LeavablePreflight),
        "move.rehydrate" => Ok(Isolation::WarnRehydrate),
        _ => Err(failed("unknown hook failure policy")),
    }
}
fn capture(
    mut reader: impl Read,
    overflow: &AtomicBool,
    stop: &AtomicBool,
    tail: bool,
    deadline: Instant,
) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        if Instant::now() >= deadline {
            return Ok(bytes);
        }
        let count = match reader.read(&mut buffer) {
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if stop.load(Ordering::Acquire) {
                    return Ok(bytes);
                }
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            Err(error) => return Err(error),
        };
        if count == 0 {
            return Ok(bytes);
        }
        if stop.load(Ordering::Acquire) && bytes.len() >= OUTPUT_LIMIT {
            return Ok(bytes);
        }
        if bytes.len() + count > OUTPUT_LIMIT {
            overflow.store(true, Ordering::Release);
            if tail {
                let remove = (bytes.len() + count)
                    .saturating_sub(OUTPUT_LIMIT)
                    .min(bytes.len());
                bytes.drain(..remove);
            }
        }
        let available = OUTPUT_LIMIT.saturating_sub(bytes.len());
        bytes.extend_from_slice(&buffer[..count.min(available)]);
    }
}
pub fn dispatch(
    entry: &EntryPoint,
    hook: &str,
    request: &Value,
    context: &Context,
    timeout: Duration,
) -> std::result::Result<Reply, HookFailure> {
    let mut stderr_tail = String::new();
    let result = run(entry, hook, request, context, timeout, &mut stderr_tail);
    result
        .map(|response| Reply {
            response,
            stderr_tail: stderr_tail.clone(),
        })
        .map_err(|failure| HookFailure {
            failure,
            stderr_tail,
        })
}
pub trait Admission {
    fn register(&mut self, pid: u32) -> Result<()>;
    fn cancelled(&self) -> bool {
        false
    }
}

pub fn dispatch_admitted(
    invocation: Invocation,
    entry: &EntryPoint,
    hook: &str,
    request: &Value,
    context: &Context,
    timeout: Duration,
    admission: &mut dyn Admission,
) -> std::result::Result<Reply, HookFailure> {
    let mut stderr_tail = String::new();
    run_process(
        invocation,
        Run {
            entry,
            hook,
            request,
            context,
            timeout,
        },
        &mut stderr_tail,
        Some(admission),
    )
    .map(|response| Reply {
        response,
        stderr_tail: stderr_tail.clone(),
    })
    .map_err(|failure| HookFailure {
        failure,
        stderr_tail,
    })
}

fn run(
    entry: &EntryPoint,
    hook: &str,
    request: &Value,
    context: &Context,
    timeout: Duration,
    stderr_tail: &mut String,
) -> Result<Value> {
    let invocation = invocation(entry, context.python.as_deref(), &context.path)?;
    dispatch_command(
        invocation,
        entry,
        hook,
        request,
        context,
        timeout,
        stderr_tail,
    )
}

pub fn dispatch_command(
    invocation: Invocation,
    entry: &EntryPoint,
    hook: &str,
    request: &Value,
    context: &Context,
    timeout: Duration,
    stderr_tail: &mut String,
) -> Result<Value> {
    run_process(
        invocation,
        Run {
            entry,
            hook,
            request,
            context,
            timeout,
        },
        stderr_tail,
        None,
    )
}

struct Run<'a> {
    entry: &'a EntryPoint,
    hook: &'a str,
    request: &'a Value,
    context: &'a Context,
    timeout: Duration,
}

fn run_process(
    invocation: Invocation,
    run: Run<'_>,
    stderr_tail: &mut String,
    mut admission: Option<&mut dyn Admission>,
) -> Result<Value> {
    let Run {
        entry,
        hook,
        request,
        context,
        timeout,
    } = run;
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| failed("hook deadline outside native range"))?;
    let _slot = Slot::acquire(deadline)?;
    let input = serde_json::to_vec(request).map_err(|e| failed(e.to_string()))?;
    if input.len() > OUTPUT_LIMIT {
        return Err(failed("hook request exceeds 1 MiB"));
    }
    let cwd = if request["dry_run"] == true {
        &context.home
    } else if hook == "move.rehydrate" {
        request["input"]["root"]
            .as_str()
            .map(Path::new)
            .filter(|root| root.is_absolute())
            .ok_or_else(|| failed("move.rehydrate requires an absolute workspace root"))?
    } else if entry.builtin.is_some() && !entry.directory.is_dir() {
        &context.home
    } else {
        &entry.directory
    };
    let admitted = admission.is_some();
    let mut command = if admitted {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "printf 'airship-hook-ready\\n'; IFS= read -r release || exit 125; [ \"$release\" = release ] || exit 125; exec \"$@\"",
            "airship-hook",
        ]);
        command.arg(&invocation.program);
        command
    } else {
        Command::new(&invocation.program)
    };
    command
        .args(invocation.arguments)
        .arg(hook)
        .current_dir(cwd)
        .env_clear()
        .envs(&context.environment)
        .env_remove("AIRSHIP_UNIT")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .env("AIRSHIP_API", "1")
        .env("AIRSHIP_HOME", &context.home)
        .env("AIRSHIP_BIN", &context.airship_bin)
        .env("AIRSHIP_HOST", &context.host)
        .env("AIRSHIP_FRAMEWORK_DIR", &entry.directory)
        .env("AIRSHIP_FRAMEWORK", &entry.framework)
        .env("AIRSHIP_HOOK", hook)
        .env("PATH", &context.path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref() == Some(OsStr::new("1")) {
        command.env("AIRSHIP_TEST_NO_SERVICES", "1");
    }
    if Instant::now() >= deadline {
        return Err(failed("framework hook timed out"));
    }
    let mut child = command.spawn().map_err(|e| failed(e.to_string()))?;
    let pid = Pid::from_raw(
        i32::try_from(child.id()).map_err(|_| failed("hook PID outside native range"))?,
    );
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| failed("hook stdin unavailable"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| failed("hook stdout unavailable"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| failed("hook stderr unavailable"))?;
    for pipe in [&stdin as &dyn std::os::fd::AsFd, &stdout, &stderr] {
        if let Err(error) = fcntl(pipe.as_fd(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK)) {
            let _ = killpg(pid, Signal::SIGKILL);
            let _ = child.wait();
            return Err(failed(error.to_string()));
        }
    }
    if admitted {
        let registration = (|| {
            let expected = b"airship-hook-ready\n";
            let mut ready = Vec::new();
            while ready.len() < expected.len() {
                if Instant::now() >= deadline
                    || admission
                        .as_ref()
                        .is_some_and(|admission| admission.cancelled())
                {
                    return Err(failed("helper readiness timed out or cancelled"));
                }
                let mut byte = [0];
                match stdout.read(&mut byte) {
                    Ok(0) => return Err(failed("helper exited before readiness")),
                    Ok(_) => ready.push(byte[0]),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2))
                    }
                    Err(error) => return Err(failed(error.to_string())),
                }
            }
            if ready != expected {
                return Err(failed("invalid helper readiness"));
            }
            if let Some(admission) = admission.as_mut() {
                admission.register(child.id())?;
            }
            Ok(())
        })();
        if let Err(error) = registration {
            let _ = killpg(pid, Signal::SIGKILL);
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    }
    if Instant::now() >= deadline
        || admission
            .as_ref()
            .is_some_and(|admission| admission.cancelled())
    {
        let _ = killpg(pid, Signal::SIGKILL);
        let _ = child.kill();
        let _ = child.wait();
        return Err(failed("framework hook cancelled before release"));
    }
    if admitted && let Err(error) = stdin.write_all(b"release\n") {
        let _ = killpg(pid, Signal::SIGKILL);
        let _ = child.kill();
        let _ = child.wait();
        return Err(failed(error.to_string()));
    }
    let overflow = AtomicBool::new(false);
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let stop_ref = &stop;
        let writer = scope.spawn(move || {
            let mut stdin = stdin;
            let mut remaining = input.as_slice();
            while !remaining.is_empty() {
                if Instant::now() >= deadline || stop_ref.load(Ordering::Acquire) {
                    return Err(std::io::Error::from(std::io::ErrorKind::TimedOut));
                }
                match stdin.write(remaining) {
                    Ok(0) => return Err(std::io::Error::from(std::io::ErrorKind::WriteZero)),
                    Ok(count) => remaining = &remaining[count..],
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && !stop_ref.load(Ordering::Acquire) =>
                    {
                        std::thread::sleep(Duration::from_millis(2))
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => return Ok(()),
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        });
        let output = scope.spawn(|| capture(stdout, &overflow, &stop, false, deadline));
        let errors = scope.spawn(|| capture(stderr, &overflow, &stop, true, deadline));
        let mut failure = None;
        loop {
            if admission
                .as_ref()
                .is_some_and(|admission| admission.cancelled())
            {
                failure = Some(failed("framework hook cancelled"));
                break;
            }
            if Instant::now() >= deadline {
                failure = Some(failed("framework hook timed out"));
                break;
            }
            match running(pid) {
                Ok(true) => {}
                Ok(false) => break,
                Err(error) => {
                    failure = Some(failed(error.to_string()));
                    break;
                }
            }
            if overflow.load(Ordering::Acquire) {
                failure = Some(failed("hook output exceeds 1 MiB"));
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = killpg(pid, Signal::SIGTERM);
        std::thread::sleep(Duration::from_millis(25));
        let _ = killpg(pid, Signal::SIGKILL);
        let _ = child.kill();
        let status = child.wait();
        stop.store(true, Ordering::Release);
        let status = status.map_err(|e| failed(e.to_string()))?;
        let input_result = writer
            .join()
            .map_err(|_| failed("hook input worker failed"))?;
        let output = output
            .join()
            .map_err(|_| failed("hook output worker failed"))?
            .map_err(|e| failed(e.to_string()))?;
        let errors = errors
            .join()
            .map_err(|_| failed("hook stderr worker failed"))?
            .map_err(|e| failed(e.to_string()))?;
        *stderr_tail = String::from_utf8_lossy(&errors)
            .lines()
            .rev()
            .take(20)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(failure) = failure {
            return Err(failure);
        }
        if overflow.load(Ordering::Acquire) {
            return Err(failed("hook output exceeds 1 MiB"));
        }
        if !status.success() {
            return Err(failed(format!("framework hook exited {status}")));
        }
        input_result.map_err(|e| failed(e.to_string()))?;
        let response: Value = serde_json::from_slice(&output).map_err(|e| failed(e.to_string()))?;
        if !response.is_object() || response["api"] != 1 || response["ok"] != true {
            let mut failure = failed(
                response["error"]["message"]
                    .as_str()
                    .unwrap_or("hook did not return API 1 ok:true"),
            );
            if let Some(hint) = response["error"]["hint"].as_str() {
                failure.hint = hint.into();
            }
            return Err(failure);
        }
        if response
            .get("state")
            .map(|state| state.to_string().len())
            .unwrap_or(0)
            > 64 * 1024
        {
            return Err(failed("hook state exceeds 64 KiB"));
        }
        Ok(response)
    })
}

#[cfg(target_os = "linux")]
pub fn running(pid: Pid) -> std::io::Result<bool> {
    waitid(
        Id::Pid(pid),
        WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT,
    )
    .map(|status| status == WaitStatus::StillAlive)
    .map_err(std::io::Error::from)
}
#[cfg(target_os = "macos")]
pub fn running(pid: Pid) -> std::io::Result<bool> {
    psutil::process::os::macos::kinfo_process(pid.as_raw() as u32)
        .map(|info| info.kp_proc.p_stat != 5)
        .map_err(std::io::Error::other)
}
