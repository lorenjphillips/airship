use crate::support::Fixture;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

const WORKERS: usize = 8;
const CALLS: usize = 24;
const LIFECYCLES: usize = 4;

fn envelope(text: &[u8]) -> Option<Value> {
    String::from_utf8_lossy(text)
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str(line).ok())
}

fn direct(fixture: &Fixture, arguments: &[&str]) -> Option<Value> {
    let output = fixture
        .command()
        .args(arguments)
        .arg("--json")
        .env("AIRSHIP_CLIENT", "app")
        .env("TMUX", "/fixture/tmux.sock,4242,0")
        .env("TMUX_PANE", "%7")
        .stdout(Stdio::piped())
        .output()
        .ok()?;
    envelope(&output.stdout)
}

fn orphaned(fixture: &Fixture, arguments: &[&str], out: &Path, delay: usize) -> Option<Value> {
    let client = fixture.command();
    let mut shell = Command::new("/bin/sh");
    shell
        .arg("-c")
        .arg("out=$1; delay=$2; shift 2; (\"$@\" >\"$out.part\" 2>/dev/null; mv \"$out.part\" \"$out\") & sleep \"$delay\"")
        .arg("sh")
        .arg(out)
        .arg(format!("0.0{delay:02}"))
        .arg(client.get_program())
        .args(arguments)
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (key, value) in client.get_envs() {
        if let Some(value) = value {
            shell.env(key, value);
        }
    }
    shell.status().ok()?;
    let started = Instant::now();
    while !out.exists() {
        if started.elapsed() > crate::support::HANG_GUARD {
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let text = std::fs::read(out).ok()?;
    let _ = std::fs::remove_file(out);
    envelope(&text)
}

fn refusal(label: &str, reply: Option<Value>) -> Option<String> {
    let Some(reply) = reply else {
        return Some(format!("{label}: no envelope"));
    };
    let code = reply["error"]["code"].as_str().unwrap_or_default();
    if matches!(code, "caller_unverified" | "operator_only")
        || (label == "whoami" && reply["data"]["caller"]["verified"] != true)
    {
        return Some(format!(
            "{label}: {code} {} {}",
            reply["error"]["message"], reply["data"]["caller"]
        ));
    }
    None
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn local_callers_are_verified_under_concurrency_and_exiting_parents()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::start("callers", "250")?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let baseline = fixture
        .run(&["whoami"])
        .ok_or("whoami produced no envelope")?;
    if baseline["data"]["caller"]["verified"] != true {
        return Ok(());
    }
    let work = fixture.root.join("work");
    let work = work.to_str().ok_or("temporary path is not text")?;
    let reply = fixture
        .run(&[
            "start",
            "base",
            "--runtime",
            "stub",
            "--cwd",
            work,
            "--idle",
        ])
        .ok_or("start produced no envelope")?;
    assert_eq!(reply["ok"], true, "{}", reply["error"]);
    let lifecycle = Mutex::new(0usize);
    let refusals = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for worker in 0..WORKERS {
            let fixture = &fixture;
            let lifecycle = &lifecycle;
            let refusals = &refusals;
            scope.spawn(move || {
                for call in 0..CALLS {
                    let index = worker * CALLS + call;
                    let out: PathBuf = fixture.root.join(format!("reply-{index}"));
                    let run = |arguments: &[&str]| {
                        if index.is_multiple_of(2) {
                            orphaned(fixture, arguments, &out, index * 7 % 40)
                        } else {
                            direct(fixture, arguments)
                        }
                    };
                    let mut found = Vec::new();
                    match index % 6 {
                        0 => found.push(refusal("whoami", run(&["whoami"]))),
                        1 => found.push(refusal("ls", run(&["ls"]))),
                        2 => found.push(refusal("dialog", run(&["dialog", "base"]))),
                        3 => found.push(refusal(
                            "send",
                            run(&["send", "base", "--text", "ping", "--queue"]),
                        )),
                        4 => found.push(refusal(
                            "set",
                            run(&["set", "base", "--effort", "low", "--apply", "next-restart"]),
                        )),
                        _ => {
                            let Ok(mut used) = lifecycle.lock() else {
                                return;
                            };
                            if *used < LIFECYCLES {
                                *used += 1;
                                let name = format!("extra-{index}");
                                found.push(refusal(
                                    "start",
                                    run(&[
                                        "start",
                                        &name,
                                        "--runtime",
                                        "stub",
                                        "--cwd",
                                        work,
                                        "--idle",
                                    ]),
                                ));
                                found.push(refusal("close", run(&["close", &name])));
                                found.push(refusal("restart", run(&["restart", "base"])));
                            } else {
                                drop(used);
                                found.push(refusal("whoami", run(&["whoami"])));
                            }
                        }
                    }
                    if let Ok(mut refusals) = refusals.lock() {
                        refusals.extend(found.into_iter().flatten());
                    }
                }
            });
        }
    });
    let refusals = refusals.into_inner().map_err(|_| "worker panicked")?;
    assert!(
        refusals.is_empty(),
        "{} refused local calls: {:?}",
        refusals.len(),
        &refusals[..refusals.len().min(5)]
    );
    Ok(())
}

#[test]
fn live_detail_hooks_stay_silent_and_quick_whatever_the_service_does()
-> Result<(), Box<dyn std::error::Error>> {
    use std::io::{Read, Write};
    let server = crate::support::tmux::Tmux::new("live-hook")?;
    let run = server.root.join("home/run");
    std::fs::create_dir_all(&run)?;
    let small = r#"{"session_id":"12345678-1234-4234-8234-123456789abc","tool_use_id":"call","tool_name":"Bash","tool_input":{}}"#;
    let large = format!(r#"{{"tool_input":"{}"}}"#, "x".repeat(2 * 1024 * 1024));
    let hook = |event: &str, payload: &str| -> std::io::Result<Duration> {
        let started = Instant::now();
        let mut child = Command::new(env!("CARGO_BIN_EXE_airship"))
            .args(["hook", "claude", event])
            .env("AIRSHIP_HOME", server.root.join("home"))
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(payload.as_bytes())?;
        }
        let output = child.wait_with_output()?;
        let elapsed = started.elapsed();
        assert_eq!(output.status.code(), Some(0), "{event}");
        assert!(
            output.stdout.is_empty() && output.stderr.is_empty(),
            "{event}"
        );
        Ok(elapsed)
    };
    let quickest = |event: &str| (0..8).filter_map(|_| hook(event, small).ok()).min();
    for event in ["PreToolUse", "MessageDisplay"] {
        for payload in ["", "not json", "[]", &large] {
            hook(event, payload)?;
        }
    }
    let down = quickest("PreToolUse").ok_or("hook")?;
    let listener = std::os::unix::net::UnixListener::bind(run.join("service.sock"))?;
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming().flatten() {
            let mut first = [0; 1];
            let _ = (&stream).read(&mut first);
            held.push(stream);
        }
    });
    for event in ["PreToolUse", "MessageDisplay"] {
        let waited = quickest(event).ok_or("hook")?.saturating_sub(down);
        assert!(waited < Duration::from_millis(100), "{event}: {waited:?}");
    }
    Ok(())
}
