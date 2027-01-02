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
    if [ -e "$state/respawn" ]; then
      rm -f "$state/respawn"
      printf 150 >"$state/loaded"
      exit 5
    fi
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
    [ ! -e "$state/idle" ] || : >"$state/loaded"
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

    fn pending(&self) -> bool {
        self.installed.with_extension("restart-pending").exists()
    }

    fn deploy(&self, source: &str, digest: &str) -> Result<String, Box<dyn std::error::Error>> {
        let output = self.command(source, digest, "5").output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    }

    fn loaded(&self) -> bool {
        self.state.join("loaded").exists()
    }
}

const READER: &str = r#"#!/bin/sh
set -eu
[ -z "${AIRSHIP_UNIT-}${AIRSHIP_UNIT_ID-}${AIRSHIP_UNIT_DIR-}${AIRSHIP_CALLER-}${AIRSHIP_LAUNCH-}${AIRSHIP_JSON-}${TMUX-}${TMUX_PANE-}" ] || exit 9
[ "$0" = "$AIRSHIP_HOME/bin/airship" ] || exit 10
if [ -f "$HOME/hang" ] && [ "$*" = "$(cat "$HOME/hang")" ]; then
  sleep 15 &
  printf '%s\n' "$!" >"$HOME/child"
  wait
fi
case "$*" in
  'move ls --active --json') list=active ;;
  'move ls --attention --json') list=attention ;;
  'lane ls --json') list=lanes ;;
  'move ls --active'|'move ls --attention') cat "$HOME/listing"; exit ;;
  *) exit 11 ;;
esac
if [ -f "$HOME/$list" ]; then
  cat "$HOME/$list"
  [ ! -f "$HOME/fail" ]
  exit
fi
case "$1" in
  move) data='{"moves":[]}' ;;
  lane) data='{"units":[{"id":"box:resting","phase":"live","activity":"idle","title":"\"status\":\"working\"","lane":{"status":"idle"}}]}' ;;
esac
printf '{"schema":"airship/v1","command":"%s ls","host":"box","ok":true,"data":%s,"warnings":[]}\n' "$1" "$data"
"#;

fn executable(path: &Path, body: &str) -> std::io::Result<()> {
    fs::write(path, body)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

fn reader(home: &Path) -> std::io::Result<PathBuf> {
    let bin = home.join(".airship/bin");
    fs::create_dir_all(&bin)?;
    let installed = bin.join("airship");
    executable(&installed, READER)?;
    Ok(installed)
}

fn preflight(root: &Path) -> std::io::Result<Command> {
    executable(&root.join("cargo"), "#!/bin/sh\n: >\"$HOME/built\"\n")?;
    executable(
        &root.join("ssh"),
        r#"#!/bin/sh
while [ "$1" = -o ]; do shift 2; done
case "$2" in '/bin/sh -s -- --preflight '*) ;; *) exit 1 ;; esac
export HOME="$HOME/$1"
[ ! -f "$HOME/disconnected" ] || exit 255
if [ -f "$HOME/stall-ssh" ]; then
  sleep 15 &
  printf '%s\n' "$!" >"$HOME/child"
  wait
fi
exec /bin/sh -c "$2"
"#,
    )?;
    let mut command = Command::new("/bin/sh");
    command
        .arg(script())
        .env_clear()
        .env("HOME", root)
        .env("PATH", "/usr/bin:/bin")
        .env("CARGO", root.join("cargo"))
        .env("CARGO_TARGET_DIR", root)
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .env("DEPLOY_TEST_SSH", root.join("ssh"))
        .stdin(Stdio::null());
    for key in [
        "AIRSHIP_UNIT",
        "AIRSHIP_UNIT_ID",
        "AIRSHIP_UNIT_DIR",
        "AIRSHIP_CALLER",
        "AIRSHIP_LAUNCH",
        "AIRSHIP_JSON",
        "TMUX",
        "TMUX_PANE",
    ] {
        command.env(key, "1");
    }
    Ok(command)
}

fn build_fixture(root: &Path) -> Outcome {
    let (source, _) = candidate(root, "fast", true)?;
    fs::rename(source, root.join("fast/airship"))?;
    Ok(())
}

fn reply(command: &str, data: serde_json::Value) -> String {
    serde_json::json!({"schema":"airship/v1","command":command,"host":"box","ok":true,"data":data,"warnings":[]}).to_string()
}

#[test]
fn dry_run_checks_each_destination_without_installing() -> Outcome {
    let root = scratch("dry")?;
    let remote = root.join("builder.example");
    let installed = reader(&remote)?;
    let mut command = preflight(&root)?;
    command
        .env("DEPLOY_DRY_RUN", "1")
        .env("DEPLOY_HOSTS", "builder.example");
    let output = command.output()?;
    assert!(output.status.success(), "{output:?}");
    let plan = String::from_utf8(output.stdout)?;
    for host in ["local", "builder.example"] {
        let line = plan
            .lines()
            .find(|line| line.starts_with(host))
            .ok_or("missing host")?;
        for action in [
            "/usr/bin/codesign",
            "airship.prev",
            "/bin/launchctl",
            "bootout",
            "bootstrap",
        ] {
            assert!(line.contains(action), "{line}");
        }
    }
    fs::write(remote.join("active"), "invalid")?;
    assert!(!command.output()?.status.success());
    assert!(!root.join("built").exists());
    assert!(!root.join(".airship").exists());
    assert_eq!(fs::read_to_string(installed)?, READER);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn moves_block_before_build_across_all_hosts() -> Outcome {
    let root = scratch("moves")?;
    build_fixture(&root)?;
    let local = reader(&root)?;
    let remote = root.join("builder.example");
    let other = reader(&remote)?;
    let local_move = root.join("active");
    fs::write(
        &local_move,
        reply(
            "move ls",
            serde_json::json!({"moves":[{"id":"moving-one"}]}),
        ),
    )?;
    fs::write(root.join("listing"), "unit-one")?;
    fs::write(
        remote.join("attention"),
        reply(
            "move ls",
            serde_json::json!({"moves":[{"id":"frozen-two"}]}),
        ),
    )?;
    fs::write(remote.join("listing"), "unit-two")?;

    let mut command = preflight(&root)?;
    command
        .env("DEPLOY_HOSTS", "builder.example")
        .env("DEPLOY_SKIP_RESTART", "1");
    for both in [true, false] {
        if !both {
            fs::remove_file(&local_move)?;
        }
        let output = command.output()?;
        assert!(!output.status.success());
        let report = String::from_utf8(output.stderr)?;
        assert_eq!(report.contains("unit-one"), both, "{report}");
        assert!(
            report.contains("builder.example")
                && report.contains("unit-two")
                && report.contains("frozen-two"),
            "{report}"
        );
        assert!(!root.join("built").exists());
        assert_eq!(fs::read_to_string(&local)?, READER);
        assert_eq!(fs::read_to_string(&other)?, READER);
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn local_move_requires_its_own_override_even_in_dry_run() -> Outcome {
    let root = scratch("local-move")?;
    build_fixture(&root)?;
    let installed = reader(&root)?;
    fs::write(
        root.join("active"),
        reply(
            "move ls",
            serde_json::json!({"moves":[{"id":"moving-one"}]}),
        ),
    )?;
    fs::write(root.join("listing"), "unit-one")?;
    let mut command = preflight(&root)?;
    command.env("DEPLOY_ALLOW_WORKING_LANES", "1");
    for dry in ["1", "0"] {
        let output = command.env("DEPLOY_DRY_RUN", dry).output()?;
        assert!(!output.status.success());
        assert!(String::from_utf8(output.stderr)?.contains("moving-one"));
        assert!(!root.join("built").exists());
        assert_eq!(fs::read_to_string(&installed)?, READER);
    }
    let output = command.env("DEPLOY_ALLOW_MOVES", "1").output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8(output.stderr)?.contains("unit-one"));
    assert_eq!(fs::read(installed)?, fs::read(root.join("fast/airship"))?);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn working_lane_with_merge_conflict_blocks_restart() -> Outcome {
    let root = scratch("lanes")?;
    build_fixture(&root)?;
    let installed = reader(&root)?;
    fs::write(
        root.join("lanes"),
        reply(
            "lane ls",
            serde_json::json!({"units":[
                {"id":"box:resting","phase":"live","activity":"idle"},
                {"id":"box:building","phase":"live","activity":"working","lane":{"status":"merge_conflict"}}
            ]}),
        ),
    )?;
    for switch in [
        None,
        Some("DEPLOY_SKIP_RESTART"),
        Some("DEPLOY_ALLOW_WORKING_LANES"),
    ] {
        let mut command = preflight(&root)?;
        command.env("DEPLOY_ALLOW_MOVES", "1");
        if let Some(key) = switch {
            reader(&root)?;
            command.env(key, "1");
        }
        let output = command.output()?;
        assert_eq!(output.status.success(), switch.is_some(), "{output:?}");
        if switch.is_some() {
            assert_eq!(fs::read(&installed)?, fs::read(root.join("fast/airship"))?);
        } else {
            assert!(!root.join("built").exists());
            assert_eq!(fs::read_to_string(&installed)?, READER);
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

fn refused(command: &mut Command, root: &Path) -> Outcome {
    let output = command.output()?;
    assert!(!output.status.success(), "{output:?}");
    assert!(!root.join("built").exists(), "{output:?}");
    assert_eq!(
        fs::read_to_string(root.join(".airship/bin/airship"))?,
        READER
    );
    Ok(())
}

#[test]
fn lane_activity_uses_only_unit_fields() -> Outcome {
    let root = scratch("unit-fields")?;
    build_fixture(&root)?;
    let installed = reader(&root)?;
    let lanes = root.join("lanes");
    let mut command = preflight(&root)?;
    for activity in ["future", "working"] {
        fs::write(
            &lanes,
            reply(
                "lane ls",
                serde_json::json!({"units":[{
                    "id":"box:busy","phase":"live","activity":activity,
                    "z":{"phase":"history","activity":"idle"}
                }]}),
            ),
        )?;
        refused(&mut command, &root)?;
    }
    fs::write(
        &lanes,
        reply(
            "lane ls",
            serde_json::json!({"units":[
                {"id":"box:rest","phase":"live","activity":"idle","lane":{"status":"future"},
                 "z":{"activity":"working"}},
                {"id":"box:old","phase":"history","activity":"working","z":{"phase":"live"}}
            ]}),
        ),
    )?;
    let output = command.output()?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read(installed)?, fs::read(root.join("fast/airship"))?);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn lane_tags_accept_delete_and_escaped_controls() -> Outcome {
    let root = scratch("tags")?;
    build_fixture(&root)?;
    let installed = reader(&root)?;
    fs::write(
        root.join("lanes"),
        reply(
            "lane ls",
            serde_json::json!({"units":[
                {"id":"box:one","phase":"live","activity":"shell","tag":"a\u{7f}"},
                {"id":"box:two","phase":"live","activity":"done","tag":"b\u{1b}"}
            ]}),
        ),
    )?;
    let output = preflight(&root)?.output()?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read(installed)?, fs::read(root.join("fast/airship"))?);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn failed_or_unexpected_reads_are_not_clearance() -> Outcome {
    let root = scratch("unchecked")?;
    build_fixture(&root)?;
    let installed = reader(&root)?;
    let mut command = preflight(&root)?;
    let clear = reply("move ls", serde_json::json!({"moves":[]}));
    fs::write(root.join("attention"), &clear)?;
    fs::write(root.join("fail"), "")?;
    refused(&mut command, &root)?;
    fs::remove_file(root.join("fail"))?;
    for bad in [
        clear.replace("true", "false"),
        clear.replace("moves", "units"),
        clear.replace(r#""moves":[]"#, r#""moves":null"#),
        clear.replace(r#""warnings":[]"#, r#""warnings":null"#),
        clear.replace("move ls", "lane ls"),
        clear.replace(
            r#""moves":[]"#,
            r#""moves":[],"mo\u0076es":[{"id":"busy"}]"#,
        ),
        clear.replace("box", "b\u{1b}ox"),
        clear.replacen('{', r#"{"error":{"code":"failed"},"#, 1),
        clear[..clear.len() - 1].to_owned(),
        format!("{clear} garbage"),
        String::new(),
    ] {
        fs::write(root.join("attention"), bad)?;
        refused(&mut command, &root)?;
    }
    command.env("DEPLOY_ALLOW_MOVES", "1");
    fs::write(
        root.join("lanes"),
        reply(
            "lane ls",
            serde_json::json!({"units":[{"id":"box:unknown"}]}),
        ),
    )?;
    refused(&mut command, &root)?;
    let output = command.env("DEPLOY_ALLOW_WORKING_LANES", "1").output()?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read(installed)?, fs::read(root.join("fast/airship"))?);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn registered_job_without_local_binary_blocks_install() -> Outcome {
    let fixture = Launchd::new("registered-local", true)?;
    build_fixture(&fixture.root)?;
    let mut command = preflight(&fixture.root)?;
    command.env("DEPLOY_TEST_LAUNCHCTL", fixture.state.join("launchctl"));
    for key in ["DEPLOY_ALLOW_MOVES", "DEPLOY_ALLOW_WORKING_LANES"] {
        let output = command.env(key, "1").output()?;
        assert!(!output.status.success(), "{output:?}");
        assert!(!fixture.root.join("built").exists());
        assert!(!fixture.root.join(".airship/bin/airship").exists());
        command.env_remove(key);
    }
    fs::remove_dir_all(fixture.root)?;
    Ok(())
}

#[test]
fn registered_remote_without_binary_and_failed_ssh_block_local_install() -> Outcome {
    let root = scratch("registered-remote")?;
    build_fixture(&root)?;
    reader(&root)?;
    let remote = root.join("builder.example");
    let other = reader(&remote)?;
    let systemctl = root.join("systemctl");
    executable(&systemctl, "#!/bin/sh\nprintf 'LoadState=loaded\\n'\n")?;
    let mut command = preflight(&root)?;
    command
        .env("DEPLOY_HOSTS", "builder.example")
        .env("DEPLOY_TEST_SYSTEMCTL", systemctl);
    fs::write(remote.join("disconnected"), "")?;
    refused(&mut command, &root)?;
    fs::remove_file(remote.join("disconnected"))?;
    std::os::unix::fs::symlink(".airship", root.join("forwarded"))?;
    command.env("AIRSHIP_HOME", "~/forwarded");
    refused(&mut command, &root)?;
    assert!(!remote.join("forwarded").exists());
    assert_eq!(fs::read_to_string(other)?, READER);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn inaccessible_remote_installation_blocks_local_replacement() -> Outcome {
    let root = scratch("permissions")?;
    build_fixture(&root)?;
    reader(&root)?;
    let remote = root.join("builder.example");
    let other = reader(&remote)?;
    let mut command = preflight(&root)?;
    command.env("DEPLOY_HOSTS", "builder.example");
    let bin = remote.join(".airship/bin");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o600))?;
    let result = refused(&mut command, &root);
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))?;
    result?;
    fs::set_permissions(&other, fs::Permissions::from_mode(0o644))?;
    refused(&mut command, &root)?;
    assert_eq!(fs::read_to_string(other)?, READER);
    fs::remove_dir_all(root)?;
    Ok(())
}

fn probe_ended(home: &Path, start: Instant) -> Outcome {
    assert!(start.elapsed() < Duration::from_secs(8));
    let pid = fs::read_to_string(home.join("child"))?;
    let alive = Command::new("kill")
        .args(["-0", pid.trim()])
        .stdin(Stdio::null())
        .output()?;
    assert!(!alive.status.success());
    Ok(())
}

fn stalled_probe_allows_deploy(mut command: Command, root: &Path) -> Outcome {
    let start = Instant::now();
    let output = command.output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line.starts_with("local:")),
        "{output:?}"
    );
    probe_ended(root, start)
}

#[test]
fn stalled_probe_refuses_until_overridden() -> Outcome {
    let root = scratch("deadline")?;
    reader(&root)?;
    fs::write(root.join("hang"), "lane ls --json")?;
    let mut command = preflight(&root)?;
    command
        .env("DEPLOY_DRY_RUN", "1")
        .env("DEPLOY_TIMEOUT", "1")
        .env("DEPLOY_ALLOW_MOVES", "1");
    let start = Instant::now();
    refused(&mut command, &root)?;
    probe_ended(&root, start)?;
    fs::remove_file(root.join("child"))?;
    command
        .env("DEPLOY_TIMEOUT", "2")
        .env("DEPLOY_ALLOW_WORKING_LANES", "1");
    stalled_probe_allows_deploy(command, &root)?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn stalled_remote_probe_blocks_local_install() -> Outcome {
    let root = scratch("remote-deadline")?;
    build_fixture(&root)?;
    reader(&root)?;
    let remote = root.join("builder.example");
    let other = reader(&remote)?;
    let mut command = preflight(&root)?;
    command
        .env("DEPLOY_TIMEOUT", "1")
        .env("DEPLOY_HOSTS", "builder.example");
    for marker in ["stall-ssh", "hang"] {
        fs::write(remote.join(marker), "move ls --active --json")?;
        let start = Instant::now();
        refused(&mut command, &root)?;
        probe_ended(&remote, start)?;
        fs::remove_file(remote.join(marker))?;
        fs::remove_file(remote.join("child"))?;
    }
    assert_eq!(fs::read_to_string(other)?, READER);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn stalled_text_listing_preserves_move_override() -> Outcome {
    let root = scratch("text-deadline")?;
    reader(&root)?;
    fs::write(
        root.join("active"),
        reply("move ls", serde_json::json!({"moves":[{"id":"moving"}]})),
    )?;
    fs::write(root.join("hang"), "move ls --active")?;
    let mut command = preflight(&root)?;
    command
        .env("DEPLOY_DRY_RUN", "1")
        .env("DEPLOY_TIMEOUT", "3")
        .env("DEPLOY_ALLOW_MOVES", "1");
    stalled_probe_allows_deploy(command, &root)?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn first_deploy_builds_and_installs() -> Outcome {
    let fixture = Launchd::new("first-install", false)?;
    let root = fixture.root;
    build_fixture(&root)?;
    let output = preflight(&root)?
        .env("DEPLOY_TEST_LAUNCHCTL", fixture.state.join("launchctl"))
        .env("DEPLOY_SKIP_RESTART", "1")
        .output()?;
    assert!(output.status.success(), "{output:?}");
    assert!(root.join("built").exists());
    assert_eq!(
        fs::read(root.join(".airship/bin/airship"))?,
        fs::read(root.join("fast/airship"))?
    );
    fs::remove_dir_all(root)?;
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

    assert!(installed.with_extension("restart-pending").exists());

    let output = install(&second, &second_digest, home)?;
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!("unchanged (restart still pending); sha256={second_digest}; ready\n")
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
        ["print", "enable", "bootout", "bootstrap", "print"]
    );
    assert!(launchd.loaded());
    assert!(!launchd.pending());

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
    assert!(launchd.pending());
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
        format!("unchanged (service restarted); sha256={first_digest}; ready\n")
    );
    assert!(launchd.loaded());
    assert!(!launchd.pending());

    fs::remove_file(launchd.state.join("loaded"))?;
    assert_eq!(
        launchd.deploy(&first, &first_digest)?,
        format!("unchanged (service registered again); sha256={first_digest}; ready\n")
    );
    assert!(launchd.loaded());
    assert!(!launchd.pending());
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
        ["print", "enable", "bootout", "bootstrap", "print", "print"]
    );
    assert!(launchd.loaded());
    assert!(!launchd.pending());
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
    assert!(launchd.pending());

    let output = launchd.command("", &first_digest, "1").output()?;
    assert!(!output.status.success());
    assert!(launchd.pending());

    let mut skipped = launchd.command(&first, &first_digest, "5");
    let output = skipped.env_remove("DEPLOY_TEST_LAUNCHCTL").output()?;
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!("unchanged (restart still pending); sha256={first_digest}; ready\n")
    );
    assert!(launchd.pending());

    fs::remove_file(launchd.state.join("stuck"))?;
    assert_eq!(
        launchd.deploy("", &first_digest)?,
        format!("unchanged (service restarted); sha256={first_digest}; ready\n")
    );
    assert_eq!(fs::read_to_string(launchd.state.join("loaded"))?, "200");
    assert!(!launchd.pending());
    assert_eq!(
        launchd.deploy("", &first_digest)?,
        format!("unchanged; sha256={first_digest}; ready\n")
    );
    fs::remove_dir_all(&launchd.root)?;
    Ok(())
}

#[test]
fn a_skipped_restart_is_done_by_the_next_deploy() -> Outcome {
    let launchd = Launchd::new("skipped", true)?;
    let (first, first_digest) = candidate(&launchd.root, "first", true)?;
    let output = install(&first, &first_digest, &launchd.home)?;
    assert!(output.status.success());
    assert_eq!(fs::read_to_string(launchd.state.join("loaded"))?, "100");
    assert!(launchd.pending());

    assert_eq!(
        launchd.deploy(&first, &first_digest)?,
        format!("unchanged (service restarted); sha256={first_digest}; ready\n")
    );
    assert_eq!(fs::read_to_string(launchd.state.join("loaded"))?, "200");
    assert!(!launchd.pending());
    fs::remove_dir_all(&launchd.root)?;
    Ok(())
}

#[test]
fn a_respawn_under_the_old_registration_is_not_a_restart() -> Outcome {
    let launchd = Launchd::new("respawn", true)?;
    let (first, first_digest) = candidate(&launchd.root, "first", true)?;
    fs::write(launchd.state.join("respawn"), "")?;

    launchd.deploy(&first, &first_digest)?;
    assert_eq!(fs::read_to_string(launchd.state.join("loaded"))?, "200");
    assert!(!launchd.pending());

    fs::write(launchd.state.join("respawn"), "")?;
    fs::write(launchd.state.join("stuck"), "")?;
    let (second, second_digest) = candidate(&launchd.root, "second", true)?;
    let output = launchd.command(&second, &second_digest, "2").output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("The previous service (pid 150) is still running after 2s."),
        "{stderr}"
    );
    assert!(launchd.pending());
    fs::remove_dir_all(&launchd.root)?;
    Ok(())
}

#[test]
fn a_registration_without_a_process_stays_pending() -> Outcome {
    let launchd = Launchd::new("idle", true)?;
    let (first, first_digest) = candidate(&launchd.root, "first", true)?;
    fs::write(launchd.state.join("idle"), "")?;

    let output = launchd.command(&first, &first_digest, "1").output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("Service was registered but has no running process after 1s."),
        "{stderr}"
    );
    assert!(launchd.pending());
    fs::remove_dir_all(&launchd.root)?;
    Ok(())
}

#[test]
fn failed_systemd_restart_is_retried_by_the_next_deploy() -> Outcome {
    let root = scratch("systemd")?;
    let home = root.join("home");
    let pending = home.join("bin/airship.restart-pending");
    let home = home.to_str().ok_or("temporary path is not text")?;
    let (first, digest) = candidate(&root, "first", true)?;
    let systemctl = root.join("systemctl");
    fs::write(
        &systemctl,
        "#!/bin/sh\nstate=$(dirname \"$0\")\nprintf '%s\\n' \"$*\" >>\"$state/calls\"\n[ ! -e \"$state/deny\" ]\n",
    )?;
    fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o755))?;
    let systemctl = systemctl.to_str().ok_or("temporary path is not text")?;
    let run = || {
        deploy(
            &["--install", &first, &digest, home, "0", "5", "1"],
            &[("DEPLOY_TEST_SYSTEMCTL", systemctl)],
        )
    };

    fs::write(root.join("deny"), "")?;
    assert!(!run()?.status.success());
    assert!(pending.exists());

    fs::remove_file(root.join("deny"))?;
    for expected in ["unchanged (service restarted)", "unchanged"] {
        let output = run()?;
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("{expected}; sha256={digest}; ready\n")
        );
        assert!(!pending.exists());
    }
    assert_eq!(
        fs::read_to_string(root.join("calls"))?,
        "--user restart airship.service\n".repeat(2)
    );
    fs::remove_dir_all(root)?;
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
        assert!(waited.elapsed() < crate::support::HANG_GUARD);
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
    assert!(launchd.pending());
    assert_eq!(
        launchd.deploy(&first, &first_digest)?,
        format!("unchanged (service restarted); sha256={first_digest}; ready\n")
    );
    assert!(!launchd.pending());
    fs::remove_dir_all(&launchd.root)?;
    Ok(())
}
