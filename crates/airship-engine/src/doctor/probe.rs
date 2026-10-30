use nix::fcntl::{FcntlArg, OFlag, fcntl};
use std::{
    io::{self, Read},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub struct Output {
    pub success: bool,
    pub stdout: Vec<u8>,
}

pub trait Runner: Send + Sync {
    fn run(&self, executable: &str, arguments: &[String], timeout: Duration) -> io::Result<Output>;
}

pub struct NativeRunner;

impl Runner for NativeRunner {
    fn run(&self, executable: &str, arguments: &[String], timeout: Duration) -> io::Result<Output> {
        if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1") {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "native diagnostic probes require an injected runner in tests",
            ));
        }
        let mut child = Command::new(executable)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let result = (|| {
            let mut pipe = child
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("diagnostic output unavailable"))?;
            let flags = fcntl(&pipe, FcntlArg::F_GETFL).map_err(io::Error::other)?;
            fcntl(
                &pipe,
                FcntlArg::F_SETFL(OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK),
            )
            .map_err(io::Error::other)?;
            let deadline = Instant::now() + timeout;
            let mut stdout = Vec::new();
            loop {
                let mut bytes = [0; 4096];
                loop {
                    match pipe.read(&mut bytes) {
                        Ok(0) => break,
                        Ok(size) => {
                            stdout.extend_from_slice(&bytes[..size]);
                            if stdout.len() > 65536 {
                                return Err(io::Error::other("diagnostic output exceeds limit"));
                            }
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(error) => return Err(error),
                    }
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "diagnostic probe deadline",
                        ));
                    }
                }
                if let Some(status) = child.try_wait()? {
                    loop {
                        match pipe.read(&mut bytes) {
                            Ok(0) => break,
                            Ok(size) => {
                                stdout.extend_from_slice(&bytes[..size]);
                                if stdout.len() > 65536 {
                                    return Err(io::Error::other(
                                        "diagnostic output exceeds limit",
                                    ));
                                }
                            }
                            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                            Err(error) => return Err(error),
                        }
                        if Instant::now() >= deadline {
                            break;
                        }
                    }
                    return Ok(Output {
                        success: status.success(),
                        stdout,
                    });
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "diagnostic probe deadline",
                    ));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        })();
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result
    }
}

pub fn text(runner: &dyn Runner, executable: &str, arguments: &[&str]) -> Option<String> {
    let output = runner
        .run(
            executable,
            &arguments
                .iter()
                .map(|value| String::from(*value))
                .collect::<Vec<_>>(),
            Duration::from_secs(5),
        )
        .ok()?;
    output
        .success
        .then(|| String::from_utf8(output.stdout).ok())
        .flatten()
}
