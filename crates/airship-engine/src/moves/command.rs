use std::{
    ffi::OsString,
    io::{self, Read},
    path::Path,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

pub(crate) fn run(
    program: &Path,
    arguments: &[OsString],
    cwd: Option<&Path>,
    timeout: Duration,
    limit: usize,
) -> io::Result<Output> {
    run_env(
        program,
        arguments,
        cwd,
        timeout,
        limit,
        &std::collections::BTreeMap::new(),
    )
}

pub(crate) fn run_env(
    program: &Path,
    arguments: &[OsString],
    cwd: Option<&Path>,
    timeout: Duration,
    limit: usize,
    environment: &std::collections::BTreeMap<String, String>,
) -> io::Result<Output> {
    let until = Instant::now() + timeout;
    let going = || Instant::now() < until;
    run_while(program, arguments, cwd, &going, limit, environment)
}

pub(crate) fn run_while(
    program: &Path,
    arguments: &[OsString],
    cwd: Option<&Path>,
    going: &dyn Fn() -> bool,
    limit: usize,
    environment: &std::collections::BTreeMap<String, String>,
) -> io::Result<Output> {
    #[cfg(test)]
    let git = (program == Path::new("/usr/bin/git"))
        .then(|| std::env::var_os("AIRSHIP_TEST_GIT"))
        .flatten();
    #[cfg(test)]
    let program = git.as_deref().map(Path::new).unwrap_or(program);
    let mut command = Command::new(program);
    command
        .args(arguments)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin")
        .env("LANG", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for key in ["HOME", "USER", "LOGNAME", "TMPDIR"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command.envs(environment);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    if let Some(value) = std::env::var_os("AIRSHIP_TEST_NO_SERVICES") {
        command.env("AIRSHIP_TEST_NO_SERVICES", value);
    }
    use std::os::unix::process::CommandExt;
    command.process_group(0);
    let mut child = command.spawn()?;
    let result = (|| {
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing stdout"))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("missing stderr"))?;
        use nix::fcntl::{FcntlArg, OFlag, fcntl};
        for stream in [
            &stdout as &dyn std::os::fd::AsFd,
            &stderr as &dyn std::os::fd::AsFd,
        ] {
            let flags = fcntl(stream, FcntlArg::F_GETFL).map_err(io::Error::other)?;
            fcntl(
                stream,
                FcntlArg::F_SETFL(OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK),
            )
            .map_err(io::Error::other)?;
        }
        let mut output = Vec::new();
        let mut errors = Vec::new();
        loop {
            let status = child.try_wait()?;
            let mut buffer = [0; 8192];
            for (stream, bytes) in [
                (&mut stdout as &mut dyn Read, &mut output),
                (&mut stderr as &mut dyn Read, &mut errors),
            ] {
                loop {
                    match stream.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => {
                            if bytes.len().saturating_add(count) > limit {
                                return Err(io::Error::other("move helper output bound reached"));
                            }
                            bytes.extend_from_slice(&buffer[..count]);
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                        Err(error) => return Err(error),
                    }
                }
            }
            if let Some(status) = status {
                return Ok(Output {
                    status,
                    stdout: output,
                    stderr: errors,
                });
            }
            if !going() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "move helper deadline reached",
                ));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    })();
    if result.is_err() {
        if matches!(child.try_wait(), Ok(None))
            && let Ok(pid) = i32::try_from(child.id())
        {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}
