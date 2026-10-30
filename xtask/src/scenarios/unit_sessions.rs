use super::*;

const INITIAL: &str = "12345678-1234-4234-8234-123456789abc";
const CLEARED: &str = "abcdef01-1234-4234-8234-123456789abc";

fn native_hook(root: &Path, airship: &Path, session: &str) -> io::Result<()> {
    let input = root.join("clear-hook.json");
    fs::write(
        &input,
        json!({"session_id":session,"source":"clear"}).to_string(),
    )?;
    let mut command = Command::new(airship);
    command
        .args(["hook", "claude", "SessionStart"])
        .stdin(fs::File::open(input)?)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    require(
        OwnedChild::spawn(&mut command)?
            .wait(Duration::from_secs(5))?
            .success(),
        "clear hook failed",
    )
}

pub(super) fn runtime(root: &Path, airship: Option<&Path>) -> io::Result<()> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| error("missing home"))?);
    let _rollout = if let Some(airship) = airship {
        let path = home
            .join(".claude/sessions")
            .join(format!("{}.json", std::process::id()));
        fs::create_dir_all(path.parent().ok_or_else(|| error("session directory"))?)?;
        let record = |session: &str| json!({"pid":std::process::id(),"sessionId":session,"tmux":{"pane":std::env::var("TMUX_PANE").unwrap_or_default()},"status":"idle"});
        fs::write(&path, record(INITIAL).to_string())?;
        fs::write(root.join("binding-runtime-ready"), "ready")?;
        wait(|| Ok(root.join("clear-session-now").exists().then_some(())))?;
        fs::write(&path, record(CLEARED).to_string())?;
        native_hook(root, airship, CLEARED)?;
        native_hook(root, airship, INITIAL)?;
        fs::write(root.join("clear-session-complete"), "complete")?;
        None
    } else {
        let path = home
            .join(".codex/sessions")
            .join(format!("rollout-fixture-{CLEARED}.jsonl"));
        fs::create_dir_all(path.parent().ok_or_else(|| error("rollout directory"))?)?;
        let cwd = std::env::current_dir()?;
        fs::write(
            &path,
            format!(
                "{}\n{}\n{}\n",
                json!({"type":"session_meta","payload":{"id":CLEARED,"cwd":cwd,"source":"cli"}}),
                json!({"type":"event_msg","payload":{"type":"agent_message","message":"Synthetic fresh session"}}),
                json!({"type":"event_msg","payload":{"type":"task_complete"}})
            ),
        )?;
        Some(fs::File::open(path)?)
    };
    let until = Instant::now() + Duration::from_secs(40);
    while Instant::now() < until {
        thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

pub(super) fn run(root: &Path, airship: &Path) -> io::Result<()> {
    let home =
        PathBuf::from(std::env::var_os("AIRSHIP_HOME").ok_or_else(|| error("missing home"))?);
    fs::write(home.join("config.json"),json!({"self":"local","framework":"none","hosts":{"local":{"slots":4,"heavy_slots":2}},"models":{"codex":{"windows":{"fixture-model":200000,"fixture-next":300000}}}}).to_string())?;
    fs::write(root.join("binding-runtime"), "binding")?;
    cli(
        airship,
        &[
            "start",
            "binding",
            "--runtime",
            "claude",
            "--resume",
            INITIAL,
            "--idle",
        ],
    )?;
    wait(|| Ok(root.join("binding-runtime-ready").exists().then_some(())))?;
    let before = cli(airship, &["show", "binding"])?;
    fs::write(root.join("clear-session-now"), "clear")?;
    wait(|| Ok(root.join("clear-session-complete").exists().then_some(())))?;
    let cleared = wait(|| {
        let shown = cli(airship, &["show", "binding"])?;
        Ok((shown["unit"]["session_id"] == CLEARED).then_some(shown))
    })?;
    require(
        cleared["unit"]["launch_id"] == before["unit"]["launch_id"]
            && cleared["spec"]["session_id"] == CLEARED,
        "clear replaced launch or lost canonical session",
    )?;
    cli(airship, &["close", "binding"])?;
    fs::remove_file(root.join("binding-runtime"))?;
    let started = cli(
        airship,
        &[
            "start",
            "fresh-session",
            "--runtime",
            "codex",
            "--idle",
            "--model",
            "fixture-model",
            "--effort",
            "high",
            "--ctx-limit",
            "50%",
            "--cwd",
            root.to_str().ok_or_else(|| error("invalid root"))?,
        ],
    )?;
    require(
        started["unit"]["session_id"].is_null(),
        "fresh launch invented a native session",
    )?;
    let bound = wait(|| {
        let shown = cli(airship, &["show", "fresh-session"])?;
        Ok((shown["unit"]["session_id"] == CLEARED
            && shown["unit"]["observation_complete"] == true)
            .then_some(shown))
    })?;
    require(
        bound["spec"]["session_id"] == CLEARED
            && bound["spec"]["ctx_limit"] == 100000
            && bound["unit"]["ctx_window"] == 200000
            && bound["unit"]["effort_source"] == "explicit",
        "fresh binding lost launch inputs",
    )?;
    let listed = cli(airship, &["ls"])?;
    require(
        listed["units"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["name"] == "fresh-session"
                    && row["session_id"] == CLEARED
                    && row["model"] == "fixture-model"
                    && row["ctx_limit"] == 100000
            })
        }),
        "list disagrees with applied spec",
    )?;
    cli(
        airship,
        &[
            "set",
            "fresh-session",
            "--model",
            "fixture-next",
            "--apply",
            "next-restart",
        ],
    )?;
    cli(airship, &["restart", "fresh-session"])?;
    let applied = cli(airship, &["show", "fresh-session"])?;
    require(
        applied["spec"]["model"] == "fixture-next"
            && applied["unit"]["model"] == "fixture-next"
            && applied["unit"]["ctx_limit"] == 150000
            && applied["spec"]["ctx_window"] == 300000,
        "policy replacement retained prior model window or spec",
    )?;
    cli(airship, &["close", "fresh-session"])?;
    let history = cli(airship, &["history", "ls", "--name", "fresh-session"])?;
    require(
        history["records"][0]["session_id"] == CLEARED
            && history["records"][0]["effort"] == "high"
            && history["records"].as_array().is_some_and(|records| {
                records.iter().any(|record| {
                    record["model"] == "fixture-model" && record["ctx_limit"] == 100000
                }) && records.iter().any(|record| {
                    record["model"] == "fixture-next" && record["ctx_limit"] == 150000
                })
            }),
        "history lost bound session or applied inputs",
    )?;
    Ok(())
}
