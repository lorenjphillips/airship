use super::*;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const HEARTBEAT: Duration = Duration::from_secs(1);
const SCREEN_STREAMS: usize = 4;

struct Pane {
    master: Box<dyn MasterPty + Send>,
    state: state::State,
}

struct Terminal {
    pane: Mutex<Pane>,
    changed: Condvar,
}

impl Terminal {
    fn new(master: Box<dyn MasterPty + Send>) -> Self {
        Self {
            pane: Mutex::new(Pane {
                master,
                state: state::State::new(),
            }),
            changed: Condvar::new(),
        }
    }

    fn output(&self, bytes: &[u8]) -> io::Result<()> {
        self.pane.lock().map_err(invalid)?.state.output(bytes);
        self.changed.notify_all();
        Ok(())
    }

    fn resize(&self, rows: u16, cols: u16) -> io::Result<()> {
        if !(1..=200).contains(&rows) || !(1..=500).contains(&cols) {
            return Err(invalid("terminal size exceeds bounds"));
        }
        let mut pane = self.pane.lock().map_err(invalid)?;
        pane.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(invalid)?;
        pane.state.resize(rows, cols);
        self.changed.notify_all();
        Ok(())
    }

    fn drained(&self) -> io::Result<()> {
        self.pane.lock().map_err(invalid)?.state.drained = true;
        self.changed.notify_all();
        Ok(())
    }

    fn exited(&self, status: Option<i32>) -> io::Result<()> {
        let mut pane = self.pane.lock().map_err(invalid)?;
        pane.state.dead = true;
        pane.state.exit_status = status;
        self.changed.notify_all();
        Ok(())
    }

    fn follow(&self, stream: &mut UnixStream, mut history: Option<u64>) -> io::Result<()> {
        let mut revision = None;
        let mut renderer = state::Renderer::default();
        loop {
            let snapshot = {
                let pane = self.pane.lock().map_err(invalid)?;
                let (mut pane, _) = self
                    .changed
                    .wait_timeout_while(pane, HEARTBEAT, |pane| {
                        revision == Some(pane.state.revision)
                            && !(pane.state.dead && pane.state.drained)
                    })
                    .map_err(invalid)?;
                pane.state.snapshot(revision, history)
            };
            let reply = renderer.render(snapshot);
            send(stream, &reply)?;
            if reply.dead {
                return Ok(());
            }
            history = history.map(|_| reply.history);
            revision = Some(reply.offset);
        }
    }
}

struct Supervisor {
    terminal: Arc<Terminal>,
    writer: Mutex<Box<dyn Write + Send>>,
    registry: Registry,
    receipt: Mutex<Receipt>,
    screens: Semaphore,
    closed: AtomicBool,
}

impl Supervisor {
    fn respond(&self, mut stream: UnixStream, permit: OwnedSemaphorePermit) {
        let mut control = Some(permit);
        let response = (|| {
            let envelope: Envelope = receive(&mut stream)?;
            let mut receipt = self.receipt.lock().map_err(invalid)?;
            if envelope.version != 1 || envelope.token != receipt.token {
                return Err(invalid("supervisor authentication failed"));
            }
            if self.closed.load(Ordering::Acquire) {
                return Err(invalid("supervisor is closed"));
            }
            if matches!(envelope.request, Request::Close) {
                let pane = self.terminal.pane.lock().map_err(invalid)?;
                if !pane.state.dead || !pane.state.drained {
                    return Err(invalid("terminal is still live"));
                }
                drop(pane);
                fs::remove_file(self.registry.path(&receipt.launch, "json")?)?;
                let _ = send(&mut stream, &Reply::default());
                self.closed.store(true, Ordering::Release);
                return Ok(None);
            }
            if let Request::Rename { unit, name } = &envelope.request {
                if receipt.unit != *unit || !crate::units::valid_name(name) {
                    return Err(invalid("supervisor rename ownership changed"));
                }
                let mut renamed = receipt.clone();
                renamed.registration.pane = Some(receipt.pane());
                renamed.unit = name.clone();
                self.registry.save_receipt(&renamed)?;
                *receipt = renamed;
                return Ok(Some(Reply::default()));
            }
            if envelope.follow
                && let Request::Screen {
                    offset: None,
                    history,
                } = &envelope.request
                && let Ok(_slot) = self.screens.try_acquire()
            {
                drop(receipt);
                drop(control.take());
                let _ = self.terminal.follow(&mut stream, *history);
                return Ok(None);
            }
            drop(receipt);
            handle(envelope.request, &self.terminal, &self.writer).map(Some)
        })();
        let reply = match response {
            Ok(Some(reply)) => reply,
            Ok(None) => return,
            Err(error) => Reply {
                error: Some(error.to_string()),
                ..Reply::default()
            },
        };
        let _ = send(&mut stream, &reply);
    }
}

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
    let writer = Mutex::new(pair.master.take_writer().map_err(invalid)?);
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
    let terminal = Arc::new(Terminal::new(pair.master));
    let draining = terminal.clone();
    std::thread::spawn(move || {
        let mut buffer = [0; 16384];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(length) => {
                    if draining.output(&buffer[..length]).is_err() {
                        return;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = draining.drained();
    });
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(registry.path(launch, "json")?)?;
    file.write_all(&serde_json::to_vec(&receipt)?)?;
    file.sync_all()?;
    fs::File::open(registry.paths.home().join("run"))?.sync_all()?;
    let uid = receipt.owner.uid;
    let supervisor = Arc::new(Supervisor {
        terminal: terminal.clone(),
        writer,
        registry: registry.clone(),
        receipt: Mutex::new(receipt),
        screens: Semaphore::new(SCREEN_STREAMS),
        closed: AtomicBool::new(false),
    });
    let mut exited = false;
    let slots = Arc::new(Semaphore::new(8));
    runtime.block_on(async {
        while !supervisor.closed.load(Ordering::Acquire) {
            if !exited && let Some(status) = child.try_wait().map_err(invalid)? {
                terminal.exited(i32::try_from(status.exit_code()).ok())?;
                exited = true;
            }
            let accepted = tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
            let Ok(accepted) = accepted else { continue };
            let (stream, _) = accepted?;
            let credentials = crate::identity::PeerCredentials::from_stream(&stream)?;
            if credentials.uid != uid {
                continue;
            }
            let Ok(permit) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let stream = stream.into_std()?;
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            stream.set_write_timeout(Some(Duration::from_secs(5)))?;
            let client = supervisor.clone();
            std::thread::spawn(move || client.respond(stream, permit));
        }
        drop(listener);
        let unlink = fs::remove_file(registry.path(launch, "sock")?);
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            supervisor.screens.acquire_many(SCREEN_STREAMS as u32),
        )
        .await;
        unlink
    })
}

fn handle(
    request: Request,
    terminal: &Terminal,
    writer: &Mutex<Box<dyn Write + Send>>,
) -> io::Result<Reply> {
    match request {
        Request::Capture {
            lines,
            escapes,
            screen_only,
        } => {
            let state = &mut terminal.pane.lock().map_err(invalid)?.state;
            if screen_only {
                Ok(state.capture_screen(escapes))
            } else {
                state.capture(lines, escapes)
            }
        }
        Request::Read { offset } => Ok(terminal.pane.lock().map_err(invalid)?.state.read(offset)),
        Request::Screen { offset, history } => Ok(terminal
            .pane
            .lock()
            .map_err(invalid)?
            .state
            .screen(offset, history)),
        Request::Status => {
            let state = &terminal.pane.lock().map_err(invalid)?.state;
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
                let state = &terminal.pane.lock().map_err(invalid)?.state;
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
            terminal.resize(rows, cols)?;
            Ok(Reply::default())
        }
        Request::Rename { .. } | Request::Close => {
            Err(invalid("supervisor request was not authenticated"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authenticated_viewers_leave_control_capacity_and_finish_after_drain() -> io::Result<()> {
        let home = std::env::temp_dir().join(crate::operations::random_hex(12).map_err(invalid)?);
        fs::create_dir(&home)?;
        fs::set_permissions(&home, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        let paths = Paths::resolve(&home, fs::metadata(&home)?.uid()).map_err(invalid)?;
        let identity = ProcessIdentity {
            boot_id: "fixture".into(),
            start: crate::host::process::NativeStartIdentity::LinuxTicks(1),
            pid: 42,
            uid: 1000,
        };
        let pair = native_pty_system()
            .openpty(PtySize::default())
            .map_err(invalid)?;
        let registry = Registry::new(paths);
        let receipt = Receipt {
            unit: "unit".into(),
            launch: "1".repeat(32),
            owner: identity.clone(),
            child: identity,
            token: "fixture".into(),
            registration: Registration::default(),
        };
        registry.save_receipt(&receipt)?;
        let path = registry.path(&receipt.launch, "json")?;
        let supervisor = Arc::new(Supervisor {
            terminal: Arc::new(Terminal::new(pair.master)),
            writer: Mutex::new(Box::new(io::sink())),
            registry,
            receipt: Mutex::new(receipt),
            screens: Semaphore::new(SCREEN_STREAMS),
            closed: AtomicBool::new(false),
        });
        let controls = Arc::new(Semaphore::new(3));
        let connect = |token: &str, request| -> io::Result<ScreenStream> {
            let (mut client, server) = UnixStream::pair()?;
            client.set_read_timeout(Some(Duration::from_secs(2)))?;
            let permit = controls.clone().try_acquire_owned().map_err(invalid)?;
            send(
                &mut client,
                &Envelope {
                    version: 1,
                    token: token.into(),
                    request,
                    follow: true,
                },
            )?;
            let worker = supervisor.clone();
            std::thread::spawn(move || worker.respond(server, permit));
            Ok(ScreenStream(client))
        };
        let screen = |offset| Request::Screen {
            offset,
            history: Some(0),
        };
        assert!(connect("wrong", screen(None))?.read().is_err());
        assert!(connect("fixture", Request::Close)?.read().is_err());
        assert!(path.try_exists()?);
        let _stalled_viewer = supervisor.screens.try_acquire().map_err(invalid)?;
        let mut viewers = Vec::new();
        for _ in 0..3 {
            let mut client = connect("fixture", screen(None))?;
            let first = client.read()?;
            assert!(first.reset && first.following);
            client
                .0
                .set_read_timeout(Some(Duration::from_millis(500)))?;
            viewers.push(client);
        }
        let overflow = connect("fixture", screen(None))?.read()?;
        assert!(!overflow.following);
        assert!(!connect("fixture", Request::Status)?.read()?.dead);
        let terminal = &supervisor.terminal;
        terminal.resize(3, 8)?;
        let resized = connect("fixture", screen(Some(overflow.offset)))?.read()?;
        assert!(resized.reset && !resized.bytes.is_empty());
        let idle = connect("fixture", screen(Some(resized.offset)))?.read()?;
        assert!(!idle.reset && idle.bytes.is_empty());
        for client in &mut viewers {
            let resized = client.read()?;
            assert!(resized.reset && !resized.dead);
        }
        terminal.output(b"X")?;
        for client in &mut viewers {
            let key = client.read()?;
            assert!(key.following && !key.reset);
            assert_eq!(key.bytes, b"X");
        }
        let polled = connect("fixture", screen(Some(resized.offset)))?.read()?;
        assert!(!polled.following && polled.reset);
        let mut client = vt100::Parser::new(3, 8, 0);
        client.process(&polled.bytes);
        assert_eq!(client.screen().contents(), "X");
        terminal.exited(Some(7))?;
        terminal.output(b"final")?;
        for client in &mut viewers {
            let last = client.read()?;
            assert!(!last.dead);
            assert!(last.bytes.windows(5).any(|part| part == b"final"));
        }
        terminal.drained()?;
        connect("fixture", Request::Close)?.read()?;
        assert!(!path.try_exists()?);
        let rename = Request::Rename {
            unit: "unit".into(),
            name: "new".into(),
        };
        assert!(connect("fixture", rename)?.read().is_err());
        assert!(!path.try_exists()?);
        for client in &mut viewers {
            let end = client.read()?;
            assert!(end.dead && end.bytes.is_empty());
            assert_eq!(end.exit_status, Some(7));
        }
        fs::remove_dir_all(home)
    }

    #[test]
    fn competing_resizes_and_right_edge_output_agree_with_the_pty() -> io::Result<()> {
        let pair = native_pty_system()
            .openpty(PtySize::default())
            .map_err(invalid)?;
        let terminal = Arc::new(Terminal::new(pair.master));
        let (tx, rx) = std::sync::mpsc::sync_channel(2);
        let start = Arc::new(std::sync::Barrier::new(2));
        for (rows, cols) in [(3, 8), (5, 12)] {
            let terminal = terminal.clone();
            let tx = tx.clone();
            let start = start.clone();
            std::thread::spawn(move || {
                start.wait();
                let result = (0..64).try_for_each(|_| {
                    terminal.resize(rows, cols)?;
                    terminal.output(b"\x1b[2J\x1b[Habcdefghijklm")
                });
                let _ = tx.send(result);
            });
        }
        for _ in 0..2 {
            rx.recv_timeout(Duration::from_secs(3)).map_err(invalid)??;
        }
        let size = terminal
            .pane
            .lock()
            .map_err(invalid)?
            .master
            .get_size()
            .map_err(invalid)?;
        assert!(matches!((size.rows, size.cols), (3, 8) | (5, 12)));
        assert!(terminal.resize(0, 10).is_err());
        terminal.output(b"\x1b[2J\x1b[H")?;
        terminal.output(&vec![b'x'; usize::from(size.cols)])?;
        terminal.output(b"y")?;
        let pane = terminal.pane.lock().map_err(invalid)?;
        let screen = pane.state.parser.screen();
        assert_eq!(screen.size(), (size.rows, size.cols));
        assert!(screen.row_wrapped(0));
        assert_eq!(screen.cursor_position(), (1, 1));
        assert_eq!(screen.cell(1, 0).map(|cell| cell.contents()), Some("y"));
        Ok(())
    }
}
