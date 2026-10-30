#[cfg(target_os = "linux")]
#[path = "../../../xtask/src/scenarios/tmux_boundary.rs"]
pub mod boundary;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod macos {
    use airship_engine::host::{
        process::{NativeProcessInspector, ProcessInspector},
        tmux::{Client, Hosting, Socket},
    };
    use airship_engine::runtimes::{self, codex};
    use codex::{Codex, screen, session, transcript};
    use runtimes::{LaunchSpec, Runtime};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fs;
    use std::path::{Path, PathBuf};
    #[cfg(target_os = "macos")]
    use std::process::Child;
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};
    type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
    #[cfg(target_os = "macos")]
    struct Owned(Child);
    #[cfg(target_os = "macos")]
    impl Drop for Owned {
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
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(value) = check()? {
                return Ok(value);
            }
            if Instant::now() >= end {
                return Err("fixture timeout".into());
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires synthetic binary, tmux and macOS containment"]
    fn codex_fake_tmux_contained() -> Result {
        if let Some(root) = std::env::var_os("AIRSHIP_CODEX_FIXTURE") {
            return scenario(PathBuf::from(root));
        }
        let mut token = [0u8; 16];
        getrandom::fill(&mut token)?;
        let scratch = Scratch(
            Path::new("/tmp").join(format!("as-codex-tmux-{:x}", u128::from_le_bytes(token))),
        );
        fs::create_dir(&scratch.0)?;
        let root = scratch.0.canonicalize()?;
        for dir in [
            "home/.codex",
            "home/.airship",
            "home/Library/LaunchAgents",
            "run",
            "tmp",
        ] {
            fs::create_dir_all(root.join(dir))?;
        }
        let exe = std::env::current_exe()?.canonicalize()?;
        let fake = exe
            .parent()
            .and_then(Path::parent)
            .ok_or("target directory")?
            .join("airship-fake-runtime");
        let tmux = Path::new("/opt/homebrew/bin/tmux");
        let sandbox = Path::new("/usr/bin/sandbox-exec");
        if !fake.is_file()
            || !tmux.is_file()
            || !sandbox.is_file()
            || !Path::new("/opt/homebrew/bin/zstd").is_file()
        {
            return Err("PENDING: missing fake binary, tmux or native containment".into());
        }
        let q = |path: &Path| -> Result<String> {
            Ok(serde_json::to_string(path.to_str().ok_or("UTF-8 path")?)?)
        };
        let mut profile = format!(
            "(version 1)\n(deny default)\n(allow file-read* sysctl-read process-info* process-fork)\n(allow signal (target self) (target children))\n(allow file-write* (subpath {}))\n(allow network-bind network-inbound (local unix-socket (subpath {})))\n(allow network-outbound (remote unix-socket (subpath {})))\n(allow pseudo-tty)\n(allow file-read* file-write* file-ioctl (literal \"/dev/ptmx\") (literal \"/dev/tty\") (regex #\"^/dev/ttys[0-9]+$\"))\n",
            q(&root)?,
            q(&root)?,
            q(&root)?
        );
        for binary in [
            &exe,
            &fake,
            tmux,
            Path::new("/bin/sh"),
            Path::new("/bin/bash"),
            Path::new("/opt/homebrew/bin/zstd"),
        ] {
            profile.push_str(&format!(
                "(allow process-exec (literal {}))\n",
                q(&binary.canonicalize()?)?
            ));
        }
        profile.push_str(&format!(
            "(deny file-write* (subpath {}))\n",
            q(&root.join("home/Library/LaunchAgents"))?
        ));
        let policy = root.join("containment.sb");
        fs::write(&policy, profile)?;
        let mut child = Owned(
            Command::new(sandbox)
                .arg("-f")
                .arg(policy)
                .arg(&exe)
                .args([
                    "--ignored",
                    "--exact",
                    "macos::codex_fake_tmux_contained",
                    "--nocapture",
                ])
                .current_dir(root.join("home"))
                .env_clear()
                .env("PATH", "/usr/bin:/bin:/opt/homebrew/bin")
                .env("HOME", root.join("home"))
                .env("AIRSHIP_HOME", root.join("home/.airship"))
                .env("CODEX_HOME", root.join("home/.codex"))
                .env("TMPDIR", root.join("tmp"))
                .env("TMUX_TMPDIR", root.join("tmp"))
                .env("AIRSHIP_CODEX_FIXTURE", &root)
                .env("AIRSHIP_FAKE_RUNTIME", &fake)
                .env("AIRSHIP_TEST_NO_SERVICES", "1")
                .env("RUST_TEST_THREADS", "2")
                .stdin(Stdio::null())
                .spawn()?,
        );
        let end = Instant::now() + Duration::from_secs(55);
        loop {
            if let Some(status) = child.0.try_wait()? {
                assert!(status.success(), "contained scenario failed");
                return Ok(());
            }
            if Instant::now() >= end {
                return Err("containment timeout".into());
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
    #[cfg(target_os = "linux")]
    use super::boundary;
    #[cfg(target_os = "linux")]
    struct Owned(boundary::OwnedChild);
    #[cfg(target_os = "linux")]
    impl Owned {
        fn spawn(command: &mut Command) -> std::io::Result<Self> {
            Ok(Self(boundary::OwnedChild::spawn(command)?))
        }
    }
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires disposable offline Linux tmux container"]
    fn codex_fake_tmux_contained() -> Result {
        boundary::verify_boundary()?;
        let root = PathBuf::from(
            std::env::var_os("AIRSHIP_CODEX_FIXTURE").ok_or("missing disposable fixture")?,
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
        let fake = PathBuf::from(std::env::var_os("AIRSHIP_FAKE_RUNTIME").ok_or("fake binary")?);
        let environment: BTreeMap<OsString, OsString> = [
            "HOME",
            "PATH",
            "TMPDIR",
            "TMUX_TMPDIR",
            "AIRSHIP_HOME",
            "AIRSHIP_TEST_NO_SERVICES",
        ]
        .into_iter()
        .filter_map(|key| std::env::var_os(key).map(|v| (key.into(), v)))
        .collect();
        let socket = root.join("run/tmux.sock");
        assert!(!socket.exists());
        let config = root.join("tmux.conf");
        fs::write(
            &config,
            "set -g default-shell /bin/sh\nset -g exit-empty off\n",
        )?;
        let mut server_command = Command::new(&tmux);
        server_command
            .arg("-S")
            .arg(&socket)
            .arg("-D")
            .arg("-f")
            .arg(config)
            .current_dir(root.join("home"))
            .env_clear()
            .envs(&environment)
            .stdin(Stdio::null());
        #[cfg(target_os = "macos")]
        let server = Owned(server_command.spawn()?);
        #[cfg(target_os = "linux")]
        let server = Owned::spawn(&mut server_command)?;
        wait(|| Ok(socket.exists().then_some(())))?;
        let managed =
            Client::new(tmux, Socket::Path(socket), environment)?.managed(Hosting::Unregistered);
        let sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let transcript = format!(".codex/sessions/2000/01/01/rollout-time-{sid}.jsonl");
        let scenario = json!({"fixture_root":root,"runtime":"codex","session_id":sid,"receipt":"receipt.json","transcript":transcript,"clock":vec!["2000-01-01T00:00:00Z";8],"deadline_ms":10000,"steps":[{"action":"assistant","text":"Synthetic rollout λ 🛠"},{"action":"screen","screen":{"kind":"ready"}},{"action":"hang"}]});
        let scenario_path = root.join("scenario.json");
        fs::write(&scenario_path, serde_json::to_vec(&scenario)?)?;
        let unit_dir = root.join("home/.airship/units/sample");
        fs::create_dir_all(&unit_dir)?;
        let spec: LaunchSpec = serde_json::from_value(
            json!({"unit":"sample","cwd":root.join("home"),"unit_dir":unit_dir,"mode":"tui","model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,"session_id":null,"resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{"AIRSHIP_TEST_NO_SERVICES":"1"}}),
        )?;
        let plan = Codex::default().launch(&spec)?;
        let argv: Vec<_> = [
            fake.to_string_lossy().into_owned(),
            "--scenario".into(),
            scenario_path.to_string_lossy().into_owned(),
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
        let identity = NativeProcessInspector.inspect(pane.pid)?.identity;
        let owned = managed.own(&pane.id, "sample", "launch-fixture", identity.clone())?;
        let ready = screen::observe(
            &screen::PaneEvidence {
                frame: &frame,
                running: true,
                binding: None,
                rollout: None,
                recent: false,
                now: 946684800,
            },
            &json!({}),
        );
        assert_eq!(screen::ready_reason(&ready, true, &json!({}), false), "");
        let path = root.join("home").join(transcript);
        let mut reader = transcript::Reader::new(sid);
        let batch = reader.read(&path);
        assert!(
            batch
                .events
                .iter()
                .any(|e| e.kind == "assistant" && e.text == "Synthetic rollout λ 🛠")
        );
        let binding = session::Binding {
            launch_id: "launch-fixture".into(),
            pane_id: pane.id.clone(),
            pane_pid: pane.pid,
            runtime: identity,
            cwd: root.join("home"),
        };
        let selected = session::select(
            &root.join("home/.codex"),
            &binding,
            &[session::OpenRollout {
                binding: binding.clone(),
                path,
            }],
        );
        let session::Discovery::Selected(selected) = selected else {
            return Err("fake rollout selection failed".into());
        };
        let bound =
            session::BoundRollout::new(&selected, &binding, &reader).ok_or("coherent rollout")?;
        let observation = screen::observe(
            &screen::PaneEvidence {
                frame: &frame,
                running: true,
                binding: Some(&binding),
                rollout: Some(&bound),
                recent: false,
                now: 946684800,
            },
            &json!({}),
        );
        assert_eq!(observation.session_id.as_deref(), Some(sid));
        assert_eq!(
            screen::ready_reason(&observation, true, &json!({}), false),
            ""
        );
        let receipt: Value = serde_json::from_slice(&fs::read(root.join("receipt.json"))?)?;
        assert_eq!(receipt["env"]["AIRSHIP_LAUNCH"], "launch-fixture");
        assert_eq!(receipt["env"]["AIRSHIP_TEST_NO_SERVICES"], "1");
        compressed_codec(&root)?;
        managed.kill(&owned)?;
        #[cfg(target_os = "linux")]
        fs::write(root.join("codex-passed"), b"passed")?;
        drop(server);
        Ok(())
    }
    fn compressed_codec(root: &Path) -> Result {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("fixtures/runtimes/transcripts/codex.json"))?;
        let case = cases
            .iter()
            .find(|c| c["id"] == "codex/compressed/available")
            .ok_or("codec fixture")?;
        let encoded = case["input_hex"].as_str().ok_or("hex bytes")?;
        let mut bytes = Vec::new();
        for pair in encoded.as_bytes().as_chunks::<2>().0 {
            let pair = std::str::from_utf8(pair)?;
            bytes.push(u8::from_str_radix(pair, 16)?);
        }
        let input = root.join("history.jsonl.zst");
        let output = root.join("history.jsonl");
        fs::write(&input, bytes)?;
        let source =
            transcript::DecodedSource::new(&input, case["session_id"].as_str().ok_or("session")?)?;
        #[cfg(target_os = "macos")]
        let codec_path = "/opt/homebrew/bin/zstd";
        #[cfg(target_os = "linux")]
        let codec_path = "/opt/offline/usr/bin/zstd";
        let mut codec_command = Command::new(codec_path);
        codec_command
            .args(["-q", "-d", "-c", "--"])
            .arg(&input)
            .stdin(Stdio::null())
            .stdout(fs::File::create(&output)?)
            .env("AIRSHIP_TEST_NO_SERVICES", "1");
        #[cfg(target_os = "macos")]
        let mut codec = Owned(codec_command.spawn()?);
        #[cfg(target_os = "linux")]
        let mut codec = Owned::spawn(&mut codec_command)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            #[cfg(target_os = "macos")]
            let status = codec.0.try_wait()?;
            #[cfg(target_os = "linux")]
            let status = codec.0.child.try_wait()?;
            if let Some(status) = status {
                assert!(status.success(), "native codec failed");
                break;
            }
            if Instant::now() >= deadline || fs::metadata(&output)?.len() > 2 * 1048576 {
                return Err("codec deadline or output bound".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
        let mut reader = transcript::Reader::new(case["session_id"].as_str().ok_or("session")?);
        let mut decoded = fs::File::open(output)?;
        let mut events = Vec::new();
        for _ in 0..100 {
            let batch = reader.read_decoded(&source, &mut decoded);
            assert!(batch.bytes_read <= 1048576);
            events.extend(batch.events);
            if !batch.pending {
                break;
            }
        }
        assert_eq!(serde_json::to_value(events)?, case["expected"]["events"]);
        Ok(())
    }
}
