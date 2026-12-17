use super::*;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

pub fn serve(paths: Paths, unit: &str, launch: &str, argv: &[String]) -> io::Result<()> {
    if !crate::units::valid_name(unit) || argv.is_empty() || !launch_id(launch) {
        return Err(invalid("invalid supervisor launch"));
    }
    let mut gate = String::new();
    io::stdin().take(32).read_to_string(&mut gate)?;
    if gate != "start\n" {
        return Err(invalid("supervisor launch was not recorded"));
    }
    nix::unistd::setsid().map_err(invalid)?;
    let registry = Registry::new(paths);
    let mut lock = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(registry.path(launch, "intent")?)?;
    lock.try_lock().map_err(invalid)?;
    let mut registration = Vec::new();
    (&mut lock).take(16 * 1024).read_to_end(&mut registration)?;
    let registration: Registration = if registration.is_empty() {
        Registration::default()
    } else {
        serde_json::from_slice(&registration)?
    };
    if let Some(parent) = &registration.parent {
        let receipt = registry.receipt(parent)?;
        if receipt.unit != unit
            || !receipt.primary()
            || registration.window.as_deref() != Some(format!("step-{launch}").as_str())
        {
            return Err(invalid("supervisor parent ownership changed"));
        }
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let listener = {
        let _entered = runtime.enter();
        tokio::net::UnixListener::bind(registry.path(launch, "sock")?)?
    };
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        registry.path(launch, "sock")?,
        fs::Permissions::from_mode(0o600),
    )?;
    let pair = native_pty_system()
        .openpty(PtySize::default())
        .map_err(invalid)?;
    let mut command = CommandBuilder::new(&argv[0]);
    command.args(&argv[1..]);
    command.env_remove("TMUX");
    command.env_remove("TMUX_PANE");
    command.env("TERM", "xterm-256color");
    command.env(
        "AIRSHIP_LAUNCH",
        registration.parent.as_deref().unwrap_or(launch),
    );
    let mut reader = pair.master.try_clone_reader().map_err(invalid)?;
    let writer = Arc::new(Mutex::new(pair.master.take_writer().map_err(invalid)?));
    let mut child = pair.slave.spawn_command(command).map_err(invalid)?;
    drop(pair.slave);
    let child_identity = child
        .process_id()
        .ok_or_else(|| invalid("PTY child has no PID"))
        .and_then(|pid| {
            NativeProcessInspector
                .inspect(pid)
                .map(|process| process.identity)
        });
    let child_identity = match child_identity {
        Ok(identity) => identity,
        Err(error) => {
            child.kill().map_err(invalid)?;
            child.wait().map_err(invalid)?;
            return Err(error);
        }
    };
    let receipt = Receipt {
        unit: unit.into(),
        launch: launch.into(),
        owner: NativeProcessInspector.inspect(std::process::id())?.identity,
        child: child_identity,
        token: crate::operations::random_hex(32).map_err(invalid)?,
        registration,
    };
    let state = Arc::new(Mutex::new(state::State::new()));
    let draining = state.clone();
    std::thread::spawn(move || {
        let mut buffer = [0; 16384];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(length) => {
                    let Ok(mut state) = draining.lock() else {
                        return;
                    };
                    state.output(&buffer[..length]);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        if let Ok(mut state) = draining.lock() {
            state.drained = true;
        }
    });
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(registry.path(launch, "json")?)?;
    file.write_all(&serde_json::to_vec(&receipt)?)?;
    file.sync_all()?;
    fs::File::open(registry.paths.home().join("run"))?.sync_all()?;
    let receipt = Arc::new(Mutex::new(receipt));
    let master = Arc::new(Mutex::new(pair.master));
    let closed = Arc::new(AtomicBool::new(false));
    let slots = Arc::new(tokio::sync::Semaphore::new(8));
    runtime.block_on(async {
        while !closed.load(Ordering::Acquire) {
            if let Some(status) = child.try_wait().map_err(invalid)? {
                let mut state = state.lock().map_err(invalid)?;
                state.dead = true;
                state.exit_status = i32::try_from(status.exit_code()).ok();
            }
            let accepted = tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
            let Ok(accepted) = accepted else { continue };
            let (stream, _) = accepted?;
            let credentials = crate::identity::PeerCredentials::from_stream(&stream)?;
            if credentials.uid != receipt.lock().map_err(invalid)?.owner.uid {
                continue;
            }
            let Ok(permit) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let mut stream = stream.into_std()?;
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            stream.set_write_timeout(Some(Duration::from_secs(5)))?;
            let state = state.clone();
            let writer = writer.clone();
            let master = master.clone();
            let receipt = receipt.clone();
            let registry = registry.clone();
            let closed = closed.clone();
            std::thread::spawn(move || {
                let _permit = permit;
                let response = (|| {
                    let envelope: Envelope = receive(&mut stream)?;
                    let mut receipt = receipt.lock().map_err(invalid)?;
                    if envelope.version != 1 || envelope.token != receipt.token {
                        return Err(invalid("supervisor authentication failed"));
                    }
                    if let Request::Rename { unit, name } = &envelope.request {
                        if receipt.unit != *unit || !crate::units::valid_name(name) {
                            return Err(invalid("supervisor rename ownership changed"));
                        }
                        let mut renamed = receipt.clone();
                        renamed.registration.pane = Some(receipt.pane());
                        renamed.unit = name.clone();
                        registry.save_receipt(&renamed)?;
                        *receipt = renamed;
                        return Ok(Reply::default());
                    }
                    drop(receipt);
                    handle(envelope.request, &state, &writer, &master, &closed)
                })()
                .unwrap_or_else(|error: io::Error| Reply {
                    error: Some(error.to_string()),
                    ..Reply::default()
                });
                let _ = send(&mut stream, &response);
            });
        }
        Ok::<_, io::Error>(())
    })?;
    fs::remove_file(registry.path(launch, "json")?)?;
    fs::remove_file(registry.path(launch, "sock")?)?;
    Ok(())
}

fn handle(
    request: Request,
    state: &Mutex<state::State>,
    writer: &Mutex<Box<dyn Write + Send>>,
    master: &Mutex<Box<dyn MasterPty + Send>>,
    closed: &AtomicBool,
) -> io::Result<Reply> {
    match request {
        Request::Capture {
            lines,
            escapes,
            screen_only,
        } => {
            let mut state = state.lock().map_err(invalid)?;
            if screen_only {
                Ok(state.capture_screen(escapes))
            } else {
                state.capture(lines, escapes)
            }
        }
        Request::Read { offset } => Ok(state.lock().map_err(invalid)?.read(offset)),
        Request::Screen { offset, history } => {
            Ok(state.lock().map_err(invalid)?.screen(offset, history))
        }
        Request::Status => {
            let state = state.lock().map_err(invalid)?;
            Ok(Reply {
                dead: state.dead && state.drained,
                exit_status: state.exit_status,
                ..Reply::default()
            })
        }
        Request::Input { bytes, paste } => {
            if bytes.len() > 16 * 1024 * 1024 {
                return Err(invalid("supervisor input too large"));
            }
            let bracketed = {
                let state = state.lock().map_err(invalid)?;
                if state.dead {
                    return Err(invalid("supervisor child has exited"));
                }
                paste && state.parser.screen().bracketed_paste()
            };
            let mut writer = writer.lock().map_err(invalid)?;
            if bracketed {
                writer.write_all(b"\x1b[200~")?;
            }
            writer.write_all(&bytes)?;
            if bracketed {
                writer.write_all(b"\x1b[201~")?;
            }
            writer.flush()?;
            Ok(Reply::default())
        }
        Request::Resize { rows, cols } => {
            if !(1..=200).contains(&rows) || !(1..=500).contains(&cols) {
                return Err(invalid("terminal size exceeds bounds"));
            }
            master
                .lock()
                .map_err(invalid)?
                .resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(invalid)?;
            state
                .lock()
                .map_err(invalid)?
                .parser
                .screen_mut()
                .set_size(rows, cols);
            Ok(Reply::default())
        }
        Request::Rename { .. } => Err(invalid("supervisor rename was not authenticated")),
        Request::Close => {
            let state = state.lock().map_err(invalid)?;
            if !state.dead || !state.drained {
                return Err(invalid("terminal is still live"));
            }
            closed.store(true, Ordering::Release);
            Ok(Reply::default())
        }
    }
}
