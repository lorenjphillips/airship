use super::{document::*, *};
use serde_json::json;

#[test]
fn generated_host_document_round_trips_and_detects_edits() -> Result<(), Box<dyn std::error::Error>>
{
    struct Home(PathBuf);
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let mut random = [0u8; 16];
    getrandom::fill(&mut random)?;
    let suffix = random
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let path = std::env::temp_dir().join(format!("airship-config-{suffix}"));
    std::fs::create_dir(&path)?;
    let home = Home(path);
    let document = document(
        json!({"self":"box-a","hosts":{"box-a":{},"box-b":{"label":"Synthetic é \u{1f680}","models":{"claude":{"lane":{"model":"synthetic-choice"}}}}}}),
    );
    let mut host = document
        .host_document("box-b", 1, "fixture", &home.0)
        .map_err(|e| std::io::Error::other(e.message))?;
    assert_eq!(host["controller"], "box-a");
    assert!(host["inventory"].get("box-b").is_none());
    assert_eq!(
        host["settings"]["models"]["claude"]["lane"]["model"],
        "synthetic-choice"
    );
    std::fs::write(home.0.join("host.json"), serde_json::to_vec(&host)?)?;
    let loaded = Config::load(&home.0).map_err(|e| std::io::Error::other(e.message))?;
    assert_eq!(loaded.host, "box-b");
    assert_eq!(loaded.hosts, vec!["box-a", "box-b"]);
    let worker = Document::load(&home.0).map_err(|e| std::io::Error::other(e.message))?;
    assert!(!worker.controller);
    assert_eq!(
        worker
            .changed("history.keep", Some(json!(1)), None)
            .err()
            .map(|e| e.code),
        Some("not_controller".into())
    );
    host["host"]["heavy_slots"] = json!(1);
    host["inventory"]["box-a"]["heavy_slots"] = json!(1);
    host["digest"] = json!(
        digest(
            &json!({"host":host["host"],"inventory":host["inventory"],"settings":host["settings"]})
        )
        .map_err(|e| std::io::Error::other(e.message))?
    );
    std::fs::write(home.0.join("host.json"), serde_json::to_vec(&host)?)?;
    let older = Document::load(&home.0).map_err(|e| std::io::Error::other(e.message))?;
    assert_eq!(older.raw, worker.raw);
    assert!(older.warnings.is_empty());
    host["host"]["permissions"]["mode"] = json!("unattended");
    std::fs::write(home.0.join("host.json"), serde_json::to_vec(&host)?)?;
    assert_eq!(
        Config::load(&home.0).err().map(|e| e.code),
        Some("config_invalid".into())
    );
    Ok(())
}

fn document(raw: Value) -> Document {
    Document {
        raw,
        path: PathBuf::from("/fixture/config.json"),
        controller: true,
        warnings: Vec::new(),
    }
}

#[test]
fn config_validation_types_constraints_and_codes() {
    for value in [
        json!([]),
        json!({"version":0}),
        json!({"hosts":{"BAD":{}}}),
        json!({"hosts":{"auto":{}}}),
        json!({"hosts":{"box":{"ssh":"-oProxyCommand=x"}}}),
        json!({"hosts":{"box":{"slots":true}}}),
        json!({"hosts":{"box":{"min_free_pct":91}}}),
        json!({"hosts":{"box":{"accepts":["other"]}}}),
        json!({"notify":{"command":"shell"}}),
        json!({"notify":{"desktop":"yes"}}),
        json!({"context":{"synthetic":{"limit":-1}}}),
        json!({"context":{"claude":{"limit_pct":0}}}),
        json!({"context":{"claude":{"limit_pct":95.5}}}),
        json!({"context":{"claude":{"limit_pct":"70"}}}),
        json!({"hosts":{"box":{"context":{"codex":{"limit_pct":0.5}}}}}),
        json!({"models":{"synthetic":{"lane":{"model":1}}}}),
        json!({"hosts":{"box":{"repos":{"url":8}}}}),
        json!({"tick":{"fast_seconds":0}}),
    ] {
        assert_eq!(
            validate(&value).err().map(|e| e.code),
            Some("config_invalid".into()),
            "{value}"
        );
    }
    assert_eq!(
        validate(&json!({"version":2})).err().map(|e| e.code),
        Some("config_version".into())
    );
    for value in [
        json!({}),
        json!({"future":true}),
        json!({"hosts":{"box":{"min_disk_gb":2.5,"python":null}}}),
        json!({"notify":{"desktop":true,"command":["/fixture/notifier"]}}),
        json!({"notify":{"desktop":"app"}}),
        json!({"context":{"claude":{"limit_pct":null}}}),
        json!({"context":{"claude":{"limit_pct":70.0}}}),
        json!({"hosts":{"box":{"context":{"claude":{"limit_pct":62.5}}}}}),
    ] {
        assert!(validate(&value).is_ok(), "{value}");
    }
}

#[test]
fn config_changes_validate_without_mutating_and_protect_policy() -> Result<(), ErrorRecord> {
    let original = json!({"self":"box-a","hosts":{"box-a":{}}});
    let document = document(original.clone());
    let changed = document.changed("decisions.max_open", Some(json!(9)), None)?;
    assert_eq!(changed["decisions"]["max_open"], 9);
    assert_eq!(document.raw, original);
    let model_window = document.changed(
        "models.claude.windows.example.version",
        Some(json!(200000)),
        None,
    )?;
    assert_eq!(
        model_window["models"]["claude"]["windows"]["example.version"],
        200000
    );
    let settings = document.changed("framework_settings.custom.option", Some(json!(5)), None)?;
    assert_eq!(settings["framework_settings"]["custom.option"], 5);
    for key in [
        "hosts.box-a",
        "hosts.box-a.permissions",
        "hosts.box-a.permissions.mode",
    ] {
        assert_eq!(
            document
                .changed(key, Some(json!("unattended")), None)
                .err()
                .map(|e| e.code),
            Some("protected_key".into())
        );
    }
    assert_eq!(
        document
            .changed("future", Some(json!(1)), None)
            .err()
            .map(|e| e.code),
        Some("unknown_key".into())
    );
    assert_eq!(
        document
            .changed("history.keep", Some(json!("many")), None)
            .err()
            .map(|e| e.code),
        Some("invalid_value".into())
    );
    let mut worker = document;
    worker.controller = false;
    assert_eq!(
        worker
            .changed("history.keep", Some(json!(1)), None)
            .err()
            .map(|e| e.code),
        Some("not_controller".into())
    );
    Ok(())
}

#[test]
fn defaults_and_host_overlays_preserve_inventory_and_input() -> Result<(), ErrorRecord> {
    let original = json!({"self":"box-a","hosts":{"box-a":{"models":{"claude":{"lane":{"effort":"high"}}}}},"models":{"claude":{"lane":{"model":"synthetic-model"}}}});
    let document = document(original.clone());
    let resolved = document.resolved(Some("box-a"), "fixture", Path::new("/fixture/state"))?;
    assert_eq!(
        resolved["models"]["claude"]["lane"],
        json!({"model":"synthetic-model","effort":"high"})
    );
    assert_eq!(resolved["context"]["claude"]["limit_pct"], 70);
    assert_eq!(
        resolved["hosts"].as_object().map(|hosts| hosts.len()),
        Some(1)
    );
    assert_eq!(resolved["hosts"]["box-a"]["slots"], 2);
    assert_eq!(resolved["hosts"]["box-a"]["permissions"]["mode"], "ask");
    assert_eq!(document.raw, original);
    Ok(())
}
