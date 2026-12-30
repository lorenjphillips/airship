use crate::{client, service::error};
use airship_engine::host::supervisor::{Registry, Reply, Request};
use airship_protocol::{ipc::Invocation, public::ErrorRecord};
use serde_json::{Value, json};
mod sharing;
use sharing::{
    REMOTE_ATTACH_OPTIONS, REMOTE_SHARING_OPTIONS, control_directory, master_usable, ssh_answers,
    without_sharing,
};
use std::{
    io::{self, IsTerminal, Write},
    os::fd::AsFd,
    os::unix::process::CommandExt,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

pub fn supervisor_mode(args: &[String]) -> Option<std::process::ExitCode> {
    let mode = args.first()?.as_str();
    if !matches!(mode, "_terminal-supervisor" | "_terminal-attach") {
        return None;
    }
    let result = (|| {
        let paths = airship_engine::paths::Paths::resolve(
            &airship_engine::config::home(),
            nix::unistd::geteuid().as_raw(),
        )
        .map_err(io::Error::other)?;
        match mode {
            "_terminal-supervisor" if args.len() >= 5 && args[3] == "--" => {
                airship_engine::host::supervisor::serve(paths, &args[1], &args[2], &args[4..])
            }
            "_terminal-attach" if args.len() == 2 => supervisor_attach(paths, &args[1]),
            _ => Err(io::Error::other("invalid terminal mode arguments")),
        }
    })();
    Some(match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            let _ = write_now(&io::stderr(), format!("terminal: {error}\n").as_bytes());
            std::process::ExitCode::FAILURE
        }
    })
}

fn write_now(out: &impl AsFd, bytes: &[u8]) -> io::Result<usize> {
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    let flags = fcntl_getfl(out)?;
    fcntl_setfl(out, flags | OFlags::NONBLOCK)?;
    let result = rustix::io::write(out, bytes);
    rustix::io::retry_on_intr(|| fcntl_setfl(out, flags))?;
    result.map_err(io::Error::from)
}

struct RawTerminal {
    blocking_reset: bool,
}

impl Drop for RawTerminal {
    fn drop(&mut self) {
        const RESTORE: &[u8] = b"\x1b[?2004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1l\x1b>\x1b[?1049l\x1b[?25h\x1b[0m";
        let _ = crossterm::terminal::disable_raw_mode();
        if self.blocking_reset {
            let _ = io::stdout().lock().write_all(RESTORE);
        } else {
            let _ = write_now(&io::stdout(), RESTORE);
        }
    }
}

enum AttachEvent {
    Input(Vec<u8>),
    Resize,
    Stop,
    Frame(io::Result<Reply>),
}

fn terminal_size() -> io::Result<(u16, u16)> {
    let (cols, rows) = crossterm::terminal::size()?;
    Ok((rows.clamp(1, 200), cols.clamp(1, 500)))
}

fn supervisor_attach(paths: airship_engine::paths::Paths, launch: &str) -> io::Result<()> {
    use std::io::Read;
    if !io::stdin().is_terminal() {
        return Err(io::Error::other("attach needs a terminal"));
    }
    let registry = Registry::new(paths);
    registry.receipt(launch)?;
    crossterm::terminal::enable_raw_mode()?;
    let mut terminal = RawTerminal {
        blocking_reset: false,
    };
    let history = (std::env::var("AIRSHIP_CLIENT").as_deref() == Ok("app")).then_some(0);
    if history.is_none() {
        let mut out = io::stdout().lock();
        out.write_all(b"\x1b[?1049h")?;
        out.flush()?;
    }
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let signal_tx = tx.clone();
    let mut signals = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGWINCH,
    ])?;
    std::thread::spawn(move || {
        for signal in signals.forever() {
            if signal != signal_hook::consts::SIGWINCH {
                let _ = signal_tx.blocking_send(AttachEvent::Stop);
                break;
            }
            if signal_tx.blocking_send(AttachEvent::Resize).is_err() {
                break;
            }
        }
    });
    let size = terminal_size()?;
    registry.request(
        launch,
        Request::Resize {
            rows: size.0,
            cols: size.1,
        },
    )?;
    let (first, stream) = registry.screens(launch, history)?;
    if let Some(mut stream) = stream {
        let frames = tx.clone();
        std::thread::spawn(move || {
            loop {
                let frame = stream.read();
                let done = matches!(&frame, Err(_) | Ok(Reply { dead: true, .. }));
                if frames.blocking_send(AttachEvent::Frame(frame)).is_err() || done {
                    break;
                }
            }
        });
    }
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buffer = [0; 4096];
        loop {
            match stdin.read(&mut buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Ok(0) | Err(_) => {
                    let _ = tx.blocking_send(AttachEvent::Stop);
                    break;
                }
                Ok(length) => {
                    if tx
                        .blocking_send(AttachEvent::Input(buffer[..length].to_vec()))
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?
        .block_on(drive_attach(
            rx,
            first,
            history,
            size,
            terminal_size,
            |request| registry.request(launch, request),
            io::stdout().lock(),
        ));
    terminal.blocking_reset = result.is_ok();
    result
}

fn frame_bytes(reply: &Reply) -> [&[u8]; 2] {
    const RESET: &[u8] =
        b"\x1b[?9l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[2J\x1b[H";
    [if reply.reset { RESET } else { &[] }, &reply.bytes]
}

async fn drain_frames(rx: &mut tokio::sync::mpsc::Receiver<AttachEvent>, stdout: &impl AsFd) {
    use tokio::time::{Instant, sleep_until, timeout_at};
    let deadline = Instant::now() + Duration::from_millis(250);
    while Instant::now() < deadline {
        let reply = match timeout_at(deadline, rx.recv()).await {
            Ok(Some(AttachEvent::Frame(Ok(reply)))) => reply,
            Ok(Some(AttachEvent::Input(_) | AttachEvent::Resize)) => continue,
            _ => break,
        };
        for mut bytes in frame_bytes(&reply) {
            while !bytes.is_empty() && Instant::now() < deadline {
                match write_now(stdout, bytes) {
                    Ok(0) => return,
                    Ok(n) => bytes = &bytes[n..],
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        sleep_until(deadline.min(Instant::now() + Duration::from_millis(5))).await;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => return,
                }
            }
        }
        if reply.dead {
            break;
        }
    }
}

async fn drive_attach(
    mut rx: tokio::sync::mpsc::Receiver<AttachEvent>,
    first: Reply,
    mut history: Option<u64>,
    mut size: (u16, u16),
    mut measure: impl FnMut() -> io::Result<(u16, u16)>,
    mut request: impl FnMut(Request) -> io::Result<Reply>,
    mut stdout: impl Write + AsFd,
) -> io::Result<()> {
    let following = first.following;
    let mut offset = None;
    let mut event = AttachEvent::Frame(Ok(first));
    let error = loop {
        let mut refresh = false;
        match event {
            AttachEvent::Stop => return Ok(()),
            AttachEvent::Input(bytes) => {
                if bytes.contains(&0x1d) {
                    return Ok(());
                }
                if let Err(error) = request(Request::Input {
                    bytes,
                    paste: false,
                }) {
                    break error;
                }
                refresh = true;
            }
            AttachEvent::Frame(frame) => {
                let reply = frame?;
                for bytes in frame_bytes(&reply) {
                    stdout.write_all(bytes)?;
                }
                stdout.flush()?;
                if reply.dead {
                    return Ok(());
                }
                history = history.map(|_| reply.history);
                offset = Some(reply.offset);
            }
            AttachEvent::Resize => {}
        }
        let current = measure()?;
        if current != size {
            let (rows, cols) = current;
            if let Err(error) = request(Request::Resize { rows, cols }) {
                break error;
            }
            size = current;
            offset = None;
            refresh = true;
        }
        let next = if following {
            Some(rx.recv().await)
        } else if refresh {
            None
        } else {
            tokio::time::timeout(Duration::from_millis(30), rx.recv())
                .await
                .ok()
        };
        event = match next {
            Some(Some(event)) => event,
            Some(None) => return Err(io::Error::other("terminal input disconnected")),
            None => AttachEvent::Frame(request(Request::Screen { offset, history })),
        };
    };
    if following {
        drain_frames(&mut rx, &stdout).await;
    }
    Err(error)
}

pub fn stub(args: &[String]) -> Option<std::process::ExitCode> {
    let index = args.iter().position(|arg| arg != "--json")?;
    if args.get(index).map(String::as_str) != Some("_stub-tui") {
        return None;
    }
    let result = (|| {
        let name = std::env::var("AIRSHIP_UNIT").unwrap_or_else(|_| "stub".into());
        if name.is_empty()
            || name.len() > 40
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(io::Error::other("invalid stub unit name"));
        }
        let paths = airship_engine::paths::Paths::resolve(
            &airship_engine::config::home(),
            nix::unistd::geteuid().as_raw(),
        )
        .map_err(io::Error::other)?;
        airship_fake_runtime::tui::execute(
            &args[index + 1..],
            paths.home().join("units").join(name),
        )
    })();
    Some(match result {
        Ok(code) => std::process::ExitCode::from(code),
        Err(failure) => {
            let _ = writeln!(io::stderr().lock(), "_stub-tui: {failure}");
            std::process::ExitCode::from(2)
        }
    })
}

pub fn run(
    home: &Path,
    config: &airship_engine::config::Config,
    invocation: Invocation,
) -> Result<Value, ErrorRecord> {
    let dry_run = invocation.options["dry_run"] == true;
    let app = invocation.options.get("client").and_then(Value::as_str) == Some("app");
    if !dry_run && !io::stdin().is_terminal() {
        return Err(error("no_tty", "attach needs a terminal"));
    }
    let nest = invocation
        .arguments
        .get("nest")
        .is_some_and(|value| value == true);
    let target = invocation
        .arguments
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or("");
    if invocation
        .arguments
        .get("shell")
        .is_some_and(|value| value == true)
        && (nest || target.starts_with('%') || target.contains(":%"))
    {
        return Err(error(
            "invalid_value",
            "--shell requires a managed unit and cannot use --nest",
        ));
    }
    let qualified = target
        .split_once(':')
        .filter(|(_, rest)| !rest.starts_with('%'));
    let host = invocation
        .options
        .get("host")
        .and_then(Value::as_str)
        .or_else(|| qualified.map(|(host, _)| host))
        .unwrap_or(&config.host);
    if host != config.host {
        let document = airship_engine::config::document::Document::load(home)?;
        let remote = remote_plan(
            &document.raw["hosts"][host],
            qualified.map_or(target, |(_, target)| target),
            nest,
            invocation
                .arguments
                .get("shell")
                .is_some_and(|value| value == true),
            app,
        )?;
        if dry_run {
            return Ok(remote);
        }
        let user_home = nix::unistd::User::from_uid(nix::unistd::Uid::current())
            .ok()
            .flatten()
            .map(|user| user.dir)
            .or_else(|| std::env::var_os("HOME").map(std::path::PathBuf::from));
        let alias = document.raw["hosts"][host]["ssh"]
            .as_str()
            .unwrap_or_default();
        return if control_directory(user_home.as_deref()) && master_usable(alias, &ssh_answers) {
            execute(&remote)
        } else {
            execute(&without_sharing(&remote))
        };
    }
    let metadata = client::runtime()?.block_on(client::request(home, invocation))?;
    let shell = nix::unistd::User::from_uid(nix::unistd::Uid::current())
        .ok()
        .flatten()
        .map(|user| user.shell)
        .filter(|shell| shell.is_absolute())
        .and_then(|shell| shell.to_str().map(str::to_owned))
        .or_else(|| std::env::var("SHELL").ok());
    let plan = plan(
        &metadata,
        nest,
        std::env::var("TMUX").ok().as_deref(),
        shell.as_deref(),
        app,
    )?;
    if dry_run {
        return Ok(plan);
    }
    execute(&plan)
}

fn remote_plan(
    host: &Value,
    target: &str,
    nest: bool,
    shell: bool,
    app: bool,
) -> Result<Value, ErrorRecord> {
    let alias = host["ssh"]
        .as_str()
        .filter(|alias| {
            !alias.is_empty()
                && !alias.starts_with('-')
                && !alias.chars().any(|c| c.is_whitespace() || c.is_control())
        })
        .ok_or_else(|| error("unreachable", "host has no valid SSH alias"))?;
    let quote = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
    let mut remote = format!(
        "if ! infocmp \"$TERM\" >/dev/null 2>&1; then TERM=xterm-256color; fi; export TERM; {}exec .airship/bin/airship attach {}",
        if app {
            "export AIRSHIP_CLIENT=app; "
        } else {
            ""
        },
        quote(target)
    );
    if nest {
        remote.push_str(" --nest");
    }
    if shell {
        remote.push_str(" --shell");
    }
    let mut argv = vec!["ssh", "-t"];
    for option in REMOTE_ATTACH_OPTIONS.iter().chain(&REMOTE_SHARING_OPTIONS) {
        argv.extend(["-o", option]);
    }
    argv.extend(["--", alias, remote.as_str()]);
    Ok(json!({"argv":argv,"env":{}}))
}

fn execute(plan: &Value) -> Result<Value, ErrorRecord> {
    let argv: Vec<_> = plan["argv"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let first = argv
        .first()
        .ok_or_else(|| error("internal", "attach argv is empty"))?;
    let mut command = Command::new(first);
    command.args(&argv[1..]);
    if let Some(cwd) = plan["cwd"].as_str() {
        command.current_dir(cwd);
    }
    if let Some(environment) = plan["env"].as_object() {
        for (key, value) in environment {
            if let Some(value) = value.as_str() {
                command.env(key, value);
            } else if value.is_null() {
                command.env_remove(key);
            }
        }
    }
    let failure = command.exec();
    Err(error("unreachable", format!("cannot attach: {failure}")))
}

pub(crate) fn plan(
    metadata: &Value,
    nest: bool,
    current_tmux: Option<&str>,
    shell: Option<&str>,
    app: bool,
) -> Result<Value, ErrorRecord> {
    if metadata["shell"] == true {
        let shell = shell
            .filter(|shell| Path::new(shell).is_absolute() && !shell.contains('\0'))
            .unwrap_or("/bin/sh");
        return Ok(
            json!({"argv":[shell,"-l"],"cwd":metadata["cwd"],"env":{"TMUX":null,"TMUX_PANE":null,"AIRSHIP_UNIT":null,"AIRSHIP_CALLER":null,"AIRSHIP_FORWARDED":null,"AIRSHIP_JSON":null,"AIRSHIP_LAUNCH":null,"AIRSHIP_SPEC":null}}),
        );
    }
    if let Some(launch) = metadata["supervisor"].as_str() {
        if !airship_engine::host::supervisor::launch_id(launch) {
            return Err(error("internal", "invalid supervisor launch"));
        }
        let executable =
            std::env::current_exe().map_err(|failure| error("internal", failure.to_string()))?;
        return Ok(json!({"argv":[executable,"_terminal-attach",launch],"env":{}}));
    }
    let target = metadata["target"]
        .as_str()
        .ok_or_else(|| error("internal", "attach target is missing"))?;
    let (flag, socket) = if let Some(path) = metadata["socket"]["path"].as_str() {
        ("-S", path)
    } else {
        (
            "-L",
            metadata["socket"]["name"]
                .as_str()
                .ok_or_else(|| error("internal", "attach socket is missing"))?,
        )
    };
    let current = current_tmux
        .and_then(|current| current.split(',').next())
        .filter(|current| !current.is_empty());
    let same = current.is_some_and(|current| {
        let resolved = metadata["socket"]["resolved"].as_str().unwrap_or(socket);
        if flag == "-S" || metadata["socket"]["resolved"].is_string() {
            current == resolved
                || Path::new(current)
                    .canonicalize()
                    .ok()
                    .zip(Path::new(resolved).canonicalize().ok())
                    .is_some_and(|(a, b)| a == b)
        } else {
            false
        }
    });
    if current.is_some() && !same && !nest {
        let mut failure = error(
            "nested_attach",
            "attaching from another tmux server requires --nest",
        );
        failure.hint = Some("detach first, or pass --nest".into());
        return Err(failure);
    }
    let mut argv = vec!["tmux", flag, socket];
    let enable_mouse;
    if app && !same {
        let session = target.replace('\'', "'\\''");
        enable_mouse = format!(
            "set-option -oq -t '{session}' mouse on ; \
             set-option -F -t '{session}' @airship-mouse '#{{?mouse,inherit,off}}' ; \
             set-option -t '{session}' mouse on"
        );
        argv.extend([
            "set-option",
            "-t",
            target,
            "status",
            "off",
            ";",
            "if-shell",
            "-F",
            "-t",
            target,
            "#{==:#{mouse},0}",
            &enable_mouse,
            ";",
            "set-hook",
            "-t",
            target,
            "client-detached",
            RESTORE_SESSION,
            ";",
        ]);
    }
    argv.extend([
        if same {
            "switch-client"
        } else {
            "attach-session"
        },
        "-t",
        target,
    ]);
    Ok(json!({"argv":argv,"env":{"TMUX":if nest {None}else{current_tmux}}}))
}

const RESTORE_SESSION: &str = r##"if-shell -F "#{==:#{session_attached},0}" {
    set-option -u status
    if-shell -F "#{==:#{@airship-mouse},off}" { set-option mouse off }
    if-shell -F "#{==:#{@airship-mouse},inherit}" { set-option -u mouse }
    set-option -u @airship-mouse
}"##;

pub fn wait(home: &Path, invocation: Invocation) -> Result<Value, ErrorRecord> {
    let timeout = duration(invocation.arguments["timeout"].as_str().unwrap_or("600"))?;
    let runtime = client::runtime()?;
    let started = Instant::now();
    let mut previous = Value::Null;
    loop {
        let request = async {
            tokio::time::timeout(
                if previous.is_null() && timeout.is_zero() {
                    Duration::from_secs(30)
                } else {
                    timeout
                        .saturating_sub(started.elapsed())
                        .max(Duration::from_millis(1))
                },
                client::request(home, invocation.clone()),
            )
            .await
        };
        let mut data = match runtime.block_on(request) {
            Ok(result) => result?,
            Err(_) => {
                if previous.is_null() {
                    previous = json!({"unit":invocation.arguments["target"],"until":invocation.arguments["until"],"met":false,"activity":"unknown"});
                }
                previous["waited_s"] = json!(started.elapsed().as_secs_f64());
                let mut failure = error("timeout", "wait timed out");
                failure.details = json!({"data":previous});
                return Err(failure);
            }
        };
        data["waited_s"] = json!(started.elapsed().as_secs_f64());
        if data["met"] == true {
            return Ok(data);
        }
        if started.elapsed() >= timeout {
            let mut failure = error("timeout", "wait timed out");
            failure.details = json!({"data":data});
            return Err(failure);
        }
        let event = json!({"schema":airship_protocol::SCHEMA,"command":"wait","host":data["host"],"event":{"type":"waiting","host":data["host"],"unit":data["unit"],"until":data["until"],"met":false,"activity":data["activity"],"waited_s":data["waited_s"]}});
        let mut output = io::stdout().lock();
        serde_json::to_writer(&mut output, &event)
            .map_err(|failure| error("internal", failure.to_string()))?;
        output
            .write_all(b"\n")
            .and_then(|()| output.flush())
            .map_err(|failure| error("internal", failure.to_string()))?;
        drop(output);
        previous = data;
        std::thread::sleep(Duration::from_secs(2).min(timeout.saturating_sub(started.elapsed())));
    }
}

fn duration(text: &str) -> Result<Duration, ErrorRecord> {
    let (number, multiplier) = [
        ("ms", 0.001),
        ("s", 1.0),
        ("m", 60.0),
        ("h", 3600.0),
        ("d", 86400.0),
    ]
    .into_iter()
    .find_map(|(suffix, multiplier)| {
        text.trim()
            .strip_suffix(suffix)
            .map(|number| (number, multiplier))
    })
    .unwrap_or((text.trim(), 1.0));
    number
        .trim()
        .parse::<f64>()
        .ok()
        .and_then(|number| Duration::try_from_secs_f64(number * multiplier).ok())
        .ok_or_else(|| error("invalid_value", "invalid wait timeout"))
}

#[cfg(test)]
mod tests;
