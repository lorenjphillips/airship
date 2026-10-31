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
    bench.cli(0, &["close", "rollback-source"])?;
    Ok(
        json!({"success":success,"remote_source":{"all_host_check":true,"auto_check":true,"same_native_session":true,"move_ms":remote_ms},"forced_spawn_failure":{"rolled_back":true,"rollback_ms":rollback_ms,
        "same_native_session":true,"same_source_pane":true,"destination_start_attempts":attempts,
        "destination_revision_changes_after_1s":revision()?.saturating_sub(settled)}}),
    )
}
