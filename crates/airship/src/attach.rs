use crate::{client, service::error};
use airship_protocol::{ipc::Invocation, public::ErrorRecord};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Write},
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
            let _ = writeln!(io::stderr().lock(), "terminal: {error}");
            std::process::ExitCode::FAILURE
        }
    })
}

struct RawTerminal;
impl Drop for RawTerminal {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
        let _ = io::stdout()
            .lock()
            .write_all(b"\x1b[?2004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1l\x1b>\x1b[?1049l\x1b[?25h\x1b[0m");
    }
}

fn supervisor_attach(paths: airship_engine::paths::Paths, launch: &str) -> io::Result<()> {
    use airship_engine::host::supervisor::{Registry, Request};
    use std::io::Read;
    if !io::stdin().is_terminal() {
        return Err(io::Error::other("attach needs a terminal"));
    }
    let registry = Registry::new(paths);
    registry.receipt(launch)?;
    crossterm::terminal::enable_raw_mode()?;
    let _terminal = RawTerminal;
    io::stdout().lock().write_all(b"\x1b[?1049h")?;
    let (tx, rx) = std::sync::mpsc::sync_channel(16);
    let signal_tx = tx.clone();
    let mut signals = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
        signal_hook::consts::SIGINT,
    ])?;
    std::thread::spawn(move || {
        if signals.forever().next().is_some() {
            let _ = signal_tx.send(Vec::new());
        }
    });
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buffer = [0; 4096];
        loop {
            match stdin.read(&mut buffer) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(Vec::new());
                    break;
                }
                Ok(length) => {
                    if tx.send(buffer[..length].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let mut offset = None;
    let mut size = (0, 0);
    loop {
        let current = crossterm::terminal::size()?;
        let current = (current.0.clamp(1, 500), current.1.clamp(1, 200));
        if current != size {
            registry.request(
                launch,
                Request::Resize {
                    rows: current.1,
                    cols: current.0,
                },
            )?;
            size = current;
            offset = None;
        }
        for bytes in rx.try_iter() {
            if bytes.is_empty() || bytes.contains(&0x1d) {
                return Ok(());
            }
            registry.request(
                launch,
                Request::Input {
                    bytes,
                    paste: false,
                },
            )?;
        }
        let reply = registry.request(launch, Request::Screen { offset })?;
        let mut stdout = io::stdout().lock();
        if reply.reset {
            stdout.write_all(b"\x1b[2J\x1b[H")?;
        }
        stdout.write_all(&reply.bytes)?;
        stdout.flush()?;
        offset = Some(reply.offset);
        if reply.dead {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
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
    )?;
    if dry_run {
        return Ok(plan);
    }
    execute(&plan)
}

const REMOTE_ATTACH_OPTIONS: [&str; 5] = [
    "BatchMode=yes",
    "ConnectTimeout=5",
    "ServerAliveInterval=5",
    "ServerAliveCountMax=3",
    "TCPKeepAlive=yes",
];

const REMOTE_SHARING_OPTIONS: [&str; 3] = [
    "ControlMaster=auto",
    "ControlPath=~/.ssh/airship-%C",
    "ControlPersist=120",
];

fn control_directory(user_home: Option<&Path>) -> bool {
    use std::os::unix::fs::DirBuilderExt;
    let Some(directory) = user_home
        .filter(|home| home.is_absolute())
        .map(|home| home.join(".ssh"))
    else {
        return false;
    };
    if !directory.is_dir()
        && std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)
            .is_err()
    {
        return false;
    }
    let probe = directory.join(format!(".airship-probe-{}", std::process::id()));
    let writable = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    let _ = std::fs::remove_file(&probe);
    writable
}

fn master_usable(alias: &str, answers: &dyn Fn(&[&str]) -> bool) -> bool {
    let control = REMOTE_SHARING_OPTIONS[1];
    if !answers(&["-O", "check", "-o", control, "--", alias]) {
        return true;
    }
    if answers(&[
        "-o",
        "BatchMode=yes",
        "-o",
        "ControlMaster=no",
        "-o",
        control,
        "--",
        alias,
        "true",
    ]) {
        return true;
    }
    answers(&["-O", "exit", "-o", control, "--", alias]);
    false
}

fn ssh_answers(arguments: &[&str]) -> bool {
    use std::process::{Command, Stdio};
    let Ok(mut child) = Command::new("ssh")
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn without_sharing(plan: &Value) -> Value {
    let mut kept = Vec::new();
    let mut values = plan["argv"].as_array().into_iter().flatten().peekable();
    while let Some(value) = values.next() {
        let shared = value == "-o"
            && values.peek().is_some_and(|next| {
                next.as_str()
                    .is_some_and(|option| REMOTE_SHARING_OPTIONS.contains(&option))
            });
        if shared {
            values.next();
        } else {
            kept.push(value.clone());
        }
    }
    json!({"argv":kept,"env":plan["env"]})
}

fn remote_plan(host: &Value, target: &str, nest: bool, shell: bool) -> Result<Value, ErrorRecord> {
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
        "if ! infocmp \"$TERM\" >/dev/null 2>&1; then TERM=xterm-256color; fi; export TERM; exec .airship/bin/airship attach {}",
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
    Ok(
        json!({"argv":["tmux",flag,socket,if same {"switch-client"} else {"attach-session"},"-t",target],"env":{"TMUX":if nest {None}else{current_tmux}}}),
    )
}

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
mod tests {
    use super::*;

    #[test]
    fn attach_plans_switch_attach_nest_and_shell_without_execution() -> Result<(), ErrorRecord> {
        let metadata = json!({"socket":{"path":"/fixture/tmux.sock"},"target":"%4"});
        assert_eq!(
            plan(&metadata, false, None, None)?["argv"],
            json!([
                "tmux",
                "-S",
                "/fixture/tmux.sock",
                "attach-session",
                "-t",
                "%4"
            ])
        );
        assert_eq!(
            plan(&metadata, false, Some("/fixture/tmux.sock,42,0"), None)?["argv"][3],
            "switch-client"
        );
        assert_eq!(
            plan(&metadata, false, Some("/fixture/other.sock,42,0"), None)
                .err()
                .map(|error| error.code),
            Some("nested_attach".into())
        );
        assert!(
            plan(&metadata, true, Some("/fixture/other.sock,42,0"), None)?["env"]["TMUX"].is_null()
        );
        let shell = plan(
            &json!({"shell":true,"cwd":"/fixture/work"}),
            false,
            None,
            Some("/bin/zsh"),
        )?;
        assert_eq!(shell["argv"], json!(["/bin/zsh", "-l"]));
        assert_eq!(shell["cwd"], "/fixture/work");
        assert!(
            shell["env"]
                .as_object()
                .is_some_and(|env| env.values().all(Value::is_null))
        );
        Ok(())
    }

    #[test]
    fn wait_timeout_accepts_units_and_rejects_invalid_numbers() -> Result<(), ErrorRecord> {
        assert_eq!(duration("250ms")?, Duration::from_millis(250));
        assert_eq!(duration("1.5m")?, Duration::from_secs(90));
        for text in ["-1", "NaN", "inf", "1e999", "bad"] {
            assert!(duration(text).is_err());
        }
        Ok(())
    }

    #[test]
    fn remote_attach_quotes_targets_and_preserves_terminal_fallback() -> Result<(), ErrorRecord> {
        let result = remote_plan(&json!({"ssh":"fixture-peer"}), "unit'quoted", true, true)?;
        let argv = result["argv"]
            .as_array()
            .ok_or_else(|| error("internal", "missing argv"))?;
        assert_eq!(argv[0], "ssh");
        assert_eq!(argv[1], "-t");
        let options: Vec<_> = argv[2..argv.len() - 3]
            .chunks(2)
            .map(|pair| (pair[0].as_str(), pair[1].as_str()))
            .collect();
        assert!(options.iter().all(|(flag, _)| *flag == Some("-o")));
        for expected in [
            "BatchMode=yes",
            "ConnectTimeout=5",
            "ServerAliveInterval=5",
            "ServerAliveCountMax=3",
            "TCPKeepAlive=yes",
            "ControlMaster=auto",
            "ControlPath=~/.ssh/airship-%C",
            "ControlPersist=120",
        ] {
            assert!(
                options.iter().any(|(_, value)| *value == Some(expected)),
                "{expected}"
            );
        }
        assert_eq!(argv[argv.len() - 3], "--");
        assert_eq!(argv[argv.len() - 2], "fixture-peer");
        let command = argv[argv.len() - 1].as_str().unwrap_or("");
        assert!(command.contains("infocmp \"$TERM\"") && command.contains("TERM=xterm-256color"));
        assert!(command.ends_with("'unit'\\''quoted' --nest --shell"));
        assert!(remote_plan(&json!({"ssh":"-bad"}), "fixture", false, false).is_err());
        let metadata =
            json!({"socket":{"name":"fixture","resolved":"/fixture/socket/fixture"},"target":"%1"});
        assert!(plan(&metadata, false, Some("/another/socket/fixture,1,0"), None).is_err());
        assert_eq!(
            plan(&metadata, false, Some("/fixture/socket/fixture,1,0"), None)?["argv"][3],
            "switch-client"
        );
        Ok(())
    }

    #[test]
    fn remote_attach_creates_the_control_directory_or_drops_sharing()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "ac-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        std::fs::create_dir(&root)?;
        assert!(control_directory(Some(&root)));
        let mode = std::fs::metadata(root.join(".ssh"))?.permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        assert!(control_directory(Some(&root)));
        std::fs::write(root.join("blocked"), b"")?;
        assert!(!control_directory(Some(&root.join("blocked"))));
        let sealed = root.join("sealed");
        std::fs::create_dir_all(sealed.join(".ssh"))?;
        std::fs::set_permissions(sealed.join(".ssh"), std::fs::Permissions::from_mode(0o500))?;
        assert!(!control_directory(Some(&sealed)));
        std::fs::set_permissions(sealed.join(".ssh"), std::fs::Permissions::from_mode(0o700))?;
        let calls = std::cell::RefCell::new(Vec::new());
        let scripted = |replies: &'static [bool]| {
            calls.borrow_mut().clear();
            master_usable("fixture-peer", &|arguments: &[&str]| {
                let mut calls = calls.borrow_mut();
                calls.push(arguments[..2].join(" "));
                replies[calls.len() - 1]
            })
        };
        assert!(scripted(&[false]));
        assert_eq!(*calls.borrow(), ["-O check"]);
        assert!(scripted(&[true, true]));
        assert!(!scripted(&[true, false, true]));
        assert_eq!(*calls.borrow(), ["-O check", "-o BatchMode=yes", "-O exit"]);
        assert!(!control_directory(None));
        assert!(!control_directory(Some(Path::new("relative"))));
        let Ok(shared) = remote_plan(&json!({"ssh":"fixture-peer"}), "unit", false, false) else {
            return Err("remote plan failed".into());
        };
        let plain = without_sharing(&shared);
        let argv: Vec<_> = plain["argv"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        assert!(!argv.iter().any(|value| value.starts_with("Control")));
        assert_eq!(argv.len(), 2 + 2 * REMOTE_ATTACH_OPTIONS.len() + 3);
        for option in REMOTE_ATTACH_OPTIONS {
            assert!(argv.contains(&option), "{option}");
        }
        assert_eq!(argv[argv.len() - 3..argv.len() - 1], ["--", "fixture-peer"]);
        assert_eq!(
            plain["argv"][argv.len() - 1],
            shared["argv"][argv.len() + 5]
        );
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    fn wait_reply(met: bool) -> Result<Result<Value, ErrorRecord>, Box<dyn std::error::Error>> {
        use airship_protocol::{
            ipc::{self, Message, Record},
            public::Envelope,
        };
        use std::{
            io::Read,
            os::unix::{fs::PermissionsExt, net::UnixListener},
        };
        let root = std::env::temp_dir().join(format!(
            "aw-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        std::fs::create_dir(&root)?;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
        std::fs::create_dir(root.join("run"))?;
        let listener = UnixListener::bind(root.join("run/service.sock"))?;
        listener.set_nonblocking(true)?;
        let server = std::thread::spawn(move || -> io::Result<()> {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(failure)
                        if failure.kind() == io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    Err(failure) => return Err(failure),
                }
            };
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            stream.set_write_timeout(Some(Duration::from_secs(2)))?;
            let receive = |stream: &mut std::os::unix::net::UnixStream| -> io::Result<Message> {
                let mut prefix = [0; 4];
                stream.read_exact(&mut prefix)?;
                let length = u32::from_be_bytes(prefix) as usize;
                if length > ipc::MAX_FRAME_LEN {
                    return Err(io::Error::other("oversized test frame"));
                }
                let mut bytes = vec![0; length];
                stream.read_exact(&mut bytes)?;
                ipc::decode_payload(&bytes)
                    .map(|record| record.message)
                    .map_err(io::Error::other)
            };
            assert!(matches!(receive(&mut stream)?, Message::Hello { .. }));
            let hello = Message::Hello {
                supported_minor: vec![0],
                host_id: "fixture".into(),
                generation: "fixture-generation".into(),
                capabilities: vec![],
                limits: json!({}),
            };
            stream.write_all(&ipc::encode(&Record::new(hello)).map_err(io::Error::other)?)?;
            let Message::Request { id, invocation, .. } = receive(&mut stream)? else {
                return Err(io::Error::other("missing wait request"));
            };
            assert_eq!(invocation.command, airship_protocol::CommandId::Wait);
            let reply = Message::Reply {
                id,
                exit: 0,
                envelope: Envelope::success(
                    "wait",
                    "fixture",
                    json!({"unit":"fixture:unit","host":"fixture","until":"ready","met":met,"activity":if met {"idle"}else{"working"},"waited_s":0}),
                ),
                operation_id: None,
            };
            stream.write_all(&ipc::encode(&Record::new(reply)).map_err(io::Error::other)?)
        });
        let result = wait(
            &root,
            Invocation {
                command: airship_protocol::CommandId::Wait,
                arguments: serde_json::from_value(
                    json!({"target":"unit","until":"ready","timeout":"0"}),
                )?,
                options: Default::default(),
            },
        );
        server
            .join()
            .map_err(|_| io::Error::other("wait fixture server failed"))??;
        std::fs::remove_dir_all(root)?;
        Ok(result)
    }

    #[test]
    fn wait_timeout_keeps_the_last_activity_and_immediate_success_wins()
    -> Result<(), Box<dyn std::error::Error>> {
        let error = wait_reply(false)?.err().ok_or("wait did not time out")?;
        assert_eq!(error.code, "timeout");
        assert_eq!(error.kind.code(), 5);
        assert_eq!(error.details["data"]["met"], false);
        assert_eq!(error.details["data"]["activity"], "working");
        assert_eq!(
            wait_reply(true)?.map_err(|failure| io::Error::other(failure.message))?["met"],
            true
        );
        Ok(())
    }
}
