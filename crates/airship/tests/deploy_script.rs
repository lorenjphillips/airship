use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

type Outcome = Result<(), Box<dyn std::error::Error>>;

const SIGNED_HOST: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/deploy.sh")
}

fn deploy(arguments: &[&str], environment: &[(&str, &str)]) -> std::io::Result<Output> {
    Command::new("/bin/sh")
        .arg(script())
        .args(arguments)
        .envs(environment.iter().copied())
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .output()
}

fn scratch(name: &str) -> std::io::Result<PathBuf> {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("deploy-script-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root)?;
    Ok(root)
}

fn candidate(
    root: &Path,
    name: &str,
    sign: bool,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let home = root.join(name);
    let binary = home.join("bin/airship");
    fs::create_dir_all(home.join("bin"))?;
    fs::write(
        &binary,
        format!("#!/bin/sh\nprintf '{{\"ready\": true, \"build\": \"{name}\"}}\\n'\n"),
    )?;
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))?;
    if sign && SIGNED_HOST {
        let signed = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&binary)
            .stdin(Stdio::null())
            .output()?;
        assert!(
            signed.status.success(),
            "{}",
            String::from_utf8_lossy(&signed.stderr)
        );
    }
    let home = home.to_str().ok_or("temporary path is not text")?;
    let digest = deploy(&["--digest", home], &[])?;
    let digest = String::from_utf8(digest.stdout)?.trim().to_owned();
    assert_eq!(digest.len(), 64, "{digest}");
    Ok((
        binary
            .to_str()
            .ok_or("temporary path is not text")?
            .to_owned(),
        digest,
    ))
}

fn install(source: &str, digest: &str, home: &str) -> std::io::Result<Output> {
    deploy(&["--install", source, digest, home, "0", "5", "1"], &[])
}

const LAUNCHCTL: &str = r#"#!/bin/sh
state=$(dirname "$0")
printf '%s\n' "$1" >>"$state/calls"
case "$1" in
  print)
    [ -e "$state/loaded" ] || exit 113
    printf '\tstate = running\n\tpid = %s\n' "$(cat "$state/loaded")"
    ;;
  bootout)
    if [ -e "$state/stuck" ]; then
      printf 'Boot-out failed: synthetic\n' >&2
      exit 5
    fi
    rm -f "$state/loaded"
    ;;
  bootstrap)
    if [ -e "$state/hold" ]; then
      : >"$state/held"
      tries=0
      while [ -e "$state/hold" ] && [ "$tries" -lt 100 ]; do
        sleep 0.1
        tries=$((tries + 1))
      done
      exit 5
    fi
    [ ! -e "$state/deny" ] || exit 5
    [ ! -e "$state/loaded" ] || exit 5
    printf 200 >"$state/loaded"
    [ ! -e "$state/race" ] || exit 5
    ;;
  kickstart) exit 113 ;;
esac
"#;

struct Launchd {
    root: PathBuf,
    state: PathBuf,
    home: String,
    installed: PathBuf,
}

impl Launchd {
    fn new(name: &str, registered: bool) -> Result<Self, Box<dyn std::error::Error>> {
        let root = scratch(name)?;
        let state = root.join("launchd");
        fs::create_dir_all(&state)?;
        fs::write(state.join("launchctl"), LAUNCHCTL)?;
        fs::set_permissions(state.join("launchctl"), fs::Permissions::from_mode(0o755))?;
        if registered {
            let agents = root.join("Library/LaunchAgents");
            fs::create_dir_all(&agents)?;
            fs::write(agents.join("party.airship.service.plist"), "<plist/>\n")?;
            fs::write(state.join("loaded"), "100")?;
        }
        let home = root.join("home");
        Ok(Self {
            installed: home.join("bin/airship"),
            home: home
                .to_str()
                .ok_or("temporary path is not text")?
                .to_owned(),
            root,
            state,
        })
    }

    fn command(&self, source: &str, digest: &str, timeout: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command
            .arg(script())
            .args(["--install", source, digest, &self.home, "0", timeout, "1"])
            .env("HOME", &self.root)
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .env("DEPLOY_TEST_LAUNCHCTL", self.state.join("launchctl"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn calls(&self) -> std::io::Result<Vec<String>> {
        let calls = fs::read_to_string(self.state.join("calls"))?;
        fs::remove_file(self.state.join("calls"))?;
        Ok(calls.lines().map(str::to_owned).collect())
    }

    fn loaded(&self) -> bool {
        self.state.join("loaded").exists()
    }
}

#[test]
fn dry_run_describes_signature_check_and_fresh_registration() -> Outcome {
    let output = deploy(
        &[],
        &[("DEPLOY_DRY_RUN", "1"), ("DEPLOY_HOSTS", "builder.example")],
    )?;
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout)?;
    let hosts: Vec<_> = text.lines().skip(1).collect();
    assert_eq!(hosts.len(), 2, "{text}");
    assert!(hosts[0].starts_with("local: dry run;"), "{text}");
    assert!(hosts[1].starts_with("builder.example: dry run;"), "{text}");
    for line in hosts {
        assert!(
            line.contains("/usr/bin/codesign --verify --strict"),
            "{line}"
        );
        assert!(line.contains("save airship.prev and atomic mv"), "{line}");
        assert!(
            line.contains("/bin/launchctl bootout gui/<uid>/party.airship.service"),
            "{line}"
        );
        assert!(line.contains("bootstrap gui/<uid>"), "{line}");
        assert!(!line.contains("kickstart -k"), "{line}");
    }
    Ok(())
}

#[test]
fn install_replaces_binary_and_keeps_previous() -> Outcome {
    let root = scratch("replace")?;
    let home = root.join("home");
    let installed = home.join("bin/airship");
    let home = home.to_str().ok_or("temporary path is not text")?;
    let (first, first_digest) = candidate(&root, "first", true)?;
    let (second, second_digest) = candidate(&root, "second", true)?;

    let output = install(&first, &first_digest, home)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!("installed (restart disabled); sha256={first_digest}; ready\n")
    );
    assert!(!installed.with_extension("prev").exists());

    let output = install(&second, &second_digest, home)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&installed)?, fs::read(&second)?);
    assert_eq!(
        fs::read(installed.with_extension("prev"))?,
        fs::read(&first)?
    );

    let output = install(&second, &second_digest, home)?;
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!("unchanged; sha256={second_digest}; ready\n")
    );
    assert_eq!(
        fs::read(installed.with_extension("prev"))?,
        fs::read(&first)?
    );
    let leftovers: Vec<_> = fs::read_dir(home.to_owned() + "/bin")?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(".deploy."))
        .collect();
    assert!(leftovers.is_empty());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn install_refuses_binary_without_valid_signature() -> Outcome {
    if !SIGNED_HOST {
        return Ok(());
    }
    let root = scratch("unsigned")?;
    let home = root.join("home");
    let installed = home.join("bin/airship");
    let home = home.to_str().ok_or("temporary path is not text")?;
    let (first, first_digest) = candidate(&root, "first", true)?;
    let (unsigned, unsigned_digest) = candidate(&root, "unsigned", false)?;
    assert!(install(&first, &first_digest, home)?.status.success());

    let output = install(&unsigned, &unsigned_digest, home)?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("no valid code signature; installed binary left in place"),
        "{stderr}"
    );
    assert_eq!(fs::read(&installed)?, fs::read(&first)?);
    assert!(!installed.with_extension("prev").exists());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn restart_registers_the_service_again() -> Outcome {
    let launchd = Launchd::new("register", true)?;
    let (first, first_digest) = candidate(&launchd.root, "first", true)?;

    let output = launchd.command(&first, &first_digest, "5").output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!("installed; sha256={first_digest}; ready\n")
    );
    assert_eq!(
        launchd.calls()?,
        ["print", "enable", "bootout", "bootstrap"]
    );
    assert!(launchd.loaded());

    let output = launchd.command(&first, &first_digest, "5").output()?;
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!("unchanged; sha256={first_digest}; ready\n")
    );
    assert_eq!(launchd.calls()?, ["print"]);
    fs::remove_dir_all(&launchd.root)?;
    Ok(())
}

#[test]
fn missing_registration_fails_before_the_binary_is_replaced() -> Outcome {
    let launchd = Launchd::new("unregistered", false)?;
    let (first, first_digest) = candidate(&launchd.root, "first", true)?;
    let (second, second_digest) = candidate(&launchd.root, "second", true)?;
    assert!(
        install(&first, &first_digest, &launchd.home)?
            .status
            .success()
    );

    let output = launchd.command(&second, &second_digest, "5").output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("party.airship.service.plist is missing; installed binary left in place"),
        "{stderr}"
    );
    assert_eq!(fs::read(&launchd.installed)?, fs::read(&first)?);
    assert!(!launchd.installed.with_extension("prev").exists());
    assert!(!launchd.state.join("calls").exists());
    fs::remove_dir_all(&launchd.root)?;
    Ok(())
}

#[test]
fn failed_registration_is_repaired_by_the_next_deploy() -> Outcome {
    let launchd = Launchd::new("repair", true)?;
    let (first, first_digest) = candidate(&launchd.root, "first", true)?;
    fs::write(launchd.state.join("deny"), "")?;

    let output = launchd.command(&first, &first_digest, "1").output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("Service could not be registered again within 1s."),
        "{stderr}"
    );
    assert!(
        stderr.contains("Service is left unregistered; run deploy again to register it."),
        "{stderr}"
    );
    assert_eq!(fs::read(&launchd.installed)?, fs::read(&first)?);
    assert!(!launchd.loaded());
    launchd.calls()?;

    fs::remove_file(launchd.state.join("deny"))?;
    let output = launchd.command(&first, &first_digest, "5").output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!("unchanged (service registered again); sha256={first_digest}; ready\n")
    );
    assert_eq!(
        launchd.calls()?,
        ["print", "print", "enable", "bootout", "bootstrap"]
    );
    assert!(launchd.loaded());
    fs::remove_dir_all(&launchd.root)?;
    Ok(())
}

#[test]
fn a_job_loaded_by_someone_else_counts_as_registered() -> Outcome {
    let launchd = Launchd::new("race", true)?;
    let (first, first_digest) = candidate(&launchd.root, "first", true)?;
    fs::write(launchd.state.join("race"), "")?;

    let output = launchd.command(&first, &first_digest, "5").output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        launchd.calls()?,
        ["print", "enable", "bootout", "bootstrap", "print"]
    );
    assert!(launchd.loaded());
    fs::remove_dir_all(&launchd.root)?;
    Ok(())
}

#[test]
fn a_previous_service_that_never_stops_is_reported() -> Outcome {
    let launchd = Launchd::new("stuck", true)?;
    let (first, first_digest) = candidate(&launchd.root, "first", true)?;
    fs::write(launchd.state.join("stuck"), "")?;

    let output = launchd.command(&first, &first_digest, "1").output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    for expected in [
        "Boot-out failed: synthetic",
        "The previous service (pid 100) is still running after 1s.",
    ] {
        assert!(stderr.contains(expected), "{stderr}");
    }
    assert!(!stderr.contains("left unregistered"), "{stderr}");
    fs::remove_dir_all(&launchd.root)?;
    Ok(())
}

#[test]
fn interrupted_registration_is_restored_on_exit() -> Outcome {
    let launchd = Launchd::new("interrupt", true)?;
    let (first, first_digest) = candidate(&launchd.root, "first", true)?;
    fs::write(launchd.state.join("hold"), "")?;

    let child = launchd.command(&first, &first_digest, "30").spawn()?;
    let waited = Instant::now();
    while !launchd.state.join("held").exists() {
        assert!(waited.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(20));
    }
    assert!(!launchd.loaded());
    let signalled = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .stdin(Stdio::null())
        .status()?;
    assert!(signalled.success());
    fs::remove_file(launchd.state.join("hold"))?;

    let output = child.wait_with_output()?;
    assert!(!output.status.success());
    assert_eq!(
        launchd.calls()?,
        ["print", "enable", "bootout", "bootstrap", "bootstrap"]
    );
    assert!(launchd.loaded());
    assert_eq!(String::from_utf8(output.stderr)?, "");
    fs::remove_dir_all(&launchd.root)?;
    Ok(())
}
