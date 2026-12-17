use super::{
    resolver_workspace::{Result, git},
    support::Fixture,
};
use serde_json::Value;
use std::{
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    time::{Duration, Instant},
};

fn wait(what: &str, mut ready: impl FnMut() -> bool) -> Result {
    let started = Instant::now();
    while !ready() {
        if started.elapsed() > Duration::from_secs(60) {
            return Err(format!("{what} did not happen").into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

#[test]
fn build_lanes_work_in_distinct_owned_worktrees_and_leave_the_caller_untouched() -> Result {
    let fixture = Fixture::start_with("build-ws", "250", |root| {
        let root = root.canonicalize()?;
        std::fs::create_dir_all(root.join("bin"))?;
        std::fs::create_dir_all(root.join("user"))?;
        std::fs::write(
            root.join("user/.gitconfig"),
            "[user]\n\tname = Fixture\n\temail = fixture@example.invalid\n",
        )?;
        let codex = format!(
            "#!/bin/sh\nif [ \"$1\" != exec ]; then exec '{}' _stub-tui --emulate codex \"$@\"; fi\ncat > /dev/null\npwd > lane.txt\nprintf '%s\\n' '{{\"type\":\"thread.started\",\"thread_id\":\"11111111-2222-4333-8444-555555555555\"}}' '{{\"type\":\"item.completed\",\"item\":{{\"type\":\"agent_message\",\"text\":\"SUMMARY: synthetic change\"}}}}'\n",
            env!("CARGO_BIN_EXE_airship")
        );
        for (name, script) in [("codex", codex.as_str()), ("gh", "#!/bin/sh\nexit 1\n")] {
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
        ])
    })?;
    let work = fixture.root.join("work");
    let remote = fixture.root.join("remote.git");
    let remote_path = remote.to_str().ok_or("remote path")?;
    git(
        &fixture.root,
        &["init", "-q", "--bare", "-b", "main", remote_path],
    )?;
    git(&work, &["init", "-q", "-b", "main"])?;
    git(&work, &["commit", "-q", "--allow-empty", "-m", "base"])?;
    git(&work, &["remote", "add", "origin", remote_path])?;
    git(&work, &["push", "-q", "origin", "main"])?;
    let caller = git(&work, &["rev-parse", "HEAD"])?;
    let seed = fixture.root.join("seed");
    git(&fixture.root, &["clone", "-q", remote_path, "seed"])?;
    git(
        &seed,
        &["commit", "-q", "--allow-empty", "-m", "fresh default"],
    )?;
    git(&seed, &["push", "-q", "origin", "main"])?;
    let fresh = git(&seed, &["rev-parse", "HEAD"])?;
    let mut lanes = Vec::new();
    for (task, branch, caller_dir, options) in [
        ("Alpha task", "airship/build-alpha-task", &work, &[][..]),
        (
            "Beta task",
            "airship/build-beta-task",
            &fixture.root,
            &["--cwd", "work"][..],
        ),
    ] {
        let output = fixture
            .command()
            .args(["lane", "build", task, "--runtime", "codex"])
            .args(["--weight", "light", "--json"])
            .args(options)
            .current_dir(caller_dir)
            .output()?;
        let started: Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(started["ok"], true, "{started}");
        let name = started["data"]["unit"]["name"]
            .as_str()
            .ok_or("name")?
            .to_owned();
        let shown = fixture.run(&["show", &name]).ok_or("show")?;
        assert_eq!(shown["data"]["spec"]["owns_worktree"], true, "{shown}");
        assert_eq!(shown["data"]["spec"]["branch"], branch, "{shown}");
        let cwd = PathBuf::from(shown["data"]["spec"]["cwd"].as_str().ok_or("cwd")?);
        assert!(!cwd.starts_with(work.canonicalize()?));
        let unit = fixture.root.join("home/units").join(&name);
        let runner: Value = serde_json::from_slice(&std::fs::read(unit.join("spec.json"))?)?;
        assert_eq!(runner["cwd"], shown["data"]["spec"]["cwd"]);
        assert_eq!(runner["branch"], branch);
        assert_eq!(runner["base"], fresh.as_str());
        lanes.push((name, cwd, unit, branch));
    }
    for action in ["stop", "restart", "close"] {
        for (flag, value) in [
            ("--expected-phase", "live"),
            ("--expected-session", "saved"),
        ] {
            let refused = fixture
                .run(&[action, &lanes[0].0, flag, value, "--dry-run"])
                .ok_or("lane lifecycle review")?;
            assert_eq!(refused["error"]["code"], "invalid_value", "{refused}");
            assert_eq!(
                refused["error"]["message"],
                "This session does not support reviewed lifecycle changes"
            );
        }
    }
    assert_ne!(lanes[0].1, lanes[1].1);
    for (_, cwd, unit, branch) in &lanes {
        wait("lane result", || unit.join("result.json").exists())?;
        let pushed = git(&remote, &["rev-parse", &format!("refs/heads/{branch}")])?;
        assert_eq!(git(&remote, &["rev-parse", &format!("{pushed}^")])?, fresh);
        assert_eq!(
            git(&remote, &["show", &format!("{pushed}:lane.txt")])?,
            cwd.display().to_string()
        );
    }
    assert_eq!(git(&remote, &["rev-parse", "main"])?, fresh);
    assert_eq!(git(&work, &["rev-parse", "HEAD"])?, caller);
    assert_eq!(git(&work, &["branch", "--show-current"])?, "main");
    assert!(git(&work, &["status", "--porcelain", "--untracked-files=all"])?.is_empty());
    for (index, (name, cwd, _, _)) in lanes.iter().enumerate().rev() {
        if index == 0 {
            let output = fixture
                .command()
                .args(["lane", "build", "Alpha task", "--runtime", "codex"])
                .args(["--weight", "light", "--json"])
                .current_dir(&work)
                .output()?;
            let refused: Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(refused["ok"], false, "{refused}");
            assert!(
                refused["error"]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("worktree_branch_checked_out")),
                "{refused}"
            );
        }
        let closed = fixture.run(&["close", name]).ok_or("close")?;
        assert_eq!(closed["ok"], true, "{closed}");
        wait("workspace removal", || !cwd.exists())?;
    }
    Ok(())
}
