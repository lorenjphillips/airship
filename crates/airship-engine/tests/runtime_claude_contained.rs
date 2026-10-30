#[cfg(target_os = "linux")]
#[path = "../../../xtask/src/scenarios/tmux_boundary.rs"]
pub mod boundary;
use airship_engine::runtimes;

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod macos {
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;
    #[cfg(target_os = "macos")]
    use std::process::Child;
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::runtimes;
    use airship_engine::host::{
        process::{NativeProcessInspector, ProcessInspector},
        tmux::{Client, Hosting, Socket},
    };
    use runtimes::{
        LaunchSpec, Runtime,
        claude::{Capabilities, Claude, EffortSource, screen, transcript},
    };
    use serde_json::{Value, json};

    type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
    #[cfg(target_os = "macos")]
    struct OwnedChild(Child);
    #[cfg(target_os = "macos")]
    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    #[cfg(target_os = "macos")]
    struct Scratch(PathBuf);
    #[cfg(target_os = "macos")]
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn wait<T>(mut check: impl FnMut() -> Result<Option<T>>) -> Result<T> {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(value) = check()? {
                return Ok(value);
            }
            if Instant::now() >= deadline {
                return Err("fixture deadline".into());
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires built synthetic runtime and macOS containment"]
    fn claude_fake_tmux_contained() -> Result {
        if let Some(root) = std::env::var_os("AIRSHIP_CLAUDE_FIXTURE") {
            return scenario(PathBuf::from(root));
        }
        let mut token = [0u8; 16];
        getrandom::fill(&mut token)?;
        let scratch = Scratch(
            PathBuf::from("/tmp").join(format!("as-claude-tmux-{:x}", u128::from_le_bytes(token))),
        );
        fs::create_dir(&scratch.0)?;
        let root = fs::canonicalize(&scratch.0)?;
        for path in [
            "home",
            "home/.claude",
            "home/.airship",
            "home/Library/LaunchAgents",
            "run",
            "tmp",
        ] {
            fs::create_dir_all(root.join(path))?;
        }
        let exe = fs::canonicalize(std::env::current_exe()?)?;
        let fake = exe
            .parent()
            .and_then(|p| p.parent())
            .ok_or("missing target directory")?
            .join("airship-fake-runtime");
        if !fake.is_file()
            || !PathBuf::from("/usr/bin/sandbox-exec").is_file()
            || !PathBuf::from("/opt/homebrew/bin/tmux").is_file()
        {
            return Err("PENDING: synthetic binary, tmux or sandbox unavailable".into());
        }
        let quoted = |path: &std::path::Path| -> Result<String> {
            let s = path.to_str().ok_or("UTF-8 path required")?;
            if s.contains(['\n', '\r', '\0']) {
                return Err("invalid path".into());
            }
            Ok(serde_json::to_string(s)?)
        };
        let mut profile = format!(
            "(version 1)\n(deny default)\n(allow file-read* sysctl-read process-info* process-fork)\n(allow signal (target self) (target children))\n(allow file-write* (subpath {}))\n(allow network-bind network-inbound (local unix-socket (subpath {})))\n(allow network-outbound (remote unix-socket (subpath {})))\n(allow pseudo-tty)\n(allow file-read* file-write* file-ioctl (literal \"/dev/ptmx\") (literal \"/dev/tty\") (regex #\"^/dev/ttys[0-9]+$\"))\n",
            quoted(&root)?,
            quoted(&root)?,
            quoted(&root)?
        );
        for executable in [
            &exe,
            &fake,
            &PathBuf::from("/opt/homebrew/bin/tmux"),
            &PathBuf::from("/bin/sh"),
            &PathBuf::from("/bin/bash"),
        ] {
            profile.push_str(&format!(
                "(allow process-exec (literal {}))\n",
                quoted(&fs::canonicalize(executable)?)?
            ));
        }
        profile.push_str(&format!(
            "(deny file-write* (subpath {}))\n",
            quoted(&root.join("home/Library/LaunchAgents"))?
        ));
        let profile_path = root.join("containment.sb");
        fs::write(&profile_path, profile)?;
        let mut child = OwnedChild(
            Command::new("/usr/bin/sandbox-exec")
                .args(["-f"])
                .arg(profile_path)
                .arg(&exe)
                .args([
                    "--ignored",
                    "--exact",
                    "macos::claude_fake_tmux_contained",
                    "--nocapture",
                ])
                .current_dir(root.join("home"))
                .env_clear()
                .env("PATH", "/usr/bin:/bin:/opt/homebrew/bin")
                .env("HOME", root.join("home"))
                .env("TMPDIR", root.join("tmp"))
                .env("TMUX_TMPDIR", root.join("tmp"))
                .env("AIRSHIP_HOME", root.join("home/.airship"))
                .env("CLAUDE_CONFIG_DIR", root.join("home/.claude"))
                .env("AIRSHIP_CLAUDE_FIXTURE", &root)
                .env("AIRSHIP_FAKE_RUNTIME", &fake)
                .env("AIRSHIP_TEST_NO_SERVICES", "1")
                .env("RUST_TEST_THREADS", "2")
                .stdin(Stdio::null())
                .spawn()?,
        );
        let deadline = Instant::now() + Duration::from_secs(55);
        loop {
            if let Some(status) = child.0.try_wait()? {
                assert!(status.success(), "contained scenario failed");
                break;
            }
            if Instant::now() >= deadline {
                return Err("contained scenario timeout".into());
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    use super::boundary;
    #[cfg(target_os = "linux")]
    use boundary::OwnedChild;
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires disposable offline Linux tmux container"]
    fn claude_fake_tmux_contained() -> Result {
        boundary::verify_boundary()?;
        let root = PathBuf::from(
            std::env::var_os("AIRSHIP_CLAUDE_FIXTURE").ok_or("missing disposable fixture")?,
        );
        let root = root.canonicalize()?;
        assert!(
            root.parent() == Some(std::path::Path::new("/tmp"))
                && root
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("as-safe-"))
        );
        scenario(root)
    }
    fn scenario(root: PathBuf) -> Result {
        #[cfg(target_os = "macos")]
        let tmux = PathBuf::from("/opt/homebrew/bin/tmux");
        #[cfg(target_os = "linux")]
        let tmux = root.join("bin/tmux");
        let root = root.canonicalize()?;
        assert_eq!(std::env::var("AIRSHIP_TEST_NO_SERVICES")?, "1");
        assert_eq!(
            PathBuf::from(std::env::var_os("HOME").ok_or("HOME")?).canonicalize()?,
            root.join("home")
        );
        let fake = PathBuf::from(std::env::var_os("AIRSHIP_FAKE_RUNTIME").ok_or("fake path")?);
        let socket = root.join("run/tmux.sock");
        assert!(!socket.exists());
        let environment: BTreeMap<OsString, OsString> = [
            "HOME",
            "PATH",
            "TMPDIR",
            "TMUX_TMPDIR",
            "AIRSHIP_HOME",
            "AIRSHIP_TEST_NO_SERVICES",
        ]
        .iter()
        .filter_map(|k| std::env::var_os(k).map(|v| ((*k).into(), v)))
        .collect();
        let config = root.join("tmux.conf");
        fs::write(
            &config,
            "set -g default-shell /bin/sh\nset -g exit-empty off\n",
        )?;
        let mut server = Command::new(&tmux);
        server
            .arg("-S")
            .arg(&socket)
            .arg("-D")
            .arg("-f")
            .arg(config)
            .current_dir(root.join("home"))
            .env_clear()
            .envs(&environment)
            .stdin(Stdio::null());
        #[cfg(target_os = "linux")]
        let _server = OwnedChild::spawn(&mut server)?;
        #[cfg(target_os = "macos")]
        let _server =
            OwnedChild(server.spawn().map_err(|error| {
                std::io::Error::other(format!("contained tmux spawn: {error}"))
            })?);
        wait(|| Ok(socket.exists().then_some(())))?;
        let managed =
            Client::new(tmux, Socket::Path(socket), environment)?.managed(Hosting::Unregistered);
        let scenario = json!({"fixture_root": root, "runtime": "claude", "session_id": "session-fixture", "receipt": "receipt.json", "transcript": ".claude/projects/fixture/session-fixture.jsonl", "clock": ["2000-01-01T00:00:00Z"], "deadline_ms": 10000, "steps": [{"action": "assistant", "text": "Synthetic transcript λ"}, {"action": "screen", "screen": {"kind": "ready"}}, {"action": "hang"}]});
        let scenario_path = root.join("scenario.json");
        fs::write(&scenario_path, serde_json::to_vec(&scenario)?)?;
        let unit_dir = root.join("home/.airship/units/sample");
        fs::create_dir_all(&unit_dir)?;
        let spec: LaunchSpec = serde_json::from_value(
            json!({"unit": "sample", "cwd": root.join("home"), "unit_dir": unit_dir, "mode": "tui", "model": null, "effort": null, "permission": "ask", "allow": [], "brief": null, "prompt": null, "session_id": "session-fixture", "resume_id": null, "skills_dir": null, "extra_dirs": [], "env": {"AIRSHIP_TEST_NO_SERVICES": "1"}}),
        )?;
        let adapter = Claude {
            capabilities: Capabilities::default(),
            efforts: Vec::new(),
            effort_source: EffortSource::Explicit,
            hook_command: vec!["/fixture/airship".into(), "hook".into(), "claude".into()],
            statusline_settings: json!({}),
        };
        let plan = adapter.launch(&spec)?;
        for (path, content) in plan.files {
            fs::write(path, content)?;
        }
        let argv: Vec<_> = [
            fake.display().to_string(),
            "--scenario".into(),
            scenario_path.display().to_string(),
        ]
        .into_iter()
        .chain(plan.argv.into_iter().skip(1))
        .collect();
        managed.new_session("sample", "launch-fixture", &argv)?;
        assert_eq!(managed.launch_receipt("sample")?, "launch-fixture");
        let pane = wait(|| Ok(managed.read().panes()?.into_iter().next()))?;
        let frame = wait(|| {
            let frame = managed.read().capture(&pane.id, 40, false)?;
            if managed
                .read()
                .panes()?
                .iter()
                .any(|p| p.id == pane.id && p.dead)
            {
                return Err(format!("fake runtime exited: {frame}").into());
            }
            Ok(frame.contains("synthetic session").then_some(frame))
        })?;
        let owned = managed.own(
            &pane.id,
            "sample",
            "launch-fixture",
            NativeProcessInspector.inspect(pane.pid)?.identity,
        )?;
        let observation = screen::observe(
            &screen::PaneEvidence {
                frame: &frame,
                running: true,
                record: None,
                records: &[],
                recent: false,
                now: 1792000000,
            },
            &json!({}),
        );
        assert_eq!(screen::ready_reason(&observation, true), "");
        let path = root.join("home/.claude/projects/fixture/session-fixture.jsonl");
        let mut reader = transcript::Reader::new("session-fixture");
        let batch = reader.read(&path);
        assert!(
            batch
                .events
                .iter()
                .any(|event| event.kind == "assistant" && event.text == "Synthetic transcript λ")
        );
        let receipt: Value = serde_json::from_slice(&fs::read(root.join("receipt.json"))?)?;
        assert_eq!(receipt["env"]["AIRSHIP_LAUNCH"], "launch-fixture");
        assert_eq!(receipt["env"]["AIRSHIP_TEST_NO_SERVICES"], "1");
        managed.kill(&owned)?;
        #[cfg(target_os = "linux")]
        fs::write(root.join("claude-passed"), b"passed")?;
        Ok(())
    }
}
