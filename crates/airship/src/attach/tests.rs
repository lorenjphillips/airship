use super::*;
use std::os::unix::net::UnixStream;

#[test]
fn attach_plans_switch_attach_nest_and_shell_without_execution() -> Result<(), ErrorRecord> {
    let metadata = json!({"socket":{"path":"/fixture/tmux.sock"},"target":"%4"});
    assert_eq!(
        plan(&metadata, false, None, None, false)?["argv"],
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
        plan(
            &metadata,
            false,
            Some("/fixture/tmux.sock,42,0"),
            None,
            true
        )?["argv"][3],
        "switch-client"
    );
    assert_eq!(
        plan(
            &metadata,
            false,
            Some("/fixture/other.sock,42,0"),
            None,
            false
        )
        .err()
        .map(|error| error.code),
        Some("nested_attach".into())
    );
    assert!(
        plan(
            &metadata,
            true,
            Some("/fixture/other.sock,42,0"),
            None,
            false
        )?["env"]["TMUX"]
            .is_null()
    );
    let shell = plan(
        &json!({"shell":true,"cwd":"/fixture/work"}),
        false,
        None,
        Some("/bin/zsh"),
        true,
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
fn app_attach_enables_mouse_and_hides_status_until_the_last_client_leaves()
-> Result<(), ErrorRecord> {
    let metadata = json!({"socket":{"path":"/fixture/tmux.sock"},"target":"%4"});
    assert_eq!(
        plan(&metadata, false, None, None, true)?["argv"],
        json!([
            "tmux",
            "-S",
            "/fixture/tmux.sock",
            "set-option",
            "-t",
            "%4",
            "status",
            "off",
            ";",
            "if-shell",
            "-F",
            "-t",
            "%4",
            "#{==:#{mouse},0}",
            "set-option -oq -t '%4' mouse on ; set-option -F -t '%4' @airship-mouse '#{?mouse,inherit,off}' ; set-option -t '%4' mouse on",
            ";",
            "set-hook",
            "-t",
            "%4",
            "client-detached",
            RESTORE_SESSION,
            ";",
            "attach-session",
            "-t",
            "%4"
        ])
    );
    let remote = remote_plan(&json!({"ssh":"fixture-peer"}), "unit", false, false, true)?;
    let command = remote["argv"]
        .as_array()
        .and_then(|argv| argv.last())
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        command.ends_with("export AIRSHIP_CLIENT=app; exec .airship/bin/airship attach 'unit'")
    );
    Ok(())
}

#[test]
fn app_mouse_is_scoped_to_one_session_and_restores_its_override()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("as-mouse-{}", std::process::id()));
    std::fs::create_dir(&root)?;
    let socket = root.join("s");
    let tmux = |args: &[&str]| -> io::Result<String> {
        let output = Command::new("tmux")
            .arg("-S")
            .arg(&socket)
            .args(["-f", "/dev/null"])
            .args(args)
            .env("HOME", &root)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .stdin(std::process::Stdio::null())
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(
                String::from_utf8_lossy(&output.stderr).into_owned(),
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    match tmux(&["new-session", "-d", "-s", "chosen", "sleep 30"]) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            std::fs::remove_dir(&root)?;
            return Ok(());
        }
        result => result?,
    };
    tmux(&["new-session", "-d", "-s", "other", "sleep 30"])?;
    let metadata = json!({"socket":{"path":socket},"target":"chosen:0"});
    let plan = plan(&metadata, false, None, None, true).map_err(|e| e.message)?;
    let argv: Vec<String> = serde_json::from_value(plan["argv"].clone())?;
    let setup: Vec<_> = argv[3..argv.len() - 4].iter().map(String::as_str).collect();
    for (global, local) in [("off", ""), ("on", "off"), ("off", "on")] {
        tmux(&["set-option", "-g", "mouse", global])?;
        if !local.is_empty() {
            tmux(&["set-option", "-t", "chosen", "mouse", local])?;
        }
        tmux(&setup)?;
        tmux(&setup)?;
        assert_eq!(
            tmux(&["show-options", "-v", "-t", "chosen", "mouse"])?,
            "on"
        );
        assert_eq!(tmux(&["show-options", "-t", "other"])?, "");
        tmux(&["set-hook", "-R", "-t", "chosen", "client-detached"])?;
        assert_eq!(
            tmux(&["show-options", "-v", "-t", "chosen", "mouse"])?,
            local
        );
        assert_eq!(
            tmux(&["show-options", "-qv", "-t", "chosen", "@airship-mouse"])?,
            ""
        );
    }
    tmux(&["kill-server"])?;
    std::fs::remove_dir_all(root)?;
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
    let result = remote_plan(
        &json!({"ssh":"fixture-peer"}),
        "unit'quoted",
        true,
        true,
        false,
    )?;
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
    assert!(remote_plan(&json!({"ssh":"-bad"}), "fixture", false, false, false).is_err());
    let metadata =
        json!({"socket":{"name":"fixture","resolved":"/fixture/socket/fixture"},"target":"%1"});
    assert!(
        plan(
            &metadata,
            false,
            Some("/another/socket/fixture,1,0"),
            None,
            false
        )
        .is_err()
    );
    assert_eq!(
        plan(
            &metadata,
            false,
            Some("/fixture/socket/fixture,1,0"),
            None,
            false
        )?["argv"][3],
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
    let Ok(shared) = remote_plan(&json!({"ssh":"fixture-peer"}), "unit", false, false, false)
    else {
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
                    if failure.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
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

fn frame(bytes: &[u8], dead: bool) -> AttachEvent {
    AttachEvent::Frame(Ok(Reply {
        bytes: bytes.to_vec(),
        dead,
        ..Reply::default()
    }))
}

fn rendered(mut peer: UnixStream) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut peer, &mut bytes)?;
    Ok(bytes)
}

#[tokio::test(start_paused = true)]
async fn streamed_attach_wakes_on_keys_resize_and_final_output_without_polling() -> io::Result<()> {
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let (output, peer) = UnixStream::pair()?;
    let mut sent = Vec::new();
    let mut received = Vec::new();
    let size = std::cell::Cell::new((24, 80));
    let mut sizes = Vec::new();
    let events = async {
        let mut seed = 301_u32;
        for key in 0..64 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            tokio::time::sleep(Duration::from_millis(1 + u64::from(seed % 47))).await;
            let byte = if key % 2 == 0 { b'X' } else { b'Z' };
            sent.push((byte, tokio::time::Instant::now()));
            assert!(tx.send(AttachEvent::Input(vec![byte])).await.is_ok());
            assert!(tx.send(frame(&[byte], false)).await.is_ok());
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        size.set((31, 91));
        assert!(tx.send(AttachEvent::Resize).await.is_ok());
        assert!(tx.send(frame(b"done", true)).await.is_ok());
    };
    let drive = drive_attach(
        rx,
        Reply {
            following: true,
            ..Reply::default()
        },
        None,
        size.get(),
        || Ok(size.get()),
        |request| {
            match request {
                Request::Input {
                    bytes,
                    paste: false,
                } => received.push((bytes[0], tokio::time::Instant::now())),
                Request::Resize { rows, cols } => sizes.push((rows, cols)),
                _ => return Err(io::Error::other("unexpected request")),
            }
            Ok(Reply::default())
        },
        output,
    );
    let (result, ()) = tokio::join!(drive, events);
    result?;
    assert_eq!(sent, received);
    assert_eq!(sizes, [(31, 91)]);
    assert_eq!(
        rendered(peer)?,
        [b"XZ".repeat(32), b"done".to_vec()].concat()
    );
    Ok(())
}

async fn fail_before_exit(event: AttachEvent, output: UnixStream) -> io::Result<()> {
    let (tx, rx) = tokio::sync::mpsc::channel(3);
    let resize = matches!(event, AttachEvent::Resize);
    for event in [event, AttachEvent::Input(vec![b'x']), frame(b"last", true)] {
        assert!(tx.try_send(event).is_ok());
    }
    let mut requests = 0;
    let mut sizes = [(24, 80), (31, 91)].into_iter();
    let result = drive_attach(
        rx,
        Reply {
            following: true,
            ..Reply::default()
        },
        None,
        (24, 80),
        || Ok(sizes.next().unwrap_or((31, 91))),
        |request| {
            requests += 1;
            assert_eq!(matches!(request, Request::Resize { .. }), resize);
            Err(io::ErrorKind::BrokenPipe.into())
        },
        output,
    )
    .await;
    assert_eq!(
        result.err().map(|e| e.kind()),
        Some(io::ErrorKind::BrokenPipe)
    );
    assert_eq!(requests, 1);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn failed_input_or_resize_renders_pending_exit_without_replay() -> io::Result<()> {
    for event in [AttachEvent::Input(vec![b'x']), AttachEvent::Resize] {
        let (output, peer) = UnixStream::pair()?;
        fail_before_exit(event, output).await?;
        assert_eq!(rendered(peer)?, b"last");
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn stalled_output_cannot_extend_uncertain_input_drain() -> io::Result<()> {
    let (mut output, _peer) = UnixStream::pair()?;
    output.set_nonblocking(true)?;
    while let Ok(1..) = output.write(&[0; 4096]) {}
    output.set_nonblocking(false)?;
    output.set_write_timeout(Some(Duration::from_secs(1)))?;
    let start = tokio::time::Instant::now();
    fail_before_exit(AttachEvent::Input(vec![b'x']), output.try_clone()?).await?;
    assert_eq!(start.elapsed(), Duration::from_millis(250));
    assert!(!rustix::fs::fcntl_getfl(output)?.contains(rustix::fs::OFlags::NONBLOCK));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn one_shot_fallback_paces_idle_reads_and_preserves_history() -> io::Result<()> {
    let (_tx, rx) = tokio::sync::mpsc::channel(1);
    let start = tokio::time::Instant::now();
    let (output, peer) = UnixStream::pair()?;
    drive_attach(
        rx,
        Reply {
            offset: 5,
            history: 2,
            ..Reply::default()
        },
        Some(0),
        (24, 80),
        || Ok((24, 80)),
        |request| {
            assert!(matches!(
                request,
                Request::Screen {
                    offset: Some(5),
                    history: Some(2)
                }
            ));
            Ok(Reply {
                bytes: b"end".to_vec(),
                dead: true,
                ..Reply::default()
            })
        },
        output,
    )
    .await?;
    assert!(start.elapsed() >= Duration::from_millis(30));
    assert_eq!(rendered(peer)?, b"end");
    Ok(())
}
