use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Home(PathBuf);

impl Home {
    fn new() -> std::io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "airship-accounts-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root)?;
        Ok(Self(fs::canonicalize(root)?))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let block = chunk.iter().enumerate().fold(0u32, |block, (index, byte)| {
            block | u32::from(*byte) << (16 - 8 * index)
        });
        for index in 0..=chunk.len() {
            text.push(char::from(
                ALPHABET[(block >> (18 - 6 * index) & 63) as usize],
            ));
        }
    }
    text
}

#[test]
fn registry_adds_selects_defaults_and_removes_named_homes() -> TestResult {
    let home = Home::new()?;
    let shared = home.0.join("native");
    fs::create_dir_all(shared.join("skills"))?;
    fs::write(shared.join("config.toml"), "model = \"synthetic\"\n")?;
    fs::write(shared.join("auth.json"), "{}")?;
    let mut registry = Registry::load(&home.0)?.with_runtimes(["claude", "codex"]);
    assert_eq!(registry.select("codex", None)?.id, "codex:default");
    assert_eq!(registry.select("codex", None)?.home, None);
    let added = registry.add(&home.0, ReadAdapter::Codex, "codex", "work", &shared)?;
    let directory = added.home.clone().ok_or("named account has no home")?;
    assert_eq!(directory, home.0.join("accounts/codex/work"));
    assert!(fs::symlink_metadata(directory.join("config.toml"))?.is_symlink());
    assert!(fs::symlink_metadata(directory.join("skills"))?.is_symlink());
    assert!(!directory.join("auth.json").exists());
    assert_eq!(registry.select("codex", Some("work"))?.id, "codex:work");
    assert_eq!(
        registry.select("codex", Some("codex:work"))?.id,
        "codex:work"
    );
    assert_eq!(
        registry
            .select("claude", Some("codex:work"))
            .err()
            .map(|e| e.code),
        Some("invalid_value".into())
    );
    assert_eq!(
        registry
            .select("codex", Some("absent"))
            .err()
            .map(|e| e.code),
        Some("invalid_value".into())
    );
    for name in ["default", "Work", "a/b", "", "-x"] {
        assert!(
            registry
                .add(&home.0, ReadAdapter::Codex, "codex", name, &shared)
                .is_err(),
            "{name}"
        );
    }
    assert!(
        registry
            .add(&home.0, ReadAdapter::Codex, "codex", "work", &shared)
            .is_err()
    );
    registry.set_default("codex:work")?;
    registry.save(&home.0)?;
    let reloaded = Registry::load(&home.0)?.with_runtimes(["claude", "codex"]);
    assert_eq!(
        reloaded,
        registry.clone().with_runtimes(["claude", "codex"])
    );
    assert_eq!(reloaded.select("codex", None)?.id, "codex:work");
    assert!(reloaded.is_default(reloaded.get("codex:work")?));
    assert!(reloaded.is_default(reloaded.get("claude:default")?));
    let mut registry = reloaded;
    assert!(registry.remove(&home.0, "codex:default").is_err());
    registry.remove(&home.0, "codex:work")?;
    assert!(!directory.exists());
    let kept = home.0.join("accounts/codex/kept");
    fs::create_dir_all(&kept)?;
    for (name, path) in [
        ("escape", home.0.join("accounts/codex/escape/../kept")),
        ("kept", home.0.join("accounts/codex")),
    ] {
        registry.accounts.push(Account {
            id: id("codex", name),
            runtime: "codex".into(),
            name: name.into(),
            home: Some(path),
        });
        registry.remove(&home.0, &id("codex", name))?;
        assert!(kept.is_dir(), "{name}");
    }
    let outside = home.0.join("outside");
    fs::create_dir_all(outside.join("linked"))?;
    fs::remove_dir_all(home.0.join("accounts/codex"))?;
    std::os::unix::fs::symlink(&outside, home.0.join("accounts/codex"))?;
    registry.accounts.push(Account {
        id: id("codex", "linked"),
        runtime: "codex".into(),
        name: "linked".into(),
        home: Some(home.0.join("accounts/codex/linked")),
    });
    registry.remove(&home.0, "codex:linked")?;
    assert!(outside.join("linked").is_dir());
    assert!(shared.join("config.toml").exists());
    let registry = registry.with_runtimes(["codex"]);
    assert_eq!(registry.select("codex", None)?.id, "codex:default");
    Ok(())
}

#[test]
fn account_environment_wins_over_inherited_and_default_restores_it() {
    let named = Account {
        id: "codex:work".into(),
        runtime: "codex".into(),
        name: "work".into(),
        home: Some("/synthetic/accounts/codex/work".into()),
    };
    let default = Account {
        id: "codex:default".into(),
        runtime: "codex".into(),
        name: "default".into(),
        home: None,
    };
    let mut env = BTreeMap::from([("CODEX_HOME".to_owned(), "/synthetic/inherited".to_owned())]);
    apply(
        &named,
        Some(ReadAdapter::Codex),
        Some("/synthetic/inherited".into()),
        &mut env,
    );
    assert_eq!(env["CODEX_HOME"], "/synthetic/accounts/codex/work");
    assert_eq!(env[VARIABLE], "codex:work");
    assert_eq!(of("codex", &env), "codex:work");
    assert_eq!(of("claude", &env), "claude:default");
    assert_eq!(
        ReadAdapter::Codex.account_arguments(&env),
        ["-c", "cli_auth_credentials_store=\"file\""]
    );
    assert_eq!(
        ReadAdapter::Codex.config_home(&env),
        Path::new("/synthetic/accounts/codex/work")
    );
    apply(
        &default,
        Some(ReadAdapter::Codex),
        Some("/synthetic/inherited".into()),
        &mut env,
    );
    assert_eq!(env["CODEX_HOME"], "/synthetic/inherited");
    assert!(ReadAdapter::Codex.account_arguments(&env).is_empty());
    apply(&default, Some(ReadAdapter::Codex), None, &mut env);
    assert!(!env.contains_key("CODEX_HOME"));
    assert_eq!(of("codex", &env), "codex:default");
    assert!(ReadAdapter::Claude.account_arguments(&env).is_empty());
}

#[test]
fn codex_identity_reads_token_claims_without_exposing_tokens() -> TestResult {
    let home = Home::new()?;
    assert_eq!(
        ReadAdapter::Codex.stored_identity(&home.0),
        Some(Identity {
            signed_in: Some(false),
            email: None,
            plan: None
        })
    );
    let claims = json!({"email":"operator@example.test","https://api.openai.com/auth":{"chatgpt_plan_type":"pro"}});
    let token = format!(
        "{}.{}.signature",
        encode(b"{\"alg\":\"none\"}"),
        encode(claims.to_string().as_bytes())
    );
    fs::write(
        home.0.join("auth.json"),
        json!({"auth_mode":"chatgpt","tokens":{"id_token":token,"access_token":"synthetic","refresh_token":"synthetic"}}).to_string(),
    )?;
    let identity = ReadAdapter::Codex
        .stored_identity(&home.0)
        .ok_or("identity missing")?;
    assert_eq!(identity.signed_in, Some(true));
    assert_eq!(identity.email.as_deref(), Some("operator@example.test"));
    assert_eq!(identity.plan.as_deref(), Some("pro"));
    assert!(!serde_json::to_string(&identity)?.contains("synthetic"));
    fs::write(
        home.0.join("auth.json"),
        json!({"OPENAI_API_KEY":"synthetic","tokens":null}).to_string(),
    )?;
    let identity = ReadAdapter::Codex
        .stored_identity(&home.0)
        .ok_or("identity missing")?;
    assert_eq!(identity.signed_in, Some(true));
    assert_eq!(identity.plan.as_deref(), Some("api-key"));
    assert_eq!(ReadAdapter::Claude.stored_identity(&home.0), None);
    Ok(())
}

#[test]
fn claude_identity_keeps_email_and_plan_from_native_status() {
    let status = json!({"loggedIn":true,"email":"operator@example.test","subscriptionType":"max","orgName":"Synthetic"});
    let identity = ReadAdapter::Claude.probed_identity(Some(0), status.to_string().as_bytes(), b"");
    assert_eq!(identity.signed_in, Some(true));
    assert_eq!(identity.email.as_deref(), Some("operator@example.test"));
    assert_eq!(identity.plan.as_deref(), Some("max"));
    let signed_out = ReadAdapter::Claude.probed_identity(Some(0), b"{\"loggedIn\":false}", b"");
    assert_eq!(signed_out.signed_in, Some(false));
    assert_eq!(signed_out.email, None);
    assert_eq!(
        ReadAdapter::Claude
            .probed_identity(Some(1), b"", b"")
            .signed_in,
        None
    );
    assert_eq!(
        ReadAdapter::Codex
            .probed_identity(Some(0), b"Logged in using ChatGPT\n", b"")
            .signed_in,
        Some(true)
    );
}

#[test]
fn claude_session_is_copied_into_the_target_home() -> TestResult {
    let home = Home::new()?;
    let workspace = home.0.join("workspace");
    fs::create_dir_all(&workspace)?;
    let session = "11111111-2222-4333-8444-555555555555";
    let key = claude::session::project_key(&workspace).ok_or("project key")?;
    let from = home.0.join("from");
    let to = home.0.join("to");
    let project = from.join("projects").join(&key);
    fs::create_dir_all(project.join(session).join("subagents"))?;
    fs::write(
        project.join(format!("{session}.jsonl")),
        "{\"type\":\"user\"}\n",
    )?;
    fs::write(project.join(session).join("subagents/agent.jsonl"), "{}\n")?;
    assert!(!ReadAdapter::Claude.carry_session(&from, &to, &workspace, "absent")?);
    assert!(ReadAdapter::Claude.carry_session(&from, &to, &workspace, session)?);
    let copied = to.join("projects").join(&key);
    assert_eq!(
        fs::read_to_string(copied.join(format!("{session}.jsonl")))?,
        "{\"type\":\"user\"}\n"
    );
    assert!(copied.join(session).join("subagents/agent.jsonl").is_file());
    fs::write(
        project.join(format!("{session}.jsonl")),
        "{\"type\":\"user\"}\n{\"type\":\"assistant\"}\n",
    )?;
    assert!(ReadAdapter::Claude.carry_session(&from, &to, &workspace, session)?);
    assert_eq!(
        fs::read_to_string(copied.join(format!("{session}.jsonl")))?
            .lines()
            .count(),
        2
    );
    assert!(ReadAdapter::Claude.carry_session(&from, &from, &workspace, session)?);
    assert!(
        ReadAdapter::Claude
            .carry_session(&from, &to, &workspace, "../escape")
            .is_err()
    );
    Ok(())
}

#[test]
fn codex_rollout_is_copied_to_the_same_relative_path_and_usage_is_read() -> TestResult {
    let home = Home::new()?;
    let session = "11111111-2222-4333-8444-555555555555";
    let from = home.0.join("from");
    let to = home.0.join("to");
    let day = from.join("sessions/2026/11/15");
    fs::create_dir_all(&day)?;
    let name = format!("rollout-2026-11-15T10-00-00-{session}.jsonl");
    let rollout = [
        json!({"timestamp":"2026-11-15T10:00:00.000Z","type":"session_meta","payload":{"id":session,"cwd":"/synthetic"}}),
        json!({"timestamp":"2026-11-15T10:00:05.000Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{"limit_id":"codex","primary":{"used_percent":100.0,"window_minutes":300,"resets_at":4102444800u64},"secondary":{"used_percent":40.0,"window_minutes":10080,"resets_at":4102448400u64},"plan_type":"pro","rate_limit_reached_type":"primary"}}}),
    ]
    .map(|record| record.to_string())
    .join("\n");
    fs::write(day.join(&name), format!("{rollout}\n"))?;
    assert!(!ReadAdapter::Codex.carry_session(
        &from,
        &to,
        Path::new("/synthetic"),
        "99999999-2222-4333-8444-555555555555"
    )?);
    assert!(ReadAdapter::Codex.carry_session(&from, &to, Path::new("/synthetic"), session)?);
    assert!(to.join("sessions/2026/11/15").join(&name).is_file());
    assert_eq!(ReadAdapter::Codex.recent_usage(&to), None);
    let carried = fs::read_to_string(to.join("sessions/2026/11/15").join(&name))?;
    assert_eq!(carried.lines().count(), 2);
    assert_eq!(carried.lines().next(), rollout.lines().next());
    assert!(carried.ends_with('\n'));
    let usage = ReadAdapter::Codex
        .recent_usage(&from)
        .ok_or("usage missing")?;
    assert_eq!(usage["plan"], "pro");
    assert_eq!(usage["limit_until"], 4102444800.0);
    assert_eq!(exhausted_until(&usage, 1_800_000_000.0), Some(4102444800.0));
    assert_eq!(
        windows(&usage, 1_800_000_000.0),
        vec![
            json!({"id":"5h","used_percent":100.0,"resets_at":4102444800u64,"window_minutes":300,"observed_at":1794736805u64,"state":"stale"}),
            json!({"id":"7d","used_percent":40.0,"resets_at":4102448400u64,"window_minutes":10080,"observed_at":1794736805u64,"state":"stale"}),
        ]
    );
    assert_eq!(windows(&usage, 1_794_736_900.0)[0]["state"], "fresh");
    assert_eq!(ReadAdapter::Codex.recent_usage(&home.0.join("empty")), None);
    Ok(())
}

#[test]
fn limit_block_needs_a_future_reset_or_a_flagged_failure() {
    let now = 1_800_000_000.0;
    let quiet = json!({"usage":{"windows":[{"id":"five_hour","used_percent":42,"window_minutes":300,"resets_at":now + 60.0}]}});
    assert_eq!(limit(&quiet, "claude:work", now), None);
    let expired = json!({"usage":{"limit_until":now - 1.0,"windows":[{"id":"five_hour","used_percent":100,"window_minutes":300,"resets_at":now - 1.0}]}});
    assert_eq!(limit(&expired, "claude:work", now), None);
    assert_eq!(windows(&expired["usage"], now)[0]["used_percent"], 0.0);
    assert_eq!(windows(&expired["usage"], now)[0]["resets_at"], Value::Null);
    assert_eq!(windows(&expired["usage"], now)[0]["state"], "reset_passed");
    assert_eq!(windows(&quiet["usage"], now)[0]["state"], "unknown");
    let full = json!({"usage":{"windows":[{"id":"five_hour","used_percent":100,"window_minutes":300,"resets_at":now + 600.0}]}});
    let blocked = limit(&full, "claude:work", now).unwrap_or_default();
    assert_eq!(blocked["kind"], "limit");
    assert_eq!(blocked["until"], 1_800_000_600i64);
    assert_eq!(blocked["account"], "claude:work");
    let flagged = json!({"limit":{"at":1_799_999_990i64}});
    let blocked = limit(&flagged, "claude:default", now).unwrap_or_default();
    assert_eq!(blocked["until"], Value::Null);
    assert_eq!(blocked["since"], 1_799_999_990i64);
    let reached = json!({"usage":{"limit_until":now + 30.0,"windows":[]}});
    assert_eq!(
        limit(&reached, "codex:default", now).unwrap_or_default()["until"],
        1_800_000_030i64
    );
}

#[test]
fn claude_limit_failures_flag_the_projection_until_the_next_prompt() {
    let session = "11111111-2222-4333-8444-555555555555";
    let failed = ReadAdapter::Claude
        .hook(
            "StopFailure",
            &json!({"session_id":session,"error_type":"rate_limit"}),
            session,
            100,
        )
        .unwrap_or_default();
    assert_eq!(failed["limit"]["at"], 100);
    let message = ReadAdapter::Claude
        .hook(
            "Stop",
            &json!({"session_id":session,"last_assistant_message":"You\u{2019}ve hit your session limit \u{b7} resets 3pm"}),
            session,
            101,
        )
        .unwrap_or_default();
    assert_eq!(message["limit"]["at"], 101);
    let ordinary = ReadAdapter::Claude
        .hook(
            "Stop",
            &json!({"session_id":session,"last_assistant_message":"The usage report is ready."}),
            session,
            102,
        )
        .unwrap_or_default();
    assert!(ordinary.get("limit").is_none());
    let prompt = ReadAdapter::Claude
        .hook(
            "UserPromptSubmit",
            &json!({"session_id":session}),
            session,
            103,
        )
        .unwrap_or_default();
    assert_eq!(prompt.get("limit"), Some(&Value::Null));
    assert!(claude::usage::limit_message("You're out of usage credits"));
    assert!(claude::usage::limit_message(
        "Claude usage limit reached. Resets at 5pm"
    ));
    assert!(!claude::usage::limit_message(
        "Checking the limit of the array"
    ));
}

#[test]
fn native_login_runs_with_the_file_store_for_named_codex_accounts() {
    assert_eq!(ReadAdapter::Claude.login_arguments(true), ["auth", "login"]);
    assert_eq!(
        ReadAdapter::Codex.login_arguments(true),
        [
            "-c",
            "cli_auth_credentials_store=\"file\"",
            "login",
            "--device-auth"
        ]
    );
    assert_eq!(
        ReadAdapter::Codex.login_arguments(false),
        ["login", "--device-auth"]
    );
    assert_eq!(
        ReadAdapter::Codex.status_arguments(false),
        ["login", "status"]
    );
    assert_eq!(ReadAdapter::Claude.home_variable(), "CLAUDE_CONFIG_DIR");
}
