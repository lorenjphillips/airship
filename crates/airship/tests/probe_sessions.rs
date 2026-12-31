use crate::support::{Fixture, tmux::Tmux};
use std::{
    collections::BTreeMap,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

const LIMIT: Duration = Duration::from_secs(10);
const STARTUP: Duration = Duration::from_secs(30);
const IMPOSTOR: &str = "probe-0123456789abcdef01234567";

fn synthetic(label: &str) -> Outcome<Option<Fixture>> {
    let Some(tmux) = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|directory| directory.join("tmux"))
        .find(|path| path.is_file())
    else {
        return Ok(None);
    };
    let fixture = Fixture::start_with(label, "250", |root| {
        let root = root.canonicalize()?;
        for directory in ["bin", "user"] {
            std::fs::create_dir_all(root.join(directory))?;
        }
        let claude = format!(
            r#"#!/bin/sh
root='{}'
case "$*" in
  "auth status"*) test ! -e "$root/slow-check" || {{ touch "$root/checking"; exec sleep 60; }} ;;
esac
echo '{{"loggedIn":true}}'
"#,
            root.display()
        );
        let path = root.join("bin/claude");
        std::fs::write(&path, claude)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        let wrapper = format!(
            r#"#!/bin/sh
root='{}'
case "$*" in
  *new-session*)
    if test -e "$root/slow-open"; then
      touch "$root/opening"
      while test -e "$root/slow-open"; do sleep 0.05; done
    fi ;;
esac
exec '{}' "$@"
"#,
            root.display(),
            tmux.display()
        );
        let path = root.join("bin/tmux");
        std::fs::write(&path, wrapper)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        let ready = Command::new(&tmux)
            .env("HOME", root.join("user"))
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .arg("-S")
            .arg(root.join("tmux.sock"))
            .args(["-f", "/dev/null", "new-session", "-d", "-s", IMPOSTOR])
            .args(["-e", "AIRSHIP_LAUNCH=0123456789abcdef0123456789abcdef"])
            .args(["sleep 0.2; exit 2", ";"])
            .args(["set-option", "-g", "remain-on-exit", "on"])
            .stdin(Stdio::null())
            .output()?;
        assert!(ready.status.success(), "{ready:?}");
        Ok(vec![
            (
                "PATH".into(),
                format!("{}:/usr/bin:/bin", root.join("bin").display()),
            ),
            ("HOME".into(), root.join("user").display().to_string()),
        ])
    })?;
    Ok(Some(fixture))
}

fn until(what: &str, done: impl FnMut() -> Outcome<bool>) -> Outcome {
    within(LIMIT, what, done)
}

fn within(limit: Duration, what: &str, mut done: impl FnMut() -> Outcome<bool>) -> Outcome {
    let started = Instant::now();
    while !done()? {
        if started.elapsed() > limit {
            return Err(format!("{what} within {limit:?}").into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn sessions(fixture: &Fixture) -> Outcome<Vec<String>> {
    let output = fixture
        .tmux(&["list-panes", "-a", "-F", "#{session_name} #{pane_dead}"])
        .ok_or("tmux")?;
    Ok(String::from_utf8(output.stdout)?
        .lines()
        .map(str::to_owned)
        .collect())
}

fn leftovers(fixture: &Fixture) -> Outcome<Vec<String>> {
    let mut found = sessions(fixture)?;
    found.retain(|row| !row.starts_with(IMPOSTOR));
    for entry in std::fs::read_dir(fixture.root.join("home/run"))? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        let stem = name.split('.').next().unwrap_or_default();
        if stem.len() == 24 && stem.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            found.push(name);
        }
    }
    Ok(found)
}

fn removed(fixture: &Fixture) -> Outcome {
    let mut left = Vec::new();
    until("every probe session and socket is removed", || {
        left = leftovers(fixture)?;
        Ok(left.is_empty())
    })
    .map_err(|failure| format!("{failure}: {left:?}"))?;
    assert_eq!(sessions(fixture)?, [format!("{IMPOSTOR} 1")]);
    Ok(())
}

fn settled(fixture: &Fixture) -> Outcome {
    let mut quiet = 0;
    within(STARTUP, "the startup checks finish", || {
        let options = fixture.run(&["launch-options"]).ok_or("launch options")?;
        let agents = options["data"]["hosts"][0]["agents"]
            .as_array()
            .ok_or("no runtimes")?
            .clone();
        let probed = agents.iter().all(|agent| agent["installed"].is_boolean());
        quiet = if probed && leftovers(fixture)?.is_empty() {
            quiet + 1
        } else {
            0
        };
        Ok(quiet > 5)
    })
}

fn check(fixture: &mut Fixture, marker: &str) -> Outcome<usize> {
    let marker = fixture.root.join(marker);
    let client = fixture.spawn(
        &["models", "ls", "--runtime", "claude", "--refresh", "--json"],
        Stdio::null(),
    )?;
    until("the check reached its marker", || Ok(marker.exists()))?;
    assert!(!leftovers(fixture)?.is_empty());
    Ok(client)
}

#[test]
fn a_cancelled_check_removes_its_session_and_socket() -> Outcome {
    let Some(mut fixture) = synthetic("prc")? else {
        return Ok(());
    };
    settled(&fixture)?;
    std::fs::write(fixture.root.join("slow-check"), "")?;
    let client = check(&mut fixture, "checking")?;
    fixture.children[client].kill()?;
    fixture.children[client].wait()?;
    removed(&fixture)
}

#[test]
fn a_check_cancelled_while_opening_removes_its_session_and_socket() -> Outcome {
    let Some(mut fixture) = synthetic("pro")? else {
        return Ok(());
    };
    settled(&fixture)?;
    let connections = |fixture: &Fixture| {
        let gauges = fixture.gauges().ok_or("no gauges")?;
        gauges["connections"].as_u64().ok_or("no connection count")
    };
    let idle = connections(&fixture)?;
    let hold = fixture.root.join("slow-open");
    std::fs::write(&hold, "")?;
    let client = check(&mut fixture, "opening")?;
    assert_eq!(connections(&fixture)?, idle + 1);
    fixture.children[client].kill()?;
    fixture.children[client].wait()?;
    until("the service drops the check", || {
        Ok(connections(&fixture)? == idle)
    })?;
    assert_eq!(sessions(&fixture)?, [format!("{IMPOSTOR} 1")]);
    std::fs::remove_file(hold)?;
    removed(&fixture)
}

fn forge(fixture: &Fixture) -> Outcome {
    let list = ["list-panes", "-a", "-F", "#{session_name} #{pane_pid}"];
    let panes = String::from_utf8(fixture.tmux(&list).ok_or("tmux")?.stdout)?;
    let panes: BTreeMap<_, _> = panes
        .lines()
        .filter_map(|row| row.split_once(' '))
        .collect();
    let run = fixture.root.join("home/run");
    let (name, record) = std::fs::read_dir(&run)?
        .filter_map(|entry| std::fs::read_to_string(entry.ok()?.path()).ok())
        .find_map(|text| {
            let name = panes.keys().find(|name| text.contains(**name))?;
            Some((*name, text))
        })
        .ok_or("no recorded helper")?;
    let renamed = record.replace(name, IMPOSTOR);
    let same_process = renamed.replace(panes[name], panes[IMPOSTOR]);
    for (file, text) in [("a", renamed), ("b", same_process)] {
        std::fs::write(run.join(format!("{}.probe", file.repeat(24))), text)?;
    }
    Ok(())
}

#[test]
fn a_restarted_service_removes_only_the_checks_it_recorded() -> Outcome {
    let Some(mut fixture) = synthetic("prs")? else {
        return Ok(());
    };
    let slow = fixture.root.join("slow-check");
    std::fs::write(&slow, "")?;
    check(&mut fixture, "checking")?;
    fixture.children[0].kill()?;
    fixture.children[0].wait()?;
    until("the orphaned helper exits", || {
        Ok(sessions(&fixture)?.iter().all(|row| row.ends_with(" 1")))
    })?;
    assert!(!leftovers(&fixture)?.is_empty());
    forge(&fixture)?;
    std::fs::remove_file(slow)?;
    fixture.serve()?;
    removed(&fixture)
}

#[test]
fn killing_the_test_parent_reaps_only_its_fixture() -> Outcome {
    use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
    use std::{fs, os::unix::process::ExitStatusExt, path::PathBuf};

    const READY: &str = "AIRSHIP_TEST_ORPHAN_READY";
    if let Some(ready) = std::env::var_os(READY) {
        let fixture = synthetic("orp")?.ok_or("tmux")?;
        let session = fixture
            .tmux(&[
                "new-session",
                "-d",
                "-P",
                "-F",
                "#{pid} #{pane_pid}",
                "exec sleep 30",
            ])
            .ok_or("tmux")?;
        assert!(session.status.success(), "{session:?}");
        let mut pids = vec![fixture.children[0].id() as i32];
        for pid in std::str::from_utf8(&session.stdout)?.split_whitespace() {
            pids.push(pid.parse()?);
        }
        let pending = fixture.root.join("pending");
        fs::write(&pending, serde_json::to_vec(&(&fixture.root, pids))?)?;
        fs::rename(pending, ready)?;
        std::thread::park_timeout(LIMIT);
        return Err("test parent was not killed".into());
    }

    let sibling = Tmux::new("orp")?;
    match sibling.output(&["new-session", "-d", "exec sleep 30"]) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => assert!(result?.status.success()),
    }
    let ready = sibling.root.join("ready");
    let mut child = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "probe_sessions::killing_the_test_parent_reaps_only_its_fixture",
        ])
        .env(READY, &ready)
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .env("HOME", &sibling.root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()?;
    let started = until("the disposable fixture starts", || {
        Ok(ready.exists() || child.try_wait()?.is_some())
    });
    child.kill()?;
    let status = child.wait()?;
    started?;
    assert_eq!(status.signal(), Some(nix::libc::SIGKILL));
    let (root, pids): (PathBuf, [i32; 3]) = serde_json::from_slice(&fs::read(ready)?)?;
    until(
        "fixture directory, service, server and pane disappear",
        || {
            Ok(!root.exists()
                && pids
                    .iter()
                    .all(|&pid| kill(Pid::from_raw(pid), None) == Err(Errno::ESRCH)))
        },
    )?;
    assert!(sibling.output(&["has-session"])?.status.success());
    Ok(())
}
