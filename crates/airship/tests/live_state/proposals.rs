use super::*;

fn until(
    what: &str,
    check: impl Fn() -> Option<Value>,
) -> Result<Value, Box<dyn std::error::Error>> {
    let start = Instant::now();
    loop {
        if let Some(value) = check() {
            return Ok(value);
        }
        if start.elapsed() > Duration::from_secs(20) {
            return Err(format!("{what} did not happen").into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn an_approved_proposal_is_typed_into_the_asking_units_pane()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::start_with("proposal", "250", |root| {
        let root = root.canonicalize()?;
        for directory in ["bin", "user", "home"] {
            std::fs::create_dir_all(root.join(directory))?;
        }
        let home = root.join("home");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))?;
        std::fs::write(
            home.join("config.json"),
            serde_json::json!({
                "self":"local","hosts":{"local":{"min_disk_gb":0,"min_free_pct":0}}
            })
            .to_string(),
        )?;
        let shim = root.join("bin/claude");
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\nif [ -t 0 ]; then\n(while [ ! -e '{root}/ask' ]; do [ -d '{root}' ] || exit; sleep 0.1; done\n'{airship}' host set local --slots 3 --json </dev/null >'{root}/reply.part' 2>/dev/null\nmv '{root}/reply.part' '{root}/reply') &\nfi\nexec '{airship}' _stub-tui --emulate claude \"$@\"\n",
                root = root.display(),
                airship = env!("CARGO_BIN_EXE_airship")
            ),
        )?;
        std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o755))?;
        let path = std::env::var("PATH").unwrap_or_default();
        Ok(vec![
            (
                "PATH".into(),
                format!("{}:{path}", root.join("bin").display()),
            ),
            ("HOME".into(), root.join("user").display().to_string()),
        ])
    })?;
    let work = fixture.root.join("work");
    let started = fixture
        .run(&[
            "start",
            "probe",
            "--runtime",
            "claude",
            "--cwd",
            work.to_str().ok_or("path")?,
            "--idle",
            "--cap",
            "+inbox",
        ])
        .ok_or("start")?;
    assert_eq!(started["ok"], true, "{started}");
    ready(&fixture)?;
    std::fs::write(fixture.root.join("ask"), "")?;
    let reply = until("proposal", || {
        let text = std::fs::read(fixture.root.join("reply")).ok()?;
        serde_json::from_slice(&text).ok()
    })?;
    assert_eq!(reply["data"]["proposed"], true, "{reply}");
    let decision = &reply["data"]["decision"];
    assert_eq!(decision["asker"]["kind"], "unit", "{decision}");
    assert_eq!(decision["delivery"], "pane", "{decision}");
    let id = decision["id"].as_str().ok_or("decision id")?;
    let approved = fixture
        .run(&["answer", id, "--accept", "--operator"])
        .ok_or("answer")?;
    assert_eq!(approved["ok"], true, "{approved}");
    until("delivery", || {
        let pane = fixture.tmux(&["capture-pane", "-p", "-J", "-S", "-"])?;
        let text = String::from_utf8_lossy(&pane.stdout);
        let text: String = text.split_whitespace().collect();
        (text.contains(&format!("[answer{id}]")) && text.contains("Applied:"))
            .then_some(Value::Null)
    })?;
    let saved = std::fs::read(fixture.root.join("home/config.json"))?;
    let saved: Value = serde_json::from_slice(&saved)?;
    assert_eq!(saved["hosts"]["local"]["slots"], 3);
    Ok(())
}
