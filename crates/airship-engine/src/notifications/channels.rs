use crate::units::session_ops::run_command_input;
use serde_json::Value;
use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};

fn execute(program: &Path, args: &[String], home: &Path, input: &[u8]) -> io::Result<Vec<u8>> {
    let result = run_command_input(program, args, home, Duration::from_secs(10), input)?;
    if !result.status.success() {
        return Err(io::Error::other("notification channel failed"));
    }
    Ok(result.stdout)
}

fn executable(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.is_absolute() {
        return Some(path.into());
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(name))
        .find(|path| path.is_file())
}

pub fn deliver(
    home: &Path,
    event: &Value,
    config: &Value,
    app_seen: u64,
    now: u64,
) -> io::Result<()> {
    if event["level"] == "quiet" {
        return Ok(());
    }
    let mut failure = None;
    let level = |value: &str| match value {
        "urgent" => 2,
        "normal" => 1,
        _ => 0,
    };
    if level(event["level"].as_str().unwrap_or("normal"))
        >= level(config["command_level"].as_str().unwrap_or("normal"))
        && let Some(argv) = config["command"].as_array().filter(|argv| !argv.is_empty())
    {
        let argv = argv
            .iter()
            .map(|arg| {
                arg.as_str()
                    .map(String::from)
                    .ok_or_else(|| io::Error::other("invalid notification command"))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let program = executable(&argv[0])
            .ok_or_else(|| io::Error::other("notification command unavailable"))?;
        if let Err(error) = execute(&program, &argv[1..], home, &serde_json::to_vec(event)?) {
            failure = Some(error);
        }
    }
    let desktop = config["desktop"] == true
        || config["desktop"] != false && now.saturating_sub(app_seen) > 60;
    if desktop && let Err(error) = desktop_event(home, event) {
        failure = Some(error);
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

#[cfg(target_os = "macos")]
fn desktop_event(home: &Path, event: &Value) -> io::Result<()> {
    if execute(
        Path::new("/bin/launchctl"),
        &["managername".into()],
        home,
        &[],
    )
    .map_or(true, |name| name != b"Aqua\n")
    {
        return Ok(());
    }
    let user_home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("notification home unavailable"))?;
    if user_home.join("Applications/Airship.app").is_dir()
        || Path::new("/Applications/Airship.app").is_dir()
    {
        execute(
            Path::new("/usr/bin/open"),
            &[
                "-g".into(),
                "-j".into(),
                "-b".into(),
                "party.airship.app".into(),
            ],
            home,
            &[],
        )?;
    } else {
        execute(Path::new("/usr/bin/osascript"),&["-e".into(),"on run argv\ndisplay notification (item 2 of argv) with title (item 1 of argv)\nend run".into(),event["title"].as_str().unwrap_or("Airship").into(),event["body"].as_str().unwrap_or_default().into()],home,&[])?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn desktop_event(home: &Path, event: &Value) -> io::Result<()> {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return Ok(());
    }
    let Some(program) = executable("notify-send") else {
        return Ok(());
    };
    execute(
        &program,
        &[
            "--".into(),
            event["title"].as_str().unwrap_or("Airship").into(),
            event["body"].as_str().unwrap_or_default().into(),
        ],
        home,
        &[],
    )?;
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn desktop_event(_home: &Path, _event: &Value) -> io::Result<()> {
    Ok(())
}
