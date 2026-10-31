use super::*;

pub(super) fn run(bench: &mut Bench) -> io::Result<Value> {
    let success = move_once(bench)?;
    require(
        success["complete"] == true,
        format!("success move failed: {success}"),
    )?;
    bench.cli(0, &["close", "box-b:bench-000"])?;
    let remote_workspace = bench.root.join("peer/workspace");
    fs::create_dir_all(&remote_workspace)?;
    fs::write(remote_workspace.join("work.txt"), "synthetic remote source")?;
    bench.cli(
        0,
        &[
            "start",
            "remote-source",
            "--host",
            "box-b",
            "--runtime",
            "stub",
            "--idle",
            "--resume",
            "87654321-4321-4321-8321-000000000102",
            "--cwd",
            remote_workspace
                .to_str()
                .ok_or_else(|| io::Error::other("remote workspace path"))?,
        ],
    )?;
    airship_engine::moves::session::directory(
        &bench.hosts[0].home,
        Path::new("units/remote-source/runtime"),
    )
    .map_err(io::Error::other)?;
    wait(
        || Ok(bench.cli(0, &["show", "box-b:remote-source"])?.0["unit"]["activity"] == "idle"),
        Duration::from_secs(15),
        "remote source readiness",
    )?;
    let all = bench
        .cli(0, &["move", "check", "box-b:remote-source", "--to", "all"])?
        .0;
    require(
        all["from"] == "box-b" && all["hosts"]["box-a"].is_object(),
        "remote all-host preflight routed to wrong source",
    )?;
    let selected = bench
        .cli(0, &["move", "check", "box-b:remote-source", "--to", "auto"])?
        .0;
    require(
        selected["to"] == "box-a" && selected["verdict"] != "fail",
        format!("remote auto preflight failed: {selected}"),
    )?;
    let remote_began = Instant::now();
    let moved = bench
        .cli(
            0,
            &["move", "box-b:remote-source", "--to", "box-a", "--detach"],
        )?
        .0;
    let remote_id = moved["move_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("remote move ID"))?;
    let arrived = bench.database(0)?;
    wait(
        || {
            Ok(arrived.query_row("SELECT EXISTS(SELECT 1 FROM move_records WHERE id=?1 AND role='destination' AND state='\"committed\"')", [remote_id], |row|row.get::<_,bool>(0)).map_err(io::Error::other)?)
        },
        Duration::from_secs(30),
        "controller-routed remote move",
    )?;
    let remote_ms = remote_began.elapsed().as_secs_f64() * 1000.0;
    let returned = bench.cli(0, &["show", "remote-source"])?.0;
    require(
        returned["unit"]["session_id"] == "87654321-4321-4321-8321-000000000102",
        "remote move changed session",
    )?;
    bench.cli(0, &["close", "remote-source"])?;
    let workspace = bench.root.join("workspace");
    let session = "87654321-4321-4321-8321-000000000101";
    bench.cli(
        0,
        &[
            "start",
            "rollback-source",
            "--runtime",
            "stub",
            "--idle",
            "--resume",
            session,
            "--cwd",
            workspace
                .to_str()
                .ok_or_else(|| io::Error::other("workspace path"))?,
        ],
    )?;
    wait(
        || Ok(bench.cli(0, &["show", "rollback-source"])?.0["unit"]["activity"] == "idle"),
        Duration::from_secs(15),
        "rollback source readiness",
    )?;
    let before = bench.cli(0, &["show", "rollback-source"])?.0;
    airship_engine::moves::session::directory(
        &bench.hosts[1].home,
        Path::new("units/rollback-source/runtime"),
    )
    .map_err(io::Error::other)?;
    fs::write(bench.root.join("fail-destination-start"), "fail")?;
    let began = Instant::now();
    let moved = bench
        .cli(0, &["move", "rollback-source", "--to", "box-b", "--detach"])?
        .0;
    let id = moved["move_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("failure move ID"))?;
    let source = bench.database(0)?;
    let destination = bench.database(1)?;
    wait(
        || {
            let state: String = source
                .query_row(
                    "SELECT state FROM move_records WHERE id=?1 AND role='source'",
                    [id],
                    |row| row.get(0),
                )
                .map_err(io::Error::other)?;
            Ok(state == "\"rolled_back\"")
        },
        Duration::from_secs(30),
        "automatic source rollback after destination spawn failure",
    )?;
    let rollback_ms = began.elapsed().as_secs_f64() * 1000.0;
    let repeated = bench.cli(0, &["move", "rollback", id, "--operator"])?.0;
    require(
        repeated["outcome"] == "rolled_back",
        "operator rollback did not report restored source",
    )?;
    let after = bench.cli(0, &["show", "rollback-source"])?.0;
    require(
        after["unit"]["session_id"] == session && before["unit"]["session_id"] == session,
        "rollback did not resume original native session",
    )?;
    require(
        after["unit"]["pane"] == before["unit"]["pane"] && !after["unit"]["pane"].is_null(),
        "rollback did not preserve source pane",
    )?;
    require(
        after["unit"]["launch_id"] != before["unit"]["launch_id"],
        "rollback reused launch identity",
    )?;
    wait(
        || Ok(bench.cli(0, &["show", "rollback-source"])?.0["unit"]["activity"] == "idle"),
        Duration::from_secs(10),
        "restored source running",
    )?;
    let revision = || {
        destination
            .query_row(
                "SELECT revision FROM move_records WHERE id=?1 AND role='destination'",
                [id],
                |row| row.get::<_, i64>(0),
            )
            .map_err(io::Error::other)
    };
    let settled = revision()?;
    thread::sleep(Duration::from_secs(1));
    require(
        revision()? == settled,
        "destination move revision keeps changing after rollback",
    )?;
    let attempts: i64 = destination
        .query_row(
            "SELECT count(*) FROM move_steps WHERE move_id=?1 AND json_extract(payload,'$.step.key.phase')='start'",
            [id],
            |row| row.get(0),
        )
        .map_err(io::Error::other)?;
    require(attempts == 1, "destination start was retried")?;
    fs::remove_file(bench.root.join("fail-destination-start"))?;
    let retry = bench
        .cli(0, &["move", "rollback-source", "--to", "box-b", "--detach"])?
        .0;
    let retry_id = retry["move_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("retry move ID"))?;
    wait(
        || {
            Ok(destination.query_row("SELECT EXISTS(SELECT 1 FROM move_records WHERE id=?1 AND role='destination' AND state='\"committed\"')", [retry_id], |row|row.get::<_,bool>(0)).map_err(io::Error::other)?)
        },
        Duration::from_secs(40),
        "retry after rollback",
    )?;
    let remote_before = bench.cli(0, &["show", "box-b:rollback-source"])?.0;
    let returned = bench
        .cli(
            0,
            &["move", "box-b:rollback-source", "--to", "box-a", "--detach"],
        )?
        .0;
    let return_id = returned["move_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("return move ID"))?;
    wait(
        || {
            Ok(source.query_row("SELECT EXISTS(SELECT 1 FROM move_records WHERE id=?1 AND role='destination' AND state='\"committed\"')", [return_id], |row|row.get::<_,bool>(0)).map_err(io::Error::other)?)
        },
        Duration::from_secs(40),
        "return to a previous host",
    )?;
    let round_trip = bench.cli(0, &["show", "rollback-source"])?.0;
    require(
        round_trip["unit"]["session_id"] == session
            && round_trip["unit"]["pane"] == before["unit"]["pane"],
        "return move lost native session or local pane",
    )?;
    let previous: String = source
        .query_row(
            "SELECT previous FROM unit_launches WHERE id=?1",
            [round_trip["unit"]["launch_id"]
                .as_str()
                .ok_or_else(|| io::Error::other("returned launch"))?],
            |row| row.get(0),
        )
        .map_err(io::Error::other)?;
    require(
        remote_before["unit"]["launch_id"] == previous,
        "return move lost source launch lineage",
    )?;
    bench.cli(0, &["close", "rollback-source"])?;
    let claude = native_move(bench, "claude", false)?;
    let codex = native_move(bench, "codex", false)?;
    let trust = native_move(bench, "claude", true)?;
    Ok(
        json!({"retry_after_rollback":true,"round_trip_same_session_and_pane":true,"round_trip_source_lineage":true,"native_claude":claude,"native_codex":codex,"destination_trust":trust,"success":success,"remote_source":{"all_host_check":true,"auto_check":true,"same_native_session":true,"move_ms":remote_ms},"forced_spawn_failure":{"rolled_back":true,"rollback_ms":rollback_ms,
        "same_native_session":true,"same_source_pane":true,"destination_start_attempts":attempts,
        "destination_revision_changes_after_1s":revision()?.saturating_sub(settled)}}),
    )
}

fn native_move(bench: &mut Bench, runtime: &str, trust: bool) -> io::Result<Value> {
    let name = format!("{runtime}-{}", if trust { "trust" } else { "source" });
    let session = format!(
        "87654321-4321-4321-8321-{:012}",
        if trust {
            203
        } else if runtime == "claude" {
            201
        } else {
            202
        }
    );
    let workspace = bench.root.join(format!("workspace-{name}"));
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("work.txt"), b"synthetic native workspace")?;
    let user_home = bench.hosts[0]
        .home
        .parent()
        .ok_or_else(|| io::Error::other("native source HOME"))?;
    let (transcript, records) = if runtime == "codex" {
        (
            user_home
                .join(".codex/sessions")
                .join(format!("rollout-{session}.jsonl")),
            vec![
                json!({"type":"session_meta","payload":{"id":session,"cwd":workspace,"source":"cli"}}),
                json!({"type":"event_msg","timestamp":"2000-02-01T00:00:01Z","payload":{"type":"task_started"}}),
                json!({"type":"event_msg","timestamp":"2000-02-01T00:00:02Z","payload":{"type":"task_complete"}}),
            ],
        )
    } else {
        let slug = airship_engine::runtimes::claude::session::project_key(&workspace)
            .ok_or_else(|| io::Error::other("native project key"))?;
        (
            user_home
                .join(".claude/projects")
                .join(slug)
                .join(format!("{session}.jsonl")),
            vec![
                json!({"type":"assistant","uuid":"synthetic-native-history","sessionId":session,"message":{"role":"assistant","content":[{"type":"text","text":"Synthetic history before moving"}],"stop_reason":"end_turn"}}),
            ],
        )
    };
    fs::create_dir_all(
        transcript
            .parent()
            .ok_or_else(|| io::Error::other("native transcript parent"))?,
    )?;
    let content = records
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&transcript, content)?;
    fs::set_permissions(&transcript, fs::Permissions::from_mode(0o600))?;
    bench.cli(
        0,
        &[
            "start",
            &name,
            "--runtime",
            runtime,
            "--model",
            "synthetic-move",
            "--ctx-limit",
            "100000",
            "--idle",
            "--resume",
            &session,
            "--cwd",
            workspace
                .to_str()
                .ok_or_else(|| io::Error::other("native workspace path"))?,
        ],
    )?;
    wait(
        || Ok(bench.cli(0, &["show", &name])?.0["unit"]["activity"] == "idle"),
        Duration::from_secs(15),
        "native source readiness",
    )?;
    bench.cli(
        0,
        &["send", &name, "--text", "Synthetic history before moving"],
    )?;
    wait(
        || {
            Ok(
                bench.cli(0, &["show", &name])?.0["unit"]["activity"] == "idle"
                    && fs::read_to_string(
                        bench.hosts[0]
                            .home
                            .join("units")
                            .join(&name)
                            .join("stub-received.jsonl"),
                    )
                    .is_ok_and(|text| text.contains("Synthetic history before moving")),
            )
        },
        Duration::from_secs(15),
        "native source history",
    )?;
    let before = bench.cli(0, &["show", &name])?.0;
    if trust {
        fs::write(bench.root.join("destination-trust"), b"untrusted")?;
    }
    let began = Instant::now();
    let moved = bench
        .cli(0, &["move", &name, "--to", "box-b", "--detach"])?
        .0;
    let id = moved["move_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("native move ID"))?;
    let source = bench.database(0)?;
    let destination = bench.database(1)?;
    wait(
        || {
            let database = if trust { &source } else { &destination };
            let state = if trust {
                "\"rolled_back\""
            } else {
                "\"committed\""
            };
            let role = if trust { "source" } else { "destination" };
            Ok(database.query_row("SELECT EXISTS(SELECT 1 FROM move_records WHERE id=?1 AND role=?2 AND state=?3)", rusqlite::params![id,role,state], |row|row.get::<_,bool>(0)).map_err(io::Error::other)?)
        },
        Duration::from_secs(40),
        "native move terminal state",
    )?;
    let elapsed = began.elapsed().as_secs_f64() * 1000.0;
    let target = if trust {
        name.clone()
    } else {
        format!("box-b:{name}")
    };
    let after = bench.cli(0, &["show", &target])?.0;
    require(
        before["unit"]["session_id"] == session && after["unit"]["session_id"] == session,
        "native move changed exact session",
    )?;
    if trust {
        require(
            after["unit"]["dir"].as_str() == workspace.to_str()
                && fs::read(workspace.join("work.txt"))? == b"synthetic native workspace",
            "trust rollback lost source workspace",
        )?;
        require(
            after["unit"]["pane"] == before["unit"]["pane"],
            "trust rollback changed source pane",
        )?;
        let shown = bench.cli(0, &["move", "show", id])?.0;
        require(
            shown["src_record"]["error"]
                .as_str()
                .is_some_and(|failure| failure.contains("trust")),
            "trust failure reason was not surfaced",
        )?;
        fs::remove_file(bench.root.join("destination-trust"))?;
    } else {
        let landing = Path::new(
            after["unit"]["dir"]
                .as_str()
                .ok_or_else(|| io::Error::other("native landing path"))?,
        );
        require(
            landing.starts_with(&bench.hosts[1].home)
                && fs::read(landing.join("work.txt"))? == b"synthetic native workspace",
            "native destination workspace is invalid",
        )?;
        let receipt = bench.root.join("peer/.stub-cli/argv.jsonl");
        let receipts: Vec<Value> = fs::read_to_string(receipt)?
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        require(
            receipts.iter().any(|receipt| {
                receipt["cwd"].as_str() == landing.to_str()
                    && receipt["env_subset"]["HOME"].as_str()
                        == bench.hosts[1].home.parent().and_then(Path::to_str)
            }),
            "runtime did not launch in destination account and workspace",
        )?;
    }
    bench.cli(0, &["close", &target])?;
    Ok(
        json!({"same_native_session":true,"valid_workspace":true,"rolled_back":trust,"elapsed_ms":elapsed}),
    )
}
