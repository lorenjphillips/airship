use super::*;
use serde_json::json;
use std::path::Path;

fn spec() -> Result<LaunchSpec, serde_json::Error> {
    serde_json::from_value(
        json!({"unit":"synthetic","cwd":"/fixture/work","unit_dir":"/fixture/unit","mode":"tui","model":"fixture-model","effort":"high","permission":"ask","allow":[],"brief":"Brief","prompt":"Prompt","session_id":null,"resume_id":null,"skills_dir":null,"extra_dirs":["/fixture/extra"],"env":{"GEMINI_HOME":"/fixture/gemini"}}),
    )
}

fn has(plan: &LaunchPlan, flag: &str, value: &str) -> bool {
    plan.argv.windows(2).any(|pair| pair == [flag, value])
}

#[test]
fn launch_permissions_homes_prompts_and_resume() -> Result<(), Box<dyn std::error::Error>> {
    let mut spec = spec()?;
    assert_eq!(Antigravity.probe_argv("status"), ["agy", "--help"]);
    for mode in ["ask", "auto", "unattended"] {
        spec.permission = mode.into();
        let plan = Antigravity.launch(&spec)?;
        assert_eq!(
            &plan.argv[..4],
            [
                "agy",
                "--gemini_dir=/fixture/gemini",
                "--add-dir",
                "/fixture/work"
            ]
        );
        assert_eq!(
            plan.argv.contains(&"--dangerously-skip-permissions".into()),
            mode == "unattended"
        );
        assert_eq!(has(&plan, "--mode", "accept-edits"), mode == "ask");
        assert!(has(&plan, "--prompt-interactive", "Brief\n\nPrompt"));
        assert!(has(&plan, "--model", "fixture-model"));
        assert_eq!(plan.env["AGY_ACP_FORCE_FILE_STORAGE"], "1");
        assert_eq!(plan.env["AGY_CLI_DISABLE_AUTO_UPDATE"], "true");
        assert!(plan.files.is_empty());
        assert!(plan.session_id.is_none());
    }
    spec.resume_id = Some("fixture-session".into());
    let plan = Antigravity.resume(&spec)?;
    assert!(has(&plan, "--conversation", "fixture-session"));
    assert_eq!(plan.session_id, spec.resume_id);
    spec.mode = "exec".into();
    let plan = Antigravity.resume(&spec)?;
    assert!(has(&plan, "-p", "Brief\n\nPrompt"));
    assert!(has(&plan, "--output-format", "text"));
    assert_eq!(plan.stdin.as_deref(), Some("/dev/null"));
    Ok(())
}

#[test]
fn unsupported_and_invalid_launches_fail_closed() -> Result<(), Box<dyn std::error::Error>> {
    for (field, value) in [
        ("permission", "invalid"),
        ("effort", "invalid"),
        ("mode", "unknown"),
    ] {
        let mut value_spec = serde_json::to_value(spec()?)?;
        value_spec[field] = json!(value);
        assert!(
            Antigravity
                .launch(&serde_json::from_value(value_spec)?)
                .is_err()
        );
    }
    let mut spec = spec()?;
    assert!(Antigravity.resume(&spec).is_err());
    spec.resume_id = Some("../outside".into());
    assert!(Antigravity.resume(&spec).is_err());
    spec.env.insert("AIRSHIP_ACCESS".into(), "read".into());
    let refusal = Antigravity
        .launch(&spec)
        .err()
        .ok_or("read-only access was accepted")?;
    assert_eq!(refusal.code, "unsupported");
    assert!(refusal.message.contains("cannot enforce read-only access"));
    assert!(refusal.message.contains("Select Claude or Codex"));
    spec.env.remove("AIRSHIP_ACCESS");
    spec.env
        .insert("GEMINI_API_KEY".into(), "synthetic-key".into());
    let error = Antigravity
        .launch(&spec)
        .err()
        .ok_or("key must be refused")?;
    assert!(!error.to_string().contains("synthetic-key"));
    assert_eq!(
        ReadAdapter::Antigravity.login_home_arguments(Path::new("/fixture/work")),
        ["--gemini_dir=/fixture/work"]
    );
    Ok(())
}

#[test]
fn probe_environments_and_identity_support_stay_with_the_adapter() {
    assert!(!ReadAdapter::Antigravity.identity_probe());
    assert_eq!(ReadAdapter::Antigravity.login_environment(), environment());
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        assert!(adapter.identity_probe());
        assert!(adapter.login_environment().is_empty());
    }
}
