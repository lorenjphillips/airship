use super::*;
#[test]
fn native_metadata_uses_explicit_model_fields_and_version_scoped_cache()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        toml_model(b"model = \"synthetic-model\" # retained\n[projects]\nmodel = \"other\""),
        Some("synthetic-model".into())
    );
    assert_eq!(
        toml_model(b"model = 'synthetic-model'\n"),
        Some("synthetic-model".into())
    );
    assert_eq!(
        native_version(b"synthetic-runtime 1.2.3\n", b""),
        Some("1.2.3".into())
    );
    assert!(native_version(b"unknown native output", b"").is_none());
    for help in [
        "Usage of agy:\n  --ratio  Sampling ratio (default 0.5)\n",
        "--ratio VALUE (default 0.5)\n",
    ] {
        assert!(native_version(help.as_bytes(), b"").is_none());
        assert!(native_version(b"", help.as_bytes()).is_none());
    }
    let connection = rusqlite::Connection::open_in_memory()?;
    connection.execute_batch(CACHE_SCHEMA)?;
    cache(
        &connection,
        CacheRequest::Put {
            key: "models:synthetic".into(),
            version: "1.2.3".into(),
            data: json!({"models":[]}),
        },
        100,
    )?;
    assert!(
        cache(
            &connection,
            CacheRequest::Get {
                key: "models:synthetic".into(),
                version: Some("1.2.4".into()),
                max_age: 600
            },
            101
        )?
        .is_none()
    );
    assert!(
        cache(
            &connection,
            CacheRequest::Get {
                key: "models:synthetic".into(),
                version: None,
                max_age: 600
            },
            701
        )?
        .is_none()
    );
    assert!(
        cache(
            &connection,
            CacheRequest::Get {
                key: "models:synthetic".into(),
                version: Some("1.2.3".into()),
                max_age: 600
            },
            101
        )?
        .is_some()
    );
    Ok(())
}
#[test]
fn a_login_answer_changes_only_the_login_and_keeps_the_age_of_the_row()
-> Result<(), Box<dyn std::error::Error>> {
    let connection = rusqlite::Connection::open_in_memory()?;
    connection.execute_batch(CACHE_SCHEMA)?;
    let login = |logged_in, now| {
        cache(
            &connection,
            CacheRequest::Login {
                key: "tools:synthetic".into(),
                logged_in,
                remedy: json!("sign in"),
            },
            now,
        )
    };
    let read = |now| {
        cache(
            &connection,
            CacheRequest::Get {
                key: "tools:synthetic".into(),
                version: Some("1.2.3".into()),
                max_age: 600,
            },
            now,
        )
    };
    let put = |data, now| {
        cache(
            &connection,
            CacheRequest::Put {
                key: "tools:synthetic".into(),
                version: "1.2.3".into(),
                data,
            },
            now,
        )
    };
    login(Some(false), 90)?;
    assert!(read(90)?.is_none());
    put(Value::Null, 90)?;
    login(Some(false), 95)?;
    assert!(read(95)?.is_none());
    put(
        json!({"installed":true,"logged_in":true,"remedy":null}),
        100,
    )?;
    for (answer, now, logged_in, login_at) in [
        (None, 200, json!(true), Value::Null),
        (Some(false), 300, json!(false), json!(300)),
        (Some(false), 400, json!(false), json!(400)),
        (None, 500, Value::Null, json!(500)),
        (Some(true), 600, json!(true), json!(600)),
        (Some(true), 700, json!(true), json!(600)),
    ] {
        login(answer, now)?;
        let saved = read(700)?.ok_or("row")?;
        assert_eq!(saved["logged_in"], logged_in);
        assert_eq!(saved["login_at"], login_at);
        assert_eq!(saved["installed"], true);
        assert!(read(701)?.is_none());
    }
    Ok(())
}
#[test]
fn help_metadata_reads_effort_levels_from_wrapped_help() {
    let wrapped = b"  --debug-file <path>   Write debug logs\n  --effort <level>      Effort level for the current session\n                        (low, medium, high, xhigh, max)\n  --environment <id>    Create a session with a high priority\n";
    assert_eq!(
        help_metadata(wrapped)["efforts"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    let single = b"  --effort <level>  One of low, medium or high\n  --model <model>   Model with max context\n";
    assert_eq!(
        help_metadata(single)["efforts"],
        json!(["low", "medium", "high"])
    );
    assert_eq!(help_metadata(b"  --model <model>\n")["efforts"], json!([]));
}
#[test]
fn help_aliases_are_read_from_wrapped_model_help() {
    let wrapped = b"  --model <model>   Model for the session. Use an alias (e.g.\n                    'large', or 'small') or a\n                    model's full name.\n  --name <name>     Like 'other'\n";
    assert_eq!(parse_help_models(wrapped), ["large", "small"]);
}
#[test]
fn offered_models_replace_help_aliases_and_hide_observed_history()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "airship-roster-{}",
        crate::operations::random_hex(8)?
    ));
    std::fs::create_dir_all(root.join("projects/sample"))?;
    std::fs::write(
        root.join("projects/sample/a.jsonl"),
        "{\"message\":{\"model\":\"synthetic-old\"}}\n",
    )?;
    let environment = BTreeMap::from([
        ("HOME".into(), root.display().to_string()),
        ("CLAUDE_CONFIG_DIR".into(), root.display().to_string()),
    ]);
    let help = json!({"models":["stale-alias"],"efforts":["low"]});
    let native = json!([{"value":"large","resolvedModel":"synthetic-new"}]);
    let adapter = super::super::ReadAdapter::Claude;
    let rows = |native: Option<&Value>| {
        load_native(adapter, &environment, &help, native).map(|roster| {
            roster
                .models
                .into_iter()
                .map(|model| (model.id, model.hidden))
                .collect::<Vec<_>>()
        })
    };
    let offered = rows(Some(&native));
    let fallback = rows(None);
    std::fs::remove_dir_all(&root)?;
    let expected = |rows: &[(&str, bool)]| {
        rows.iter()
            .map(|(id, hidden)| ((*id).to_owned(), *hidden))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        offered.map_err(|failure| failure.message)?,
        expected(&[
            ("large", false),
            ("synthetic-new", false),
            ("synthetic-old", true)
        ])
    );
    assert_eq!(
        fallback.map_err(|failure| failure.message)?,
        expected(&[("stale-alias", false), ("synthetic-old", false)])
    );
    Ok(())
}
