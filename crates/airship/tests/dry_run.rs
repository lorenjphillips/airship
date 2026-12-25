use crate::support::Fixture;
use airship_protocol::{
    CommandId,
    catalog::{self, Effect},
};
use rusqlite::{Connection, OpenFlags, types::Value as Cell};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

const TOOL: &str =
    "#!/bin/sh\ncase \"$*\" in *--version*) echo '1.0.0 (Synthetic)' ;; *) echo '{}' ;; esac\n";
const UNREACHABLE: &str = "#!/bin/sh\nexit 255\n";
const OBSERVED: &[&str] = &[
    "framework_logs",
    "meta",
    "retained_sessions",
    "runtime_command_cache",
    "runtime_observations",
    "title_backfill",
];

const FRESH: &[(&str, &str)] = &[("init", "")];

const LOCAL: &[(&str, &str)] = &[
    ("service run", "store_busy"),
    ("service ensure --operator", ""),
    ("service stop --operator", ""),
    ("uninstall --stop-units", ""),
    ("tour", ""),
    ("config set hosts.local.label sample", ""),
    ("config unset hosts.local.slots", ""),
    ("repo trust {work} --operator", ""),
    ("repo untrust {work}", ""),
    ("skill install --claude", ""),
    ("server ensure", ""),
    ("server rehost cli", ""),
    (
        "mobile serve --https-origin https://example.invalid --operator",
        "",
    ),
    ("_sign-in claude sample", ""),
    ("runtimes sign-in claude", ""),
    ("runtimes update claude", ""),
    ("models use claude sample", ""),
    ("models ctx claude 200k", ""),
    (
        "providers add other --name Other --base-url https://example.invalid/v1 --wire-api responses",
        "",
    ),
    ("providers rm gate", ""),
    ("providers key gate --stdin", ""),
    ("providers key gate --remove", ""),
    ("providers models gate --refresh", ""),
    ("framework use mine", ""),
    ("framework new other", ""),
    ("framework eject mine", ""),
    ("framework settings merge.mode ask", ""),
    ("tiers set other {\"claude\":{\"model\":\"sample\"}}", ""),
    ("tiers rm spare", ""),
    ("tiers role review spare", ""),
    ("start other --runtime stub --cwd {work}", ""),
    ("adopt default:%0", "not_adoptable"),
    ("release probe", "not_adoptable"),
    ("send probe --text sample --queue", ""),
    ("interrupt probe", ""),
    (
        "dialog probe --choose 1 --fingerprint sample --operator",
        "dialog_closed",
    ),
    ("queue cancel probe {message} --revision {revision}", ""),
    (
        "queue edit probe {message} --revision {revision} --text sample",
        "",
    ),
    ("queue reorder probe {message} --revision {revision}", ""),
    ("upload {report}", ""),
    ("attach probe --nest", ""),
    ("stop probe", ""),
    ("restart probe", ""),
    ("refresh probe", "no_refresh_cap"),
    ("close probe", ""),
    ("auto probe off", ""),
    ("set probe --effort high", ""),
    ("title probe Sample", ""),
    ("rename probe other", ""),
    ("history resume {history}", ""),
    ("history forget {history}", ""),
    ("reap", ""),
    ("lane review 3", "framework_hook_failed"),
    ("lane run other --cwd {work} -- /bin/echo", ""),
    ("lane stop job", ""),
    ("lane reap", ""),
    ("ask --question sample --rec sample --as tester", ""),
    ("answer {decision} --accept --operator", ""),
    (
        "decisions resolve {decision} --operator",
        "decision_not_unknown",
    ),
    ("move probe --to local", ""),
    ("move resume sample", "move_not_found"),
    ("move cancel sample", "move_not_found"),
    ("move rollback sample --operator", "move_not_found"),
    ("evacuate local --operator", ""),
    ("exec --key sample --prompt sample", "exec_outside_runner"),
    ("hook stub Stop", ""),
    ("tick", ""),
    ("_clear probe", ""),
    ("_finish probe", "exec_outside_runner"),
    ("_rehydrate probe", "invalid_value"),
    ("_host apply", "delegation_invalid"),
    ("_upload", "invalid_value"),
    ("_move check-source sample", "delegation_invalid"),
];

const CONTROLLER: &[(&str, &str)] = &[
    ("config push", ""),
    ("host add box-d --ssh box-d", ""),
    ("host set box-b --label sample", ""),
    ("host rm box-b --force", ""),
    ("host propose box-c --ssh box-c --as tester", "unreachable"),
    ("host approve {proposal} --operator", ""),
    ("host deploy box-b", ""),
    ("host deploy all", ""),
];

fn prepare(root: &Path) -> std::io::Result<Vec<(String, String)>> {
    let root = root.canonicalize()?;
    for directory in ["bin", "user"] {
        std::fs::create_dir_all(root.join(directory))?;
    }
    for (name, body) in [
        ("claude", TOOL),
        ("codex", TOOL),
        ("gh", TOOL),
        ("ssh", UNREACHABLE),
    ] {
        let path = root.join("bin").join(name);
        std::fs::write(&path, body)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    let path = std::env::var("PATH").unwrap_or_default();
    Ok(vec![
        (
            "PATH".into(),
            format!("{}:{path}", root.join("bin").display()),
        ),
        ("HOME".into(), root.join("user").display().to_string()),
    ])
}

fn files(directory: &Path, state: &mut BTreeSet<String>) -> Outcome {
    for entry in std::fs::read_dir(directory)
        .map_err(|error| format!("read_dir {}: {error}", directory.display()))?
    {
        snapshot_entry(directory, &entry?.path(), state)?;
    }
    Ok(())
}

fn snapshot_entry(directory: &Path, path: &Path, state: &mut BTreeSet<String>) -> Outcome {
    let name = path.display().to_string();
    if name.contains("control.sqlite3") || directory.ends_with("home/run") {
        return Ok(());
    }
    let kind = std::fs::symlink_metadata(path)
        .map_err(|error| format!("symlink_metadata {}: {error}", path.display()))?
        .file_type();
    if kind.is_dir() {
        files(path, state)?;
        state.insert(name);
    } else if kind.is_file() {
        let bytes =
            std::fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
        state.insert(format!("{name} {bytes:?}"));
    } else {
        state.insert(name);
    }
    Ok(())
}

fn snapshot(fixture: &Fixture) -> Outcome<BTreeSet<String>> {
    let mut state = BTreeSet::new();
    files(&fixture.root, &mut state)?;
    let database = Connection::open_with_flags(
        fixture.root.join("home/state/control.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let tables = database
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for table in tables {
        if OBSERVED.contains(&table.as_str()) {
            continue;
        }
        let mut rows = database.prepare(&format!("SELECT * FROM \"{table}\""))?;
        let columns = rows.column_count();
        let mut rows = rows.query([])?;
        while let Some(row) = rows.next()? {
            let cells = (0..columns)
                .map(|index| row.get::<_, Cell>(index))
                .collect::<Result<Vec<_>, _>>()?;
            let line = format!("{table} {cells:?}");
            if ![
                "move.preflight",
                "\"framework.changed\"",
                "\"runtime.observed\"",
            ]
            .iter()
            .any(|record| line.contains(record))
            {
                state.insert(line);
            }
        }
    }
    let panes = fixture
        .tmux(&["list-panes", "-a", "-F", "#{session_name} #{pane_pid}"])
        .ok_or("tmux")?;
    state.extend(
        String::from_utf8(panes.stdout)?
            .lines()
            .filter(|pane| !pane.starts_with("probe-"))
            .map(str::to_owned),
    );
    Ok(state)
}

fn dry(fixture: &Fixture, words: &[String]) -> Outcome<Value> {
    let split = words
        .iter()
        .position(|word| word == "--")
        .unwrap_or(words.len());
    let output = fixture
        .command()
        .args(&words[..split])
        .args(["--dry-run", "--json"])
        .args(&words[split..])
        .stdout(Stdio::piped())
        .output()?;
    if output.stdout.is_empty() && output.status.success() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|failure| format!("{words:?}: {failure}: {output:?}").into())
}

fn check(
    fixture: &Fixture,
    cases: &[(&str, &str)],
    names: &BTreeMap<&str, String>,
    problems: &mut Vec<String>,
) -> Outcome {
    let mut before = snapshot(fixture)?;
    for (case, expected) in cases {
        let mut case = (*case).to_owned();
        for (name, value) in names {
            case = case.replace(&format!("{{{name}}}"), value);
        }
        let words: Vec<_> = case.split(' ').map(str::to_owned).collect();
        let reply = dry(fixture, &words)?;
        let after = snapshot(fixture).map_err(|error| format!("snapshot after {case}: {error}"))?;
        let code = reply["error"]["code"].as_str().unwrap_or_default();
        if code != *expected {
            problems.push(format!("{case}: expected {expected:?}: {reply}"));
        }
        let changed: Vec<String> = before
            .symmetric_difference(&after)
            .map(|line| line.chars().take(300).collect())
            .collect();
        if !changed.is_empty() {
            problems.push(format!("{case} changed {changed:#?}"));
        }
        before = after;
    }
    Ok(())
}

fn write(fixture: &Fixture, command: &str) -> Outcome<Value> {
    let words: Vec<_> = command.split(' ').collect();
    let reply = fixture.run(&words).ok_or("no envelope")?;
    if reply["ok"] != true && reply["error"]["code"] != "partial" {
        return Err(format!("{command}: {reply}").into());
    }
    Ok(reply["data"].clone())
}

fn until(fixture: &Fixture, command: &[&str], done: impl Fn(&Value) -> bool) -> Outcome<Value> {
    let started = Instant::now();
    loop {
        let data = fixture.run(command).unwrap_or_default()["data"].clone();
        if done(&data) {
            return Ok(data);
        }
        if started.elapsed() > Duration::from_secs(20) {
            return Err(format!("{command:?} never settled: {data}").into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn ready(fixture: &Fixture, name: &str) -> Outcome {
    until(fixture, &["show", name], |data| {
        data["unit"]["activity"] == "idle" && data["unit"]["observation_complete"] == true
    })?;
    Ok(())
}

#[test]
fn snapshot_skips_entries_removed_after_enumeration() -> Outcome {
    let fixture = Fixture::start_with("dry-snapshot", "600000", prepare)?;
    let directory = fixture.root.join("synthetic").join("home/run");
    std::fs::create_dir_all(&directory)?;
    let socket = directory.join("sample");
    let listener = std::os::unix::net::UnixListener::bind(&socket)?;
    std::fs::write(socket.with_extension("probe"), b"sample")?;
    let entries = std::fs::read_dir(&directory)?.collect::<Result<Vec<_>, _>>()?;
    drop(listener);
    std::fs::remove_file(&socket)?;
    std::fs::remove_file(socket.with_extension("probe"))?;
    let mut state = BTreeSet::new();
    for entry in entries {
        snapshot_entry(&directory, &entry.path(), &mut state)?;
    }
    let directory = fixture.root.join("synthetic").join("home/state");
    std::fs::create_dir_all(&directory)?;
    let sidecar = directory.join("control.sqlite3-wal");
    std::fs::write(&sidecar, b"sample")?;
    let entry = std::fs::read_dir(&directory)?
        .next()
        .ok_or("missing entry")??;
    std::fs::remove_file(&sidecar)?;
    snapshot_entry(&directory, &entry.path(), &mut state)?;
    assert!(state.is_empty());

    let persistent = directory.join("persistent");
    std::fs::write(&persistent, b"before")?;
    let mut before = BTreeSet::new();
    files(&directory, &mut before)?;
    std::fs::write(&persistent, b"after")?;
    files(&directory, &mut state)?;
    assert_ne!(before, state);
    std::fs::remove_file(&persistent)?;
    assert!(snapshot_entry(&directory, &persistent, &mut state).is_err());
    let mut after = BTreeSet::new();
    files(&directory, &mut after)?;
    assert_ne!(state, after);
    Ok(())
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn dry_run_changes_nothing_for_every_write_command() -> Outcome {
    let covered = |path: &[&str]| {
        FRESH
            .iter()
            .chain(LOCAL)
            .chain(CONTROLLER)
            .any(|(case, _)| {
                let words: Vec<_> = case.split(' ').collect();
                words.starts_with(path)
            })
    };
    let missing: Vec<_> = catalog::COMMANDS
        .iter()
        .filter(|spec| spec.dry_run && spec.id != CommandId::InternalStubTui && !covered(spec.path))
        .map(|spec| spec.path.join(" "))
        .collect();
    assert!(missing.is_empty(), "commands without a case: {missing:?}");

    let mut fixture = Fixture::start_with("dry", "600000", prepare)?;
    if fixture.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let work = fixture.root.join("work");
    let git = std::process::Command::new("sh")
        .args(["-c", "git init -q && git -c user.name=Synthetic -c user.email=synthetic@example.invalid commit -q --allow-empty -m Synthetic"])
        .current_dir(&work)
        .status()?;
    assert!(git.success());
    let work = work.canonicalize()?.display().to_string();
    write(&fixture, "server ensure")?;
    let mut problems = Vec::new();
    check(&fixture, FRESH, &BTreeMap::new(), &mut problems)?;
    for command in [
        "config set hosts.local.slots 8",
        "framework new mine",
        "tiers set spare {\"claude\":{\"model\":\"sample\"}}",
        &format!("repo trust {work} --operator"),
        "providers add gate --name Gate --base-url https://example.invalid/v1 --wire-api responses",
    ] {
        write(&fixture, command)?;
    }
    for name in ["old", "probe", "job"] {
        write(
            &fixture,
            &format!("start {name} --runtime stub --idle --cwd {work}"),
        )?;
    }
    for name in ["old", "probe", "job"] {
        ready(&fixture, name)?;
    }
    write(&fixture, "close old")?;
    let asked = write(&fixture, "ask --question Sample --rec Yes --as tester")?;
    let proposal = write(&fixture, "ask --question Add --rec Yes --as other")?;
    fixture
        .run(&["send", "probe", "--text", "@busy 300", "--queue"])
        .ok_or("send")?;
    until(&fixture, &["show", "probe"], |data| {
        data["unit"]["activity"] == "working"
    })?;
    let queued = write(&fixture, "send probe --text Later --queue")?;
    let queue = until(&fixture, &["queue", "ls", "probe"], |data| {
        data["messages"][0]["status"] == "delivered"
    })?;
    let history = write(&fixture, "history ls")?;
    let field = |value: &Value| value.as_str().map(str::to_owned).ok_or("missing field");
    let proposal = field(&proposal["decision"]["id"])?;
    let names = BTreeMap::from([
        ("work", work),
        ("report", fixture.root.join("bin/ssh").display().to_string()),
        ("decision", field(&asked["decision"]["id"])?),
        ("proposal", proposal.clone()),
        ("message", field(&queued["message_id"])?),
        ("revision", queue["revision"].to_string()),
        ("history", field(&history["records"][0]["id"])?),
    ]);
    check(&fixture, LOCAL, &names, &mut problems)?;

    let before = snapshot(&fixture)?;
    for spec in catalog::COMMANDS
        .iter()
        .filter(|spec| matches!(spec.effects, Effect::Write) && !spec.dry_run)
    {
        let mut words: Vec<_> = spec.path.iter().map(|word| (*word).to_owned()).collect();
        for arg in spec.args.iter().filter(|arg| arg.required) {
            words.extend(arg.flags.first().map(|flag| (*flag).to_owned()));
            words.push("sample".into());
        }
        let reply = dry(&fixture, &words)?;
        if reply["error"]["code"] != "bad_args" {
            problems.push(format!("{words:?} accepted --dry-run: {reply}"));
        }
    }
    assert_eq!(before, snapshot(&fixture)?);
    assert!(problems.is_empty(), "{}", problems.join("\n"));

    write(&fixture, "host add box-b --ssh box-b --no-deploy")?;
    fixture.children[0].wait()?;
    Connection::open(fixture.root.join("home/state/control.sqlite3"))?.execute(
        "INSERT INTO decision_actions(decision,content) VALUES(?1,?2)",
        [
            proposal.as_str(),
            r#"{"kind":"host.add","host_id":"box-c","ssh":"box-c","check":{"verdict":"ok","checks":[]}}"#,
        ],
    )?;
    fixture.serve()?;
    check(&fixture, CONTROLLER, &names, &mut problems)?;
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    let before = snapshot(&fixture)?;
    std::fs::write(fixture.root.join("persistent"), b"mutation")?;
    let after = snapshot(&fixture)?;
    assert_ne!(before, after);
    let database = Connection::open(fixture.root.join("home/state/control.sqlite3"))?;
    database.execute_batch("CREATE TABLE dry_run_mutations(value TEXT); INSERT INTO dry_run_mutations VALUES('mutation');")?;
    let after = snapshot(&fixture)?;
    assert!(
        after
            .iter()
            .any(|line| line.starts_with("dry_run_mutations "))
    );
    let panes = fixture
        .tmux(&["new-session", "-d", "-s", "mutation", "/bin/cat"])
        .ok_or("tmux")?;
    assert!(panes.status.success());
    let after = snapshot(&fixture)?;
    assert!(after.iter().any(|line| line.starts_with("mutation ")));
    Ok(())
}
