use super::support::Fixture;
use serde_json::Value;
use std::{
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
};

pub(super) type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) fn git(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

#[test]
fn review_and_resolve_lanes_launch_in_owned_pr_workspaces() -> Result {
    let fixture = Fixture::start_with("res-ws", "250", |root| {
        let root = root.canonicalize()?;
        std::fs::create_dir_all(root.join("bin"))?;
        std::fs::create_dir_all(root.join("user"))?;
        let tmux = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|directory| directory.join("tmux"))
            .find(|path| path.is_file())
            .ok_or_else(|| std::io::Error::other("tmux"))?;
        for (name, script) in [
            ("tmux", format!("#!/bin/sh\ncase \" $* \" in *\" new-window \"*\" =review \"*) : > '{}'; sleep 0.5;; esac\nexec '{}' \"$@\"\n", root.join("opening").display(), tmux.display())),
            ("codex", format!("#!/bin/sh\nexec '{}' _stub-tui --emulate codex \"$@\"\n", env!("CARGO_BIN_EXE_airship"))),
            ("gh", "#!/bin/sh\nprintf '%s\\n' '{\"number\":27,\"title\":\"Synthetic PR\",\"headRefName\":\"topic\",\"baseRefName\":\"main\",\"body\":\"\",\"labels\":[]}'\n".into()),
        ] {
            let path = root.join("bin").join(name);
            std::fs::write(&path, script)?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(vec![
            (
                "PATH".into(),
                format!(
                    "{}:{}",
                    root.join("bin").display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            ),
            ("HOME".into(), root.join("user").display().to_string()),
            (
                "GIT_CONFIG_GLOBAL".into(),
                root.join("user/gitconfig").display().to_string(),
            ),
        ])
    })?;
    let work = fixture.root.join("work");
    let remote = fixture.root.join("remote");
    std::fs::create_dir(&remote)?;
    git(&remote, &["init", "-b", "main"])?;
    git(&remote, &["commit", "--allow-empty", "-m", "base"])?;
    let base = git(&remote, &["rev-parse", "HEAD"])?;
    git(&remote, &["commit", "--allow-empty", "-m", "change"])?;
    let head = git(&remote, &["rev-parse", "HEAD"])?;
    git(&remote, &["update-ref", "refs/pull/27/head", &head])?;
    git(&remote, &["update-ref", "refs/heads/main", &base])?;
    std::fs::write(
        fixture.root.join("user/gitconfig"),
        format!(
            "[url \"{}\"]\n\tinsteadOf = airship-fixture:\n",
            remote.display()
        ),
    )?;
    git(&work, &["init", "-b", "main"])?;
    git(
        &work,
        &[
            "remote",
            "add",
            "origin",
            remote.to_str().ok_or("remote path")?,
        ],
    )?;
    git(&work, &["fetch", "origin", "main"])?;
    git(&work, &["checkout", "-B", "main", "FETCH_HEAD"])?;
    git(&work, &["remote", "set-url", "origin", "airship-fixture:"])?;
    for role in ["review", "resolve", "review"] {
        let output = fixture
            .command()
            .args([
                "lane",
                role,
                "27",
                "--runtime",
                "codex",
                "--name",
                role,
                "--json",
            ])
            .current_dir(&work)
            .output()?;
        let started: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(started["ok"], true, "{started}");
        let shown = fixture.run(&["show", role]).ok_or("show")?;
        assert_eq!(shown["data"]["spec"]["owns_worktree"], true, "{shown}");
        let cwd = Path::new(shown["data"]["spec"]["cwd"].as_str().ok_or("cwd")?);
        assert_ne!(cwd, work.canonicalize()?);
        assert_eq!(git(cwd, &["rev-parse", "HEAD"])?, head);
        assert_eq!(
            git(cwd, &["branch", "--show-current"])?,
            if role == "review" { "" } else { "topic" }
        );
        let runner: Value = serde_json::from_slice(&std::fs::read(
            fixture.root.join("home/units").join(role).join("spec.json"),
        )?)?;
        assert_eq!(runner["cwd"], shown["data"]["spec"]["cwd"]);
        assert_eq!(runner["vars"]["branch"], "topic");
        assert_eq!(runner["vars"]["base"], "main");
        assert_eq!(runner["worktree"]["head"], head.as_str());
        assert_eq!(
            runner["base"],
            if role == "review" { &base } else { &head }.as_str()
        );
        if role == "review" {
            let opening = fixture.root.join("opening");
            let started = std::time::Instant::now();
            while !opening.exists() && started.elapsed() < super::SETTLE {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            std::fs::remove_file(opening)?;
            let closed = fixture.run(&["close", role]).ok_or("close")?;
            assert_eq!(closed["ok"], true, "{closed}");
            let started = std::time::Instant::now();
            while cwd.exists() && started.elapsed() < std::time::Duration::from_secs(10) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(!cwd.exists());
        }
    }
    assert_eq!(git(&work, &["branch", "--show-current"])?, "main");
    Ok(())
}
