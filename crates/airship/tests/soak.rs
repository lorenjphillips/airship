mod support;

#[path = "support/lane.rs"]
mod lane;

use std::{
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use support::Fixture;

const WARM: Duration = Duration::from_secs(4);
const SOAK: Duration = Duration::from_secs(8);
const JOBS_LIMIT: u64 = 4;
const CONNECTIONS_LIMIT: u64 = 33;
const GROWTH_LIMIT: u64 = 4 * 1024 * 1024;
const IDLE_WINDOW: Duration = Duration::from_secs(6);
const IDLE_PROCESSOR_LIMIT: f64 = 0.6;
const WORKING_WINDOW: Duration = Duration::from_secs(10);
const WORKING_SAVES_LIMIT: u32 = 30;
const WORKING_COMMANDS_LIMIT: usize = 160;
const CLOSED_UNITS: usize = 1200;
const LARGE_ROWS: usize = 2048;
const ROUNDS: usize = 9;

fn footprint(pid: u32) -> Result<u64, Box<dyn std::error::Error>> {
    if Path::new("/proc").join(pid.to_string()).exists() {
        let rollup = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))?;
        let kilobytes: u64 = rollup
            .lines()
            .filter(|line| line.starts_with("Pss:") || line.starts_with("SwapPss:"))
            .filter_map(|line| line.split_whitespace().nth(1)?.parse::<u64>().ok())
            .sum();
        return Ok(kilobytes * 1024);
    }
    let output = Command::new("/usr/bin/footprint")
        .args(["--format", "bytes", "--noCategories", &pid.to_string()])
        .stdin(Stdio::null())
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    text.lines()
        .find_map(|line| {
            line.split("Footprint:")
                .nth(1)?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
        .ok_or_else(|| "footprint unavailable".into())
}

fn processor_seconds(pid: u32) -> Result<f64, Box<dyn std::error::Error>> {
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        let fields: Vec<&str> = stat
            .rsplit_once(") ")
            .ok_or("process stat unavailable")?
            .1
            .split_whitespace()
            .collect();
        let ticks = fields
            .get(11)
            .ok_or("user time unavailable")?
            .parse::<f64>()?
            + fields
                .get(12)
                .ok_or("system time unavailable")?
                .parse::<f64>()?;
        return Ok(ticks / 100.0);
    }
    let output = Command::new("/bin/ps")
        .args(["-o", "time=", "-p", &pid.to_string()])
        .stdin(Stdio::null())
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    let mut seconds = 0.0;
    for part in text.trim().split(':') {
        seconds = seconds * 60.0 + part.parse::<f64>()?;
    }
    Ok(seconds)
}

fn seed_history(fixture: &mut Fixture, copies: usize) -> Result<(), Box<dyn std::error::Error>> {
    let work = fixture.root.join("work");
    let work = work.to_str().ok_or("temporary path is not text")?;
    let start = [
        "start",
        "past",
        "--runtime",
        "stub",
        "--cwd",
        work,
        "--idle",
    ];
    for command in [
        &start[..],
        &["close", "past"],
        &["service", "stop", "--operator"],
    ] {
        let reply = fixture.run(command).ok_or("no envelope")?;
        assert_eq!(reply["ok"], true, "{}", reply["error"]);
    }
    fixture.children.remove(0).wait()?;
    let path = fixture.root.join("home/state/control.sqlite3");
    let mut database = rusqlite::Connection::open(path)?;
    let transaction = database.transaction()?;
    let column = |query: &str| -> rusqlite::Result<Vec<String>> {
        transaction
            .prepare(query)?
            .query_map([], |row| row.get(0))?
            .collect()
    };
    let ids = column(
        "SELECT id FROM units UNION SELECT launch_id FROM units UNION SELECT session_id FROM units
         UNION SELECT id FROM unit_history UNION SELECT operation FROM unit_jobs
         UNION SELECT request_key FROM operations WHERE id IN (SELECT operation FROM unit_jobs)",
    )?;
    let tables = column(
        "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT IN ('events','sqlite_sequence')",
    )?;
    transaction.execute_batch("PRAGMA defer_foreign_keys=ON")?;
    for table in tables {
        let columns = column(&format!("SELECT name FROM pragma_table_info('{table}')"))?;
        let copied: Vec<_> = columns
            .iter()
            .map(|name| {
                let text = ids.iter().fold(format!("CAST(\"{name}\" AS TEXT)"), |text, id| {
                    let kept = &id[..id.len() - 6];
                    format!("replace({text},'{id}','{kept}'||printf('%06x',number))")
                });
                format!("CASE WHEN typeof(\"{name}\") IN ('text','blob') THEN {text} ELSE \"{name}\" END")
            })
            .collect();
        let owned: Vec<_> = columns
            .iter()
            .flat_map(|name| {
                ids.iter()
                    .map(move |id| format!("coalesce(instr(CAST(\"{name}\" AS TEXT),'{id}'),0)"))
            })
            .collect();
        transaction.execute(
            &format!(
                "WITH RECURSIVE copies(number) AS (SELECT 1 UNION ALL SELECT number+1 FROM copies WHERE number<{copies})
                 INSERT OR IGNORE INTO \"{table}\" SELECT {} FROM (SELECT * FROM \"{table}\" WHERE {}),copies",
                copied.join(","),
                owned.join("+")
            ),
            [],
        )?;
    }
    transaction.commit()?;
    drop(database);
    fixture.serve()?;
    let service = fixture.children.len() - 1;
    fixture.children.swap(0, service);
    Ok(())
}

struct Spent {
    seconds: f64,
    saves: u32,
    commands: usize,
}

fn spent(fixture: &Fixture) -> Result<Spent, Box<dyn std::error::Error>> {
    let database = rusqlite::Connection::open_with_flags(
        fixture.root.join("home/state/control.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    Ok(Spent {
        seconds: processor_seconds(fixture.children[0].id())?,
        saves: database.query_row(
            "SELECT count(*) FROM events WHERE kind='runtime.observed'",
            [],
            |row| row.get(0),
        )?,
        commands: std::fs::read_to_string(fixture.root.join("commands"))?
            .lines()
            .count(),
    })
}

fn work_for(
    fixture: &Fixture,
    name: &str,
    window: Duration,
) -> Result<Spent, Box<dyn std::error::Error>> {
    let shown = fixture.run(&["show", name]).ok_or("no envelope")?;
    let unit = &shown["data"]["unit"];
    let transcript = unit["transcript"].as_str().ok_or("transcript missing")?;
    let target = format!("={name}:");
    let terminal = fixture
        .tmux(&["display-message", "-p", "-t", &target, "#{pane_tty}"])
        .ok_or("terminal missing")?;
    let terminal = String::from_utf8(terminal.stdout)?;
    let mut terminal = std::fs::File::options().write(true).open(terminal.trim())?;
    let mut transcript = std::fs::File::options().append(true).open(transcript)?;
    let row = serde_json::json!({"type":"mode","sessionId":unit["session_id"],"mode":"synthetic"});
    let before = spent(fixture)?;
    let started = Instant::now();
    while started.elapsed() < window {
        terminal.write_all(b"\x1b7\x1b8")?;
        writeln!(transcript, "{row}")?;
        std::thread::sleep(Duration::from_millis(100));
    }
    let after = spent(fixture)?;
    Ok(Spent {
        seconds: after.seconds - before.seconds,
        saves: after.saves - before.saves,
        commands: after.commands - before.commands,
    })
}

fn idle(fixture: &Fixture, count: usize) -> bool {
    fixture.run(&["ls"]).is_some_and(|reply| {
        reply["data"]["units"].as_array().is_some_and(|units| {
            units.len() == count && units.iter().all(|unit| unit["activity"] == "idle")
        })
    })
}

fn start_idle(
    fixture: &Fixture,
    names: &[impl AsRef<str>],
) -> Result<(), Box<dyn std::error::Error>> {
    let work = fixture.root.join("work");
    let work = work.to_str().ok_or("temporary path is not text")?;
    for name in names {
        let name = name.as_ref();
        let reply = fixture
            .run(&["start", name, "--runtime", "stub", "--cwd", work, "--idle"])
            .ok_or("start produced no envelope")?;
        assert_eq!(reply["ok"], true, "{}", reply["error"]);
    }
    let started = Instant::now();
    while !idle(fixture, names.len()) {
        if started.elapsed() > Duration::from_secs(20) {
            return Err("units did not become idle".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

#[test]
#[ignore = "opt-in cached CLI read benchmark"]
fn cached_cli_reads() -> Result<(), Box<dyn std::error::Error>> {
    if !std::env::var("AIRSHIP_BENCH").is_ok_and(|value| value == "1") {
        return Ok(());
    }
    let started = Instant::now();
    let fixture = Fixture::start_with("reads", "250", |root| {
        Ok(vec![("HOME".into(), root.display().to_string())])
    })?;
    let startup = started.elapsed();
    let names = (0..100)
        .map(|i| format!("agent-{i:02}"))
        .collect::<Vec<_>>();
    let count = names.len().to_string();
    let slots = fixture
        .run(&["config", "set", "hosts.local.slots", &count])
        .ok_or("missing config reply")?;
    assert_eq!(slots["ok"], true, "{}", slots["error"]);
    start_idle(&fixture, &names)?;
    println!("service startup {startup:?}, {count} idle agents");

    if let Some(python) = std::env::var_os("AIRSHIP_PROFILE_PYTHON") {
        let command = fixture.command();
        let status = Command::new(python)
            .arg("tests/support/profile_reads.py")
            .arg(command.get_program())
            .arg(fixture.children[0].id().to_string())
            .args(&names)
            .envs(command.get_envs().filter_map(|(k, v)| Some((k, v?))))
            .stdin(Stdio::null())
            .status()?;
        assert!(status.success(), "read profile failed");
        return Ok(());
    }

    let read = |args: &[&str], samples: &mut Vec<Duration>| {
        let start = Instant::now();
        let reply = fixture.run(args).ok_or("missing read reply")?;
        samples.push(start.elapsed());
        assert_eq!(reply["ok"], true, "{}", reply["error"]);
        Ok::<_, &str>(reply)
    };
    let mut show = Vec::new();
    let mut ls = Vec::new();
    for name in std::iter::once(&names[0]).chain(&names) {
        let shown = read(&["show", name], &mut show)?;
        assert_eq!(shown["data"]["unit"]["name"], *name);
        let listed = read(&["ls"], &mut ls)?;
        let units = listed["data"]["units"].as_array().ok_or("missing units")?;
        assert_eq!(units.len(), names.len());
    }
    for (command, mut samples) in [("show", show), ("ls", ls)] {
        let warmup = samples.remove(0);
        samples.sort_unstable();
        let percentile = |p: usize| samples[(p * samples.len()).div_ceil(100) - 1];
        println!(
            "{command} --json warmup {warmup:?}, n={} p50 {:?} p95 {:?}",
            samples.len(),
            percentile(50),
            percentile(95)
        );
    }
    Ok(())
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn idle_units_and_a_watcher_cost_little_processor_time() -> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = Fixture::start_with("idle", "250", |root| {
        let turn = "while [ ! -e \"$HOME/go\" ]; do sleep 1; done";
        let environment = lane::prepare(root, "", turn)?;
        lane::counted_tmux(root)?;
        Ok(environment)
    })?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    seed_history(&mut fixture, CLOSED_UNITS)?;
    let pid = fixture.children[0].id();
    start_idle(&fixture, &["first", "second"])?;
    fixture.spawn(
        &[
            "status",
            "--host",
            "all",
            "--watch",
            "--interval",
            "2",
            "--json",
        ],
        Stdio::null(),
    )?;
    std::thread::sleep(Duration::from_secs(3));
    let before = processor_seconds(pid)?;
    std::thread::sleep(IDLE_WINDOW);
    let spent = processor_seconds(pid)? - before;
    assert!(
        fixture.children[0].try_wait()?.is_none(),
        "service exited while idle"
    );
    assert!(idle(&fixture, 2), "units left the idle state");
    assert!(
        spent < IDLE_PROCESSOR_LIMIT,
        "idle service spent {spent:.2}s of processor time in {IDLE_WINDOW:?}"
    );

    let closed = fixture.run(&["close", "second"]).ok_or("no envelope")?;
    assert_eq!(closed["ok"], true, "{}", closed["error"]);
    lane::start(&fixture)?;
    for text in ["@busy 300", "waits for the turn"] {
        let sent = fixture
            .run(&["send", "first", "--text", text, "--queue"])
            .ok_or("send produced no envelope")?;
        assert_eq!(sent["ok"], true, "{}", sent["error"]);
    }
    let started = Instant::now();
    while !fixture.root.join("turns").exists()
        || fixture
            .run(&["show", "first"])
            .is_none_or(|shown| shown["data"]["unit"]["activity"] != "working")
    {
        if started.elapsed() > Duration::from_secs(30) {
            return Err("work did not start".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let worked = work_for(&fixture, "first", WORKING_WINDOW)?;
    println!(
        "idle {spent:.2}s; working {:.2}s, {} saves, {} tmux commands in {WORKING_WINDOW:?}",
        worked.seconds, worked.saves, worked.commands
    );
    assert!(
        worked.saves < WORKING_SAVES_LIMIT,
        "service saved {} observations in {WORKING_WINDOW:?}",
        worked.saves
    );
    assert!(
        worked.commands < WORKING_COMMANDS_LIMIT,
        "service ran {} tmux commands in {WORKING_WINDOW:?}",
        worked.commands
    );
    Ok(())
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn service_memory_and_job_count_stay_bounded_under_watch_load()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = Fixture::start("soak", "1")?;
    let pid = fixture.children[0].id();
    let started = Instant::now();

    let watch = ["status", "--host", "all", "--watch", "--json"];
    let steady = fixture.spawn(&watch, Stdio::piped())?;
    let mut stream = fixture.children[steady]
        .stdout
        .take()
        .ok_or("watch output unavailable")?;
    let reader = std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        while stream.read(&mut buffer).is_ok_and(|read| read > 0) {}
    });
    fixture.spawn(&watch, Stdio::piped())?;

    let mut before = None;
    let mut samples = 0;
    let mut peak_jobs = 0;
    let mut peak_connections = 0;
    let mut peak_watchers = 0;
    while started.elapsed() < WARM + SOAK {
        let mut churn = fixture
            .command()
            .args(watch)
            .stdout(Stdio::null())
            .spawn()?;
        std::thread::sleep(Duration::from_millis(150));
        churn.kill()?;
        churn.wait()?;
        let gauges = fixture.gauges().ok_or("service stopped answering")?;
        peak_watchers = peak_watchers.max(
            gauges["status_watchers"]
                .as_u64()
                .ok_or("status watcher gauge missing")?,
        );
        peak_jobs = peak_jobs.max(gauges["jobs"].as_u64().ok_or("jobs gauge missing")?);
        peak_connections = peak_connections.max(
            gauges["connections"]
                .as_u64()
                .ok_or("connections gauge missing")?,
        );
        if before.is_none() && started.elapsed() >= WARM {
            before = Some(footprint(pid)?);
        }
        samples += 1;
    }
    let before = before.ok_or("soak ended before the warm-up")?;
    let after = footprint(pid)?;
    assert!(samples >= 10, "only {samples} samples");
    assert!(
        fixture.children[0].try_wait()?.is_none(),
        "service exited during the soak"
    );
    assert!(
        peak_jobs <= JOBS_LIMIT,
        "service held {peak_jobs} background jobs"
    );
    assert!(
        peak_connections <= CONNECTIONS_LIMIT,
        "service held {peak_connections} connections"
    );
    assert!(
        peak_watchers <= 3,
        "service retained {peak_watchers} status subscriptions"
    );
    let growth = after.saturating_sub(before);
    assert!(
        growth < GROWTH_LIMIT,
        "footprint grew {growth} bytes ({before} -> {after}) in {SOAK:?}"
    );
    drop(fixture);
    let _ = reader.join();
    Ok(())
}

fn large_unit(fixture: &Fixture) -> Option<serde_json::Value> {
    fixture
        .run(&["show", "large"])?
        .pointer("/data/unit")
        .cloned()
}

fn wait_for_message(
    fixture: &Fixture,
    text: &str,
    limit: Duration,
) -> Result<(), Box<dyn std::error::Error>> {
    let started = Instant::now();
    while large_unit(fixture).is_none_or(|unit| unit["last_message"] != text) {
        if started.elapsed() > limit {
            return Err(format!("{text:?} was not observed within {limit:?}").into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn a_large_growing_transcript_is_followed_with_flat_memory()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::start("large", "250")?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let pid = fixture.children[0].id();
    let work = fixture.root.join("work");
    let work = work.to_str().ok_or("temporary path is not text")?;
    let reply = fixture
        .run(&[
            "start",
            "large",
            "--runtime",
            "stub",
            "--cwd",
            work,
            "--idle",
        ])
        .ok_or("start produced no envelope")?;
    assert_eq!(reply["ok"], true, "{}", reply["error"]);
    let started = Instant::now();
    let (path, session) = loop {
        let unit = large_unit(&fixture).unwrap_or_default();
        if let (Some(path), Some(session)) =
            (unit["transcript"].as_str(), unit["session_id"].as_str())
        {
            break (path.to_owned(), session.to_owned());
        }
        if started.elapsed() > Duration::from_secs(20) {
            return Err("transcript was not observed".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        Path::new(&path).starts_with(&fixture.root)
            || Path::new(&path).starts_with(fixture.root.canonicalize()?),
        "transcript is outside the fixture"
    );
    let sent = fixture
        .run(&["send", "large", "--text", "@busy 300", "--queue"])
        .ok_or("send produced no envelope")?;
    assert_eq!(sent["ok"], true, "{}", sent["error"]);
    let started = Instant::now();
    while large_unit(&fixture).is_none_or(|unit| unit["activity"] != "working") {
        if started.elapsed() > Duration::from_secs(20) {
            return Err("the turn did not start".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let row = |id: usize, text: &str| {
        serde_json::json!({
            "type":"assistant","uuid":format!("large-{id}"),"sessionId":session,
            "message":{"content":text}
        })
    };
    let mut file = std::fs::File::options().append(true).open(&path)?;
    let padding = "p".repeat(8192);
    for id in 0..LARGE_ROWS {
        writeln!(file, "{}", row(id, &padding))?;
    }
    writeln!(file, "{}", row(LARGE_ROWS, "caught up"))?;
    wait_for_message(&fixture, "caught up", Duration::from_secs(60))?;

    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let noise = format!(
        "{}\n",
        serde_json::json!({"type":"mode","sessionId":session,"mode":"synthetic"})
    );
    let mut appended = file.try_clone()?;
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        while stopped.try_recv() == Err(std::sync::mpsc::TryRecvError::Empty) {
            appended.write_all(noise.as_bytes())?;
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    });
    let mut id = LARGE_ROWS + 1;
    let mut verified = false;
    let mut follow = || -> Result<u64, Box<dyn std::error::Error>> {
        let before = footprint(pid)?;
        let growing = Instant::now();
        while growing.elapsed() < SOAK {
            let text = format!("append {id}");
            file.write_all(format!("{}\n", row(id, &text)).as_bytes())?;
            wait_for_message(&fixture, &text, Duration::from_secs(5))?;
            verified |=
                large_unit(&fixture).is_some_and(|unit| unit["observation_complete"] == true);
            id += 1;
        }
        Ok(footprint(pid)?.saturating_sub(before))
    };
    let mut rounds = Vec::new();
    let mut outcome = Ok(());
    while rounds.last().is_none_or(|growth| *growth >= GROWTH_LIMIT) && rounds.len() < ROUNDS {
        match follow() {
            Ok(growth) => rounds.push(growth),
            Err(failure) => {
                outcome = Err(failure);
                break;
            }
        }
    }
    drop(stop);
    writer.join().map_err(|_| "writer failed")??;
    outcome?;
    assert!(
        rounds.last().is_some_and(|growth| *growth < GROWTH_LIMIT),
        "footprint kept growing in every {SOAK:?} round: {rounds:?}"
    );
    assert!(verified, "the growing transcript was never read completely");
    Ok(())
}

#[test]
fn closed_output_releases_local_and_routed_watches() -> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = Fixture::start("watch-close", "250")?;
    let before = fixture.gauges().ok_or("missing initial gauges")?;
    let connections = before["connections"]
        .as_u64()
        .ok_or("missing connection count")?;
    let mut watchers = Vec::new();
    for host in ["local", "all"] {
        let index = fixture.spawn(
            &[
                "status",
                "--host",
                host,
                "--watch",
                "--interval",
                "2",
                "--json",
            ],
            Stdio::piped(),
        )?;
        watchers.push(index);
    }
    let started = Instant::now();
    loop {
        let gauges = fixture.gauges().ok_or("service stopped answering")?;
        if gauges["status_watchers"] == 1
            && gauges["connections"]
                .as_u64()
                .is_some_and(|n| n >= connections + 2)
        {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "{gauges}");
        std::thread::sleep(Duration::from_millis(50));
    }
    for index in &watchers {
        drop(fixture.children[*index].stdout.take());
    }
    let closed = Instant::now();
    loop {
        let mut exited = true;
        for index in &watchers {
            match fixture.children[*index].try_wait()? {
                Some(status) => assert!(status.success(), "watch exited with {status}"),
                None => exited = false,
            }
        }
        let gauges = fixture.gauges().ok_or("service stopped answering")?;
        if exited
            && gauges["connections"] == before["connections"]
            && gauges["status_watchers"] == before["status_watchers"]
        {
            return Ok(());
        }
        assert!(closed.elapsed() < Duration::from_secs(6), "{gauges}");
        std::thread::sleep(Duration::from_millis(100));
    }
}
