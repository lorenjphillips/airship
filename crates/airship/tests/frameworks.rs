use airship::cli::execute_with_home;
use airship_engine::framework::{Loader, hooks};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!(
            "airship-test-framework-catalog-{}",
            std::process::id()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path.canonicalize()?))
    }
    fn select(&self, name: &str) -> std::io::Result<()> {
        fs::write(
            self.0.join("config.json"),
            json!({"version":1,"self":"fixture-host","hosts":{"fixture-host":{}},"framework":name})
                .to_string(),
        )
    }
    fn commands(&self) -> Value {
        let envelope = execute_with_home(&["commands".into(), "--json".into()], false, &self.0);
        assert!(envelope.ok);
        serde_json::to_value(envelope).unwrap_or(Value::Null)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn choices(document: &Value, command: &str, argument: &str) -> Value {
    document["data"]["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|value| value["path"] == json!([command]))
        .and_then(|value| value["args"].as_array())
        .into_iter()
        .flatten()
        .find(|value| value["name"] == argument)
        .map_or(Value::Null, |value| value["choices"].clone())
}
fn loader(home: &Path) -> Loader<'_> {
    let mut loader = Loader::new(home);
    loader.bundled = airship_framework_default::RESOURCES
        .iter()
        .map(|resource| (resource.path, resource.bytes))
        .collect();
    loader.native_modes = airship_framework_default::NATIVE_MODES
        .iter()
        .copied()
        .collect();
    loader
}
#[test]
fn discovery_matrix_and_native_metadata() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    fixture.select("default")?;
    let default = fixture.commands();
    assert_eq!(
        choices(&default, "start", "role"),
        json!([
            "orchestrator",
            "lane",
            "agent",
            "build",
            "review",
            "resolve",
            "gate"
        ])
    );
    let framework = loader(&fixture.0).load("default", &Value::Null)?;
    let entry = framework
        .entry_point("/roles/build/run")?
        .ok_or("missing native entry")?;
    assert_eq!(entry.builtin.as_deref(), Some("default.build"));
    assert_eq!(
        hooks::invocation(&entry, None, std::ffi::OsStr::new(""))
            .err()
            .ok_or("unimplemented mode accepted")?
            .code,
        "framework_hook_failed"
    );
    for role in ["orchestrator", "build", "review", "resolve", "gate"] {
        assert_eq!(
            framework
                .entry_point(&format!("/roles/{role}/resolve"))?
                .ok_or("missing resolver")?
                .builtin
                .as_deref(),
            Some("default.roles")
        );
    }
    for role in ["build", "review", "resolve", "gate"] {
        assert_eq!(
            framework
                .entry_point(&format!("/roles/{role}/run"))?
                .ok_or("missing runner")?
                .builtin,
            Some(format!("default.{role}"))
        );
    }
    for (pointer, mode) in [
        ("/refresh/busy_probe/exec", "default.probe"),
        ("/status/exec", "default.status"),
        ("/move/preflight/exec", "default.move"),
    ] {
        assert_eq!(
            framework
                .entry_point(pointer)?
                .ok_or("missing native hook")?
                .builtin
                .as_deref(),
            Some(mode)
        );
    }
    for i in 0..4 {
        assert_eq!(
            framework
                .entry_point(&format!("/ticks/checks/{i}/exec"))?
                .ok_or("missing native tick")?
                .builtin
                .as_deref(),
            Some("default.ticks")
        );
    }
    assert!(
        airship_framework_default::RESOURCES
            .iter()
            .all(|resource| !resource.path.ends_with(".py"))
    );
    assert!(
        airship_framework_default::RESOURCES
            .iter()
            .any(|resource| resource.path == "examples/quickfix/bin/fix.sh" && resource.executable)
    );
    fixture.select("none")?;
    assert_eq!(
        choices(&fixture.commands(), "start", "role"),
        json!(["orchestrator", "lane", "agent"])
    );
    let child = fixture.0.join("frameworks/child");
    fs::create_dir_all(&child)?;
    fs::write(child.join("framework.json"),json!({"api":1,"name":"child","version":"1.0.0","summary":"fixture child","requires_core":">=1.0,<2","extends":"default","roles":{"build":null,"custom":{"kind":"orchestrator"}},"tiers":{"levels":{"local":{"effort":{"*":"low"}}}}}).to_string())?;
    fixture.select("child")?;
    let custom = fixture.commands();
    assert_eq!(
        choices(&custom, "start", "role"),
        json!([
            "orchestrator",
            "lane",
            "agent",
            "review",
            "resolve",
            "gate",
            "custom"
        ])
    );
    assert!(
        custom["warnings"]
            .as_array()
            .is_some_and(|warnings| warnings.is_empty())
    );
    fs::create_dir_all(fixture.0.join("lib/frameworks"))?;
    fixture.select("default")?;
    let deleted = fixture.commands();
    assert_eq!(
        choices(&deleted, "start", "role"),
        json!(["orchestrator", "lane", "agent"])
    );
    assert_eq!(deleted["warnings"][0]["code"], "framework_missing");
    Ok(())
}

#[test]
fn a_lane_setting_reaches_the_gate_or_refuses_the_launch() -> Result<(), Box<dyn std::error::Error>>
{
    let service = crate::support::Fixture::start_with("lane-set", "250", |root| {
        let user = root.join("user");
        fs::create_dir(&user)?;
        let script = "git init -q -b main && git commit -q --allow-empty -m Base \
            && git init -q --bare -b main ../remote.git && git remote add origin ../remote.git \
            && git push -q origin main";
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .current_dir(root.join("work"))
            .env("HOME", &user)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .envs(["AUTHOR", "COMMITTER"].map(|who| (format!("GIT_{who}_NAME"), "Fixture")))
            .envs(
                ["AUTHOR", "COMMITTER"]
                    .map(|who| (format!("GIT_{who}_EMAIL"), "fixture@example.invalid")),
            )
            .stdin(std::process::Stdio::null())
            .status()?;
        assert!(status.success());
        Ok(vec![("HOME".into(), user.display().to_string())])
    })?;
    if service.tmux(&["-V"]).is_none() {
        return Ok(());
    }
    let work = service.root.join("work");
    let work = work.to_str().ok_or("path")?;
    let gate = |setting: &str| {
        service
            .run(&[
                "lane", "gate", "--name", "probe", "--cwd", work, "--set", setting,
            ])
            .ok_or("lane produced no envelope")
    };
    for (setting, code) in [
        ("gate.commands=true", "unknown_key"),
        ("gate.timeout_minutes=soon", "invalid_value"),
        ("gate.command", "invalid_value"),
        ("gate.command=", "invalid_value"),
    ] {
        let refused = gate(setting)?;
        assert_eq!(refused["error"]["code"], code, "{refused}");
    }
    let started = gate("gate.command=\"true\"")?;
    assert_eq!(started["ok"], true, "{started}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let unit = service.root.join("home/units/probe");
    let result: Value = loop {
        if let Ok(bytes) = fs::read(unit.join("result.json")) {
            break serde_json::from_slice(&bytes)?;
        }
        if std::time::Instant::now() >= deadline {
            return Err(
                format!("gate did not finish: {:?}", service.run(&["show", "probe"])).into(),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(result["status"], "done", "{result}");
    assert_eq!(result["data"]["command"], json!(["sh", "-c", "\"true\""]));
    Ok(())
}
