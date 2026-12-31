use super::support::Fixture;
use serde_json::Value;
use std::{
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
};

pub fn prepare(root: &Path, silent: &str, turn: &str) -> std::io::Result<Vec<(String, String)>> {
    let root = root.canonicalize()?;
    std::fs::create_dir_all(root.join("bin"))?;
    std::fs::create_dir_all(root.join("user"))?;
    let shim = root.join("bin/codex");
    std::fs::write(
        &shim,
        format!(
            r#"#!/bin/sh
if [ "$1" != exec ]; then exec '{}' _stub-tui --emulate codex "$@"; fi
cat > '{root}/message'
printf '%s\n' "$@" > '{root}/arguments'
echo turn >> '{root}/turns'
{silent}
printf '%s\n' '{{"type":"thread.started","thread_id":"11111111-2222-4333-8444-555555555555"}}'
{turn}
printf '%s\n' '{{"type":"item.completed","item":{{"type":"agent_message","text":"SUMMARY: synthetic turn"}}}}'
printf '%s\n' '{{"type":"turn.completed"}}'
"#,
            env!("CARGO_BIN_EXE_airship"),
            root = root.display(),
        ),
    )?;
    std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o755))?;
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
}

pub fn shim(root: &Path, name: &str, before: &str) -> std::io::Result<()> {
    let found = Command::new("/bin/sh")
        .args(["-c", &format!("command -v {name}")])
        .output()?;
    let shim = root.join("bin").join(name);
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\n{before}\nexec '{}' \"$@\"\n",
            String::from_utf8_lossy(&found.stdout).trim()
        ),
    )?;
    std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o755))
}

pub fn counted_tmux(root: &Path) -> std::io::Result<()> {
    let log = root.join("commands");
    shim(root, "tmux", &format!("echo \"$*\" >> '{}'", log.display()))
}

pub fn start(fixture: &Fixture) -> Result<(), Box<dyn std::error::Error>> {
    let work = fixture.root.join("work");
    let remote = fixture.root.join("remote.git");
    let remote = remote.to_str().ok_or("remote path")?;
    for arguments in [
        &["init", "-q", "-b", "main"][..],
        &["commit", "-q", "--allow-empty", "-m", "Synthetic base"],
        &["init", "-q", "--bare", "-b", "main", remote],
        &["remote", "add", "origin", remote],
        &["push", "-q", "origin", "main"],
    ] {
        let status = Command::new("git")
            .args(["-c", "user.name=Fixture"])
            .args(["-c", "user.email=fixture@example.invalid"])
            .args(arguments)
            .current_dir(&work)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .status()?;
        assert!(status.success());
    }
    let started = fixture
        .command()
        .args(["lane", "build", "synthetic task", "--runtime", "codex"])
        .args(["--name", "probe", "--json"])
        .current_dir(&work)
        .stdout(Stdio::piped())
        .output()?;
    let started: Value = serde_json::from_slice(&started.stdout)?;
    assert_eq!(started["ok"], true, "{started}");
    Ok(())
}
