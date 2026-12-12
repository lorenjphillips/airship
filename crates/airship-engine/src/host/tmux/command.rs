use super::super::process::ProcessInspector;
use super::{Client, Error, Result};
use std::{
    io::{ErrorKind, Read, Write},
    os::unix::process::ExitStatusExt,
    process::Stdio,
    sync::mpsc,
    thread,
    time::Instant,
};

pub(super) fn run(client: &Client, args: &[String]) -> Result<String> {
    run_with(client, args, None, None)
}

pub(super) fn start_server(client: &Client, args: &[String]) -> Result<()> {
    let start = Instant::now();
    let mut child = client
        .command()?
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(Error::CommandFailed("server bootstrap failed".into()))
            };
        }
        if start.elapsed() >= client.deadline {
            child.kill()?;
            child.wait()?;
            return Err(Error::Deadline);
        }
        thread::sleep(std::time::Duration::from_millis(2));
    }
}

pub(super) fn run_recorded(
    client: &Client,
    args: &[String],
    record: impl FnOnce(super::ProcessIdentity) -> Result<()>,
) -> Result<String> {
    run_with(client, args, Some(Box::new(record)), None)
}

pub(super) fn run_input(client: &Client, args: &[String], input: &[u8]) -> Result<String> {
    run_with(client, args, None, Some(input))
}

fn pipe_error(error: mpsc::RecvTimeoutError, disconnected: &'static str) -> Error {
    match error {
        mpsc::RecvTimeoutError::Timeout => Error::Deadline,
        mpsc::RecvTimeoutError::Disconnected => Error::Invalid(disconnected),
    }
}

fn run_with(
    client: &Client,
    args: &[String],
    record: Option<Box<dyn FnOnce(super::ProcessIdentity) -> Result<()> + '_>>,
    input: Option<&[u8]>,
) -> Result<String> {
    let start = Instant::now();
    let recorded = record.is_some();
    let target = client.command()?;
    let mut command = if recorded {
        let mut command = std::process::Command::new("/bin/sh");
        command
            .args([
                "-c",
                "IFS= read -r launch_gate && exec \"$@\"",
                "airship-launch",
            ])
            .arg(target.get_program())
            .args(target.get_args())
            .env_clear();
        for (key, value) in target.get_envs() {
            if let Some(value) = value {
                command.env(key, value);
            }
        }
        command
    } else {
        target
    };
    let mut child = command
        .args(args)
        .stdin(if input.is_some() || recorded {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(record) = record {
        let identity = super::NativeProcessInspector
            .inspect(child.id())
            .map(|p| p.identity)
            .map_err(Error::Io);
        let recorded = identity.and_then(record);
        if let Err(error) = recorded {
            if child.try_wait()?.is_none() {
                child.kill()?;
            }
            child.wait()?;
            return Err(error);
        }
        let release = child
            .stdin
            .as_mut()
            .ok_or(Error::Invalid("missing launch gate"))?
            .write_all(b"launch\n");
        if let Err(error) = release {
            if child.try_wait()?.is_none() {
                child.kill()?;
            }
            child.wait()?;
            return Err(Error::Io(error));
        }
        if input.is_none() {
            drop(child.stdin.take());
        }
    }
    let (input_tx, input_rx) = mpsc::sync_channel(1);
    let mut input_result = if let Some(input) = input {
        let mut pipe = child
            .stdin
            .take()
            .ok_or(Error::Invalid("missing tmux input pipe"))?;
        let input = input.to_vec();
        thread::spawn(move || {
            let result = pipe.write_all(&input);
            drop(pipe);
            let _ = input_tx.send(result);
        });
        None
    } else {
        Some(Ok(()))
    };
    let (tx, rx) = mpsc::sync_channel(2);
    for (index, pipe) in [
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .enumerate()
    {
        let pipe = pipe.ok_or(Error::Invalid("missing tmux output pipe"))?;
        let tx = tx.clone();
        let limit = client.output_limit;
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let result = pipe
                .take(limit as u64 + 1)
                .read_to_end(&mut bytes)
                .map(|_| bytes);
            let _ = tx.send((index, result));
        });
    }
    drop(tx);
    let mut outputs: [Option<Vec<u8>>; 2] = [None, None];
    let remaining = || client.deadline.saturating_sub(start.elapsed());
    let result = loop {
        if outputs.iter().any(Option::is_none) {
            let (index, bytes) = match rx.recv_timeout(remaining()) {
                Ok(output) => output,
                Err(e) => break Err(pipe_error(e, "tmux output reader disconnected")),
            };
            let bytes = match bytes {
                Ok(bytes) => bytes,
                Err(e) => break Err(e.into()),
            };
            if bytes.len() > client.output_limit {
                break Err(Error::OutputLimit);
            }
            outputs[index] = Some(bytes);
            continue;
        }
        if input_result.is_none() {
            match input_rx.recv_timeout(remaining()) {
                Ok(written) => input_result = Some(written),
                Err(e) => break Err(pipe_error(e, "tmux input writer disconnected")),
            }
        }
        if let Some(status) = child.try_wait()? {
            break Ok(status);
        }
        if start.elapsed() >= client.deadline {
            break Err(Error::Deadline);
        }
        thread::sleep(std::time::Duration::from_millis(2));
    };
    let status = match result {
        Ok(status) => status,
        Err(error) => {
            if child.try_wait()?.is_none() {
                match child.kill() {
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::InvalidInput => {}
                    Err(e) => return Err(e.into()),
                }
            }
            child.wait()?;
            return Err(error);
        }
    };
    let [Some(stdout), Some(stderr)] = outputs else {
        return Err(Error::OutputLimit);
    };
    if !status.success() {
        let message = String::from_utf8_lossy(&stderr).trim().to_owned();
        if message.starts_with("duplicate session:") {
            return Err(Error::DuplicateSession);
        }
        if status.signal().is_some() {
            return Err(Error::CommandFailed("client terminated by signal".into()));
        }
        return Err(Error::CommandFailed(message));
    }
    input_result.ok_or(Error::Invalid("missing tmux input result"))??;
    String::from_utf8(stdout).map_err(|_| Error::Invalid("non-UTF-8 tmux output"))
}
