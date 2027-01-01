use crate::support::Fixture;
use serde_json::Value;
use std::{
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn unit(fixture: &Fixture) -> Option<Value> {
    fixture.run(&["ls"])?["data"]["units"]
        .as_array()?
        .iter()
        .find(|unit| unit["name"] == "probe")
        .cloned()
}

fn fake_codex(root: &Path) -> std::io::Result<Vec<(String, String)>> {
    use std::os::unix::fs::PermissionsExt;
    let root = &root.canonicalize()?;
    for directory in ["bin", "stub", "user"] {
        std::fs::create_dir_all(root.join(directory))?;
    }
    let shim = root.join("bin/codex");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR='{}' exec '{}' _stub-tui --emulate codex \"$@\"\n",
            root.join("stub").display(),
            env!("CARGO_BIN_EXE_airship")
        ),
    )?;
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755))?;
    let path = std::env::var("PATH").unwrap_or_default();
    Ok(vec![
        (
            "PATH".into(),
            format!("{}:{path}", root.join("bin").display()),
        ),
        ("HOME".into(), root.join("user").display().to_string()),
    ])
}

fn limited(fixture: &Fixture, runtime: &str) -> Result<(), Box<dyn std::error::Error>> {
    let work = fixture.root.join("work");
    let work = work.to_str().ok_or("temporary path is not text")?;
    let began = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let reply = fixture
        .run(&[
            "start",
            "probe",
            "--runtime",
            runtime,
            "--cwd",
            work,
            "--prompt",
            "@usage 100 3600\n@reply You've hit your session limit",
        ])
        .ok_or("start produced no envelope")?;
    assert_eq!(reply["ok"], true, "{}", reply["error"]);
    let started = Instant::now();
    let row = loop {
        let row = unit(fixture).unwrap_or_default();
        if row["blocked"]["kind"] == "limit"
            && row["blocked"]["until"].is_i64()
            && row["activity"] == "needs_you"
        {
            break row;
        }
        if started.elapsed() > crate::support::HANG_GUARD {
            return Err(format!("unit was not blocked by its limit: {row}").into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let account = row["account"].as_str().ok_or("unit account missing")?;
    assert_eq!(account, format!("{runtime}:default"));
    assert_eq!(row["blocked"]["account"], account);
    let until = row["blocked"]["until"]
        .as_i64()
        .ok_or("limit reset missing")?;
    let observed = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    assert!((began..=observed).contains(&(until - 3600)), "{until}");
    let listed = listed_account(fixture, account)?;
    assert_eq!(listed["exhausted_until"], until, "{listed}");
    assert_eq!(listed["windows"][0]["state"], "fresh", "{listed}");
    assert!(listed["windows"][0]["observed_at"].is_i64(), "{listed}");
    if runtime != "stub" {
        return Ok(());
    }
    for arguments in [
        &["accounts", "add", "stub", "spare"][..],
        &["restart", "probe", "--account", "stub:spare"],
    ] {
        let reply = fixture.run(arguments).ok_or("no envelope")?;
        assert_eq!(reply["ok"], true, "{}", reply["error"]);
    }
    let spare = listed_account(fixture, "stub:spare")?;
    assert_eq!(spare["windows"], serde_json::json!([]), "{spare}");
    assert!(spare["exhausted_until"].is_null(), "{spare}");
    let closed = fixture.run(&["close", "probe"]).ok_or("close failed")?;
    assert_eq!(closed["ok"], true, "{}", closed["error"]);
    for (id, used, until) in [
        (account, serde_json::json!(100.0), serde_json::json!(until)),
        ("stub:spare", Value::Null, Value::Null),
    ] {
        let kept = listed_account(fixture, id)?;
        assert_eq!(kept["windows"][0]["used_percent"], used, "{kept}");
        assert_eq!(kept["exhausted_until"], until, "{kept}");
    }
    Ok(())
}

fn listed_account(fixture: &Fixture, id: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let accounts = fixture
        .run(&["accounts", "ls"])
        .ok_or("accounts unavailable")?;
    accounts["data"]["accounts"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == id))
        .cloned()
        .ok_or_else(|| format!("account missing: {accounts}").into())
}

#[test]
fn claude_usage_limit_blocks_the_unit_and_marks_its_account_exhausted()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::start("limit", "50")?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    limited(&fixture, "stub")
}

#[test]
fn codex_rate_limit_record_blocks_the_unit_and_marks_its_account_exhausted()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::start_with("cxlimit", "50", fake_codex)?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    limited(&fixture, "codex")
}

#[test]
fn ticks_leave_stack_headroom_in_the_service() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::start_with("tick-stack", "60000", |_| {
        Ok(vec![("RUST_MIN_STACK".into(), "1572864".into())])
    })?;
    for (arguments, fast) in [
        (&["tick", "--dry-run"][..], false),
        (&["tick", "--fast"], true),
        (&["tick"], false),
    ] {
        let ticked = fixture.run(arguments).ok_or("tick produced no reply")?;
        assert_eq!(ticked["ok"], true, "{arguments:?}: {ticked}");
        assert_eq!(ticked["data"]["fast"], fast, "{ticked}");
        assert!(ticked["data"]["skipped"].is_null(), "{ticked}");
    }
    assert!(fixture.gauges().is_some(), "service stopped after ticking");
    Ok(())
}
