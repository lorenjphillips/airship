use serde_json::{Value, json};
use std::path::Path;

pub(super) const REMOTE_ATTACH_OPTIONS: [&str; 5] = [
    "BatchMode=yes",
    "ConnectTimeout=5",
    "ServerAliveInterval=5",
    "ServerAliveCountMax=3",
    "TCPKeepAlive=yes",
];

pub(super) const REMOTE_SHARING_OPTIONS: [&str; 3] = [
    "ControlMaster=auto",
    "ControlPath=~/.ssh/airship-%C",
    "ControlPersist=120",
];

pub(super) fn control_directory(user_home: Option<&Path>) -> bool {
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

pub(super) fn master_usable(alias: &str, answers: &dyn Fn(&[&str]) -> bool) -> bool {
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

pub(super) fn ssh_answers(arguments: &[&str]) -> bool {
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

pub(super) fn without_sharing(plan: &Value) -> Value {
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
