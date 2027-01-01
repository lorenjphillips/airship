use super::Checkout;
use airship_framework_default::native::runner;
use serde_json::json;
use std::fs;

#[test]
fn resume_replaces_only_a_definitively_failed_or_invalid_review()
-> Result<(), Box<dyn std::error::Error>> {
    let mut checkout = Checkout::new()?;
    let host = &mut checkout.host;
    let mode = "default.review";
    let busy = r#"{"ok":false,"error":{"code":"store_busy"}}"#;
    let success = r#"{"ok":true}"#;
    let missing = "[MAJOR] Missing check";
    let split = "VERDICT: changes-needed\nVERDICT: ready";
    for (name, exit, reply, message) in [
        ("invalid", 0, success, missing),
        ("disagreeing", 0, success, split),
        ("failed", 1, success, missing),
        ("projected", 0, busy, missing),
        ("unfinished", 0, busy, "VERDICT: ready\nChecking"),
        ("lost-retry", 0, success, missing),
    ] {
        let dir = host.root.join(name);
        fs::create_dir(&dir)?;
        fs::write(dir.join("prompt.md"), "Synthetic")?;
        let mut spec = json!({"unit":"lane","unit_id":"u-review","launch_id":"first",
            "base":"HEAD","ref":"7","cwd":checkout.source,"prompt_file":dir.join("prompt.md")});
        host.calls.clear();
        host.turns.clear();
        host.turn = reply.into();
        host.projection = Some(json!({"key":"agent","session_id":"first","exit":exit,
            "timed_out":false,"last_message":message,"denied":[]}));
        let first = runner(mode, spec.clone(), &dir, host)?;
        assert_eq!(first["status"], "failed", "{name}: {first}");
        assert_eq!(host.turns.len(), 1);
        assert!(!host.turns[0].contains(&"--again".into()));
        spec["resume"] = json!(true);
        spec["launch_id"] = json!("second");
        if name == "lost-retry" {
            host.turn_status = Some(Err("lost response".into()));
        } else if reply == busy {
            host.turn = busy.into();
            host.projection = Some(json!({"key":"agent","session_id":"second","exit":0,
                "timed_out":false,"last_message":"VERDICT: ready","denied":[]}));
        } else {
            host.turn =
                json!({"ok":true,"data":{"exit":0,"last_message":"VERDICT: ready"}}).to_string();
        }
        let second = runner(mode, spec.clone(), &dir, host)?;
        assert_eq!(host.turns.len(), 2, "{name}: {second}");
        assert!(host.turns[1].contains(&"--again".into()), "{name}");
        spec["launch_id"] = json!("third");
        let third = runner(mode, spec, &dir, host)?;
        assert_eq!(host.turns.len(), 2, "{name}: {third}");
        let posts = host
            .calls
            .iter()
            .filter(|call| call[0] == "gh" && matches!(call[2].as_str(), "comment" | "review"))
            .count();
        if name == "lost-retry" {
            assert_eq!(second["status"], "failed");
            assert_eq!(third["status"], "failed");
            assert_eq!(posts, 0);
        } else {
            assert_eq!(second["data"]["verdict"], "ready", "{name}: {second}");
            assert_eq!(third["data"]["verdict"], "ready", "{name}: {third}");
            assert_eq!(posts, 1);
        }
    }
    Ok(())
}

#[test]
fn finished_review_with_text_after_its_verdict_is_posted_once()
-> Result<(), Box<dyn std::error::Error>> {
    let mut checkout = Checkout::new()?;
    let host = &mut checkout.host;
    let dir = host.root.join("trailing");
    fs::create_dir(&dir)?;
    fs::write(dir.join("prompt.md"), "Synthetic")?;
    let mut spec = json!({"unit":"lane","unit_id":"u-review","launch_id":"first",
        "base":"HEAD","ref":"7","cwd":checkout.source,"prompt_file":dir.join("prompt.md")});
    let message = "[MAJOR] Missing check\nVERDICT: changes-needed\n\nOne finding to fix.";
    host.turn = r#"{"ok":true}"#.into();
    host.projection = Some(json!({"key":"agent","session_id":"first","exit":0,
        "timed_out":false,"last_message":message,"denied":[]}));
    for launch in ["first", "second"] {
        spec["launch_id"] = json!(launch);
        let result = runner("default.review", spec.clone(), &dir, host)?;
        assert_eq!(result["status"], "done", "{launch}: {result}");
        assert_eq!(result["data"]["verdict"], "changes-needed");
        spec["resume"] = json!(true);
    }
    assert_eq!(host.turns.len(), 1);
    let posts = host
        .calls
        .iter()
        .filter(|call| call[0] == "gh" && call[2] == "comment")
        .collect::<Vec<_>>();
    assert_eq!(posts.len(), 1);
    assert!(posts[0].iter().any(|arg| arg.starts_with(message)));
    Ok(())
}

#[test]
fn legacy_invalid_verdict_can_be_replaced_only_before_posting()
-> Result<(), Box<dyn std::error::Error>> {
    let mut checkout = Checkout::new()?;
    let host = &mut checkout.host;
    host.turn = json!({"ok":true,"data":{"exit":0,"last_message":"VERDICT: ready"}}).to_string();
    for delivery in ["pending", "posted", "unposted"] {
        let dir = host.root.join(delivery);
        fs::create_dir(&dir)?;
        fs::write(dir.join("prompt.md"), "Synthetic")?;
        let spec = json!({"unit":"lane","unit_id":"u-review","launch_id":"resume","resume":true,
            "base":"HEAD","ref":"7","cwd":checkout.source,"prompt_file":dir.join("prompt.md")});
        let mut saved =
            json!({"unit_id":"u-review","steps":{"agent":{"text":"Missing verdict","denied":[]}}});
        match delivery {
            "pending" => saved["pending_delivery"] = json!({"step":"post"}),
            "posted" => saved["steps"]["post"] = json!({}),
            _ => {}
        }
        fs::write(dir.join("runner.json"), saved.to_string())?;
        host.calls.clear();
        host.turns.clear();
        let result = runner("default.review", spec, &dir, host)?;
        if delivery == "unposted" {
            assert_eq!(result["data"]["verdict"], "ready");
            assert_eq!(host.turns.len(), 1);
            assert!(host.turns[0].contains(&"--again".into()));
        } else {
            assert_eq!(result["status"], "failed");
            assert!(host.turns.is_empty());
            assert!(!host.calls.iter().any(|call| {
                call[0] == "gh" && matches!(call[2].as_str(), "comment" | "review")
            }));
        }
    }
    Ok(())
}

#[test]
fn interrupted_review_recovers_only_its_original_attempt() -> Result<(), Box<dyn std::error::Error>>
{
    let mut checkout = Checkout::new()?;
    let host = &mut checkout.host;
    let result = json!({"key":"agent","session_id":"verified","exit":0,"timed_out":false,
        "last_message":"VERDICT: ready","denied":[]});
    for matched in [false, true] {
        let dir = host.root.join(if matched { "matching" } else { "stale" });
        fs::create_dir(&dir)?;
        fs::write(dir.join("prompt.md"), "Synthetic")?;
        let mut spec = json!({"unit":"lane","unit_id":"u-review","launch_id":"new","resume":true,
            "base":"HEAD","ref":"7","cwd":checkout.source,"prompt_file":dir.join("prompt.md")});
        if matched {
            let mut launch = spec.clone();
            launch["resume"] = json!(false);
            host.turn =
                json!({"ok":false,"error":{"details":{"reason":"interrupted"}}}).to_string();
            for id in ["prior", "replacement"] {
                launch["launch_id"] = json!(id);
                assert!(runner("default.review", launch.clone(), &dir, host).is_err());
                launch["resume"] = json!(true);
            }
            assert!(host.turns.last().is_some_and(|args| {
                args.windows(2)
                    .any(|pair| pair == ["--recover-only", "prior"])
            }));
        } else {
            let checkpoint =
                json!({"unit_id":"u-review","steps":{},"review_turn":{"origin":"prior"}});
            fs::write(dir.join("runner.json"), checkpoint.to_string())?;
        }
        fs::write(dir.join("exec.json"), json!({"agent":result}).to_string())?;
        host.calls.clear();
        host.turns.clear();
        host.turn = if matched {
            json!({"ok":true,"data":result})
        } else {
            json!({"ok":false,"error":{"code":"store_busy"}})
        }
        .to_string();
        let first = runner("default.review", spec.clone(), &dir, host)?;
        assert_eq!(first["status"] == "done", matched, "{first}");
        spec["launch_id"] = json!("later");
        let later = runner("default.review", spec, &dir, host)?;
        assert_eq!(later["status"] == "done", matched, "{later}");
        assert_eq!(host.turns.len(), 1);
        assert!(
            host.turns[0]
                .windows(2)
                .any(|pair| pair == ["--recover-only", "prior"])
        );
        assert!(!host.turns[0].contains(&"--again".into()));
        let posts = host
            .calls
            .iter()
            .filter(|call| call[0] == "gh" && matches!(call[2].as_str(), "comment" | "review"))
            .count();
        assert_eq!(posts, usize::from(matched));
    }
    Ok(())
}
